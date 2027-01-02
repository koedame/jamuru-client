use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::Result;
use jamjam::audio::{input_devices, output_devices, AudioPreset};
use jamjam::audio_session::Shared;
use jamjam::config::TERMS_VERSION;
use jamjam::network::room_driver::Driver;
use jamjam::network::room_session::{Reconnect, Snapshot};
use jamjam::network::{AudioMismatch, EntryFailure, LinkHealth, RefusalCode, RoomEntry};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    breakdown_of, close_room, open_room, save_device_choice, save_preset_choice, saved_config,
    AudioArgs, AudioSettings, CliBackend, LinkSummary, Untrusted,
};

const ALONE_LIMIT: Duration = Duration::from_secs(600);
const ALONE_CHECK_EVERY: Duration = Duration::from_secs(1);
const MAX_NAME_CHARS: usize = 32;
const MAX_VOLUME: u32 = 200;
const ROOM_NAME: &str = "CLI Room";

#[derive(Clone)]
pub struct StandIns {
    pub input_tone: Option<f32>,
    pub output_file: Option<PathBuf>,
}

#[derive(Debug)]
pub enum Refused {
    BadRequest,
    Terms,
    Busy,
    InRoom,
    NotInRoom,
    Failed(String),
    ByServer(RefusalCode, String),
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Step {
    Joining,
    Creating,
    Leaving,
}

#[derive(Default)]
struct AloneClock {
    since: Option<Instant>,
}

impl AloneClock {
    fn tick(&mut self, others: usize, now: Instant) {
        if others > 0 {
            self.since = None;
        } else {
            self.since.get_or_insert(now);
        }
    }

    fn remaining(&self, now: Instant) -> Option<Duration> {
        self.since
            .map(|since| ALONE_LIMIT.saturating_sub(now.saturating_duration_since(since)))
    }
}

struct Room {
    backend: Arc<CliBackend>,
    driver: Driver<CliBackend>,
    settings: AudioSettings,
    alone: Mutex<AloneClock>,
}

impl Room {
    fn shared(&self) -> Option<Shared> {
        self.backend
            .audio()
            .as_ref()
            .map(|session| session.controls.shared.clone())
    }
}

pub struct Station {
    server: String,
    stand_ins: StandIns,
    flow: tokio::sync::Mutex<()>,
    room: Mutex<Option<Arc<Room>>>,
    step: Mutex<Option<Step>>,
    agreed: AtomicBool,
    left_alone: AtomicBool,
    replaced: AtomicBool,
}

#[derive(Serialize)]
pub struct State {
    terms_accepted: bool,
    step: Option<&'static str>,
    left_alone: bool,
    replaced: bool,
    room: Option<RoomState>,
}

#[derive(Serialize)]
struct RoomState {
    in_room: bool,
    invite_code: String,
    reconnecting: bool,
    reconnect_failed: bool,
    reconnect_refusal: Option<RefusalCode>,
    participants: Vec<ParticipantState>,
    input_level: u32,
    muted: bool,
    monitoring: bool,
    input_volume: u32,
    output_volume: u32,
    alone_seconds_left: Option<u64>,
    audio_stopped: bool,
    device_problems: Vec<jamjam::audio::DeviceProblem>,
}

#[derive(Serialize)]
struct ParticipantState {
    id: String,
    name: String,
    link: &'static str,
    audio_mismatch: Option<AudioMismatch>,
    roundtrip_ms: Option<f32>,
    volume: u32,
}

#[derive(Serialize)]
struct DeviceChoice {
    id: String,
    name: String,
}

#[derive(Serialize)]
pub struct Settings {
    inputs: Vec<DeviceChoice>,
    outputs: Vec<DeviceChoice>,
    input: Option<String>,
    output: Option<String>,
    preset: &'static str,
    presets: Vec<&'static str>,
}

#[derive(Deserialize)]
pub struct Choice {
    input: Option<String>,
    output: Option<String>,
    preset: Option<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn failed(e: impl std::fmt::Display) -> Refused {
    Refused::Failed(e.to_string())
}

fn refused_entry(failure: anyhow::Error) -> Refused {
    let message = format!("{failure:#}");
    match failure
        .downcast_ref::<EntryFailure>()
        .and_then(|entry| entry.code)
    {
        Some(code) => Refused::ByServer(code, message),
        None => Refused::Failed(message),
    }
}

fn display_name(name: &str) -> Result<String, Refused> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > MAX_NAME_CHARS {
        return Err(Refused::BadRequest);
    }
    Ok(name.to_string())
}

fn link_name(health: Option<LinkHealth>) -> &'static str {
    match health {
        None | Some(LinkHealth::Starting) => "connecting",
        Some(LinkHealth::Heard) => "heard",
        Some(LinkHealth::Silent) => "silent",
        Some(LinkHealth::Failed) => "lost",
    }
}

impl Station {
    pub fn new(server: String, stand_ins: StandIns) -> Result<Self> {
        let agreed = saved_config()?.terms_accepted();
        Ok(Self {
            server,
            stand_ins,
            flow: tokio::sync::Mutex::new(()),
            room: Mutex::new(None),
            step: Mutex::new(None),
            agreed: AtomicBool::new(agreed),
            left_alone: AtomicBool::new(false),
            replaced: AtomicBool::new(false),
        })
    }

    fn room(&self) -> Option<Arc<Room>> {
        lock(&self.room).clone()
    }

    fn entered_room(&self) -> Result<Arc<Room>, Refused> {
        self.room().ok_or(Refused::NotInRoom)
    }

    pub fn agree(&self, version: u32) -> Result<(), Refused> {
        if version != TERMS_VERSION {
            return Err(Refused::Terms);
        }
        let mut config = saved_config().map_err(failed)?;
        config.terms_version = Some(TERMS_VERSION);
        config.terms_accepted_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|since| since.as_secs())
            .ok();
        jamjam::config::save_config(&config).map_err(failed)?;
        self.agreed.store(true, Ordering::SeqCst);
        tracing::info!("Agreed to the terms of use, version {TERMS_VERSION}");
        Ok(())
    }

    pub async fn create(&self, name: String) -> Result<(), Refused> {
        let entry = RoomEntry::Create {
            room_name: ROOM_NAME.to_string(),
        };
        self.enter(Step::Creating, display_name(&name)?, entry)
            .await
    }

    pub async fn join(&self, name: String, code: String) -> Result<(), Refused> {
        let code = code.trim().to_ascii_uppercase();
        if code.is_empty() {
            return Err(Refused::BadRequest);
        }
        let entry = RoomEntry::Join { room_id: code };
        self.enter(Step::Joining, display_name(&name)?, entry).await
    }

    async fn enter(&self, step: Step, name: String, entry: RoomEntry) -> Result<(), Refused> {
        let _flow = self.flow.try_lock().map_err(|_| Refused::Busy)?;
        if !self.agreed.load(Ordering::SeqCst) {
            return Err(Refused::Terms);
        }
        if self.room().is_some() {
            return Err(Refused::InRoom);
        }
        *lock(&self.step) = Some(step);
        let entered = self.open(name, entry).await;
        *lock(&self.step) = None;
        let room = entered.map_err(refused_entry)?;
        self.left_alone.store(false, Ordering::SeqCst);
        self.replaced.store(false, Ordering::SeqCst);
        *lock(&self.room) = Some(Arc::new(room));
        Ok(())
    }

    async fn open(&self, name: String, entry: RoomEntry) -> Result<Room> {
        let settings = AudioArgs {
            preset: None,
            sample_rate: None,
            frame_size: None,
            input_device: None,
            output_device: None,
            input_tone: self.stand_ins.input_tone,
            input_bursts: false,
            input_noise: false,
            output_file: self.stand_ins.output_file.clone(),
            monitor: false,
        }
        .resolve()?;
        let room_name = match &entry {
            RoomEntry::Create { room_name } => room_name.clone(),
            RoomEntry::Join { .. } => String::new(),
        };
        let (chat, _) = tokio::sync::mpsc::unbounded_channel();
        let backend = Arc::new(CliBackend::new(
            self.server.clone(),
            name,
            room_name,
            chat,
            false,
        ));
        let driver = open_room(backend.clone(), entry, Some(&settings), None).await?;
        Ok(Room {
            backend,
            driver,
            settings,
            alone: Mutex::new(AloneClock::default()),
        })
    }

    pub async fn leave(&self) {
        let _flow = self.flow.lock().await;
        self.close().await;
    }

    async fn close(&self) {
        let room = lock(&self.room).take();
        if let Some(room) = room {
            *lock(&self.step) = Some(Step::Leaving);
            close_room(&room.backend, &room.driver).await;
            *lock(&self.step) = None;
        }
    }

    pub async fn reconnect(&self) -> Result<(), Refused> {
        let room = self.entered_room()?;
        room.driver.retry_reconnect().await.map_err(failed)?;
        Ok(())
    }

    pub async fn watch_the_room(self: Arc<Self>) {
        let mut check = tokio::time::interval(ALONE_CHECK_EVERY);
        loop {
            check.tick().await;
            let Some(room) = self.room() else {
                continue;
            };
            let snapshot = room.driver.snapshot();
            let replaced = snapshot.error_code == Some(RefusalCode::Replaced);
            let others = snapshot.room.map_or(0, |view| view.participants.len());
            let now = Instant::now();
            let expired = {
                let mut alone = lock(&room.alone);
                alone.tick(others, now);
                alone.remaining(now) == Some(Duration::ZERO)
            };
            if !replaced && !expired {
                continue;
            }
            let _flow = self.flow.lock().await;
            if self.room().is_some_and(|held| Arc::ptr_eq(&held, &room)) {
                if replaced {
                    self.replaced.store(true, Ordering::SeqCst);
                } else {
                    tracing::info!("Nobody else has been in the room for too long: leaving");
                    self.left_alone.store(true, Ordering::SeqCst);
                }
                self.close().await;
            }
        }
    }

    pub fn mute(&self, on: bool) -> Result<(), Refused> {
        let room = self.entered_room()?;
        let audio = room.backend.audio();
        let session = audio.as_ref().ok_or(Refused::NotInRoom)?;
        session.controls.mute(on);
        Ok(())
    }

    pub fn monitor(&self, on: bool) -> Result<(), Refused> {
        let room = self.entered_room()?;
        let audio = room.backend.audio();
        let session = audio.as_ref().ok_or(Refused::NotInRoom)?;
        session.controls.set_local_monitoring(on);
        Ok(())
    }

    pub fn volume(&self, input: Option<u32>, output: Option<u32>) -> Result<(), Refused> {
        let shared = self.entered_room()?.shared().ok_or(Refused::NotInRoom)?;
        if let Some(percent) = input {
            let percent = percent.min(MAX_VOLUME);
            shared.local_volume.store(percent, Ordering::SeqCst);
        }
        if let Some(percent) = output {
            let percent = percent.min(MAX_VOLUME);
            shared.master_volume.store(percent, Ordering::SeqCst);
        }
        Ok(())
    }

    pub fn peer_volume(&self, id: Uuid, percent: u32) -> Result<(), Refused> {
        let shared = self.entered_room()?.shared().ok_or(Refused::NotInRoom)?;
        shared.gain_of(id).set_volume(percent.min(MAX_VOLUME));
        Ok(())
    }

    pub async fn settings(&self) -> Result<Settings, Refused> {
        tokio::task::spawn_blocking(|| {
            let choices = |devices: Vec<jamjam::audio::AudioDevice>| {
                devices
                    .into_iter()
                    .map(|device| DeviceChoice {
                        id: device.id.0,
                        name: device.name,
                    })
                    .collect()
            };
            let config = saved_config().map_err(failed)?;
            Ok(Settings {
                inputs: choices(input_devices().map_err(failed)?),
                outputs: choices(output_devices().map_err(failed)?),
                input: config.input_device_id,
                output: config.output_device_id,
                preset: config.preset.name(),
                presets: AudioPreset::all()
                    .into_iter()
                    .map(|preset| preset.name())
                    .collect(),
            })
        })
        .await
        .map_err(failed)?
    }

    pub async fn choose(&self, choice: Choice) -> Result<(), Refused> {
        let _flow = self.flow.try_lock().map_err(|_| Refused::Busy)?;
        if self.room().is_some() {
            return Err(Refused::InRoom);
        }
        tokio::task::spawn_blocking(move || {
            if choice.input.is_some() || choice.output.is_some() {
                save_device_choice(choice.input.as_deref(), choice.output.as_deref())
                    .map_err(failed)?;
            }
            if let Some(preset) = choice.preset {
                save_preset_choice(&preset).map_err(failed)?;
            }
            Ok(())
        })
        .await
        .map_err(failed)?
    }

    pub fn state(&self) -> State {
        State {
            terms_accepted: self.agreed.load(Ordering::SeqCst),
            step: (*lock(&self.step)).map(|step| match step {
                Step::Joining => "joining",
                Step::Creating => "creating",
                Step::Leaving => "leaving",
            }),
            left_alone: self.left_alone.load(Ordering::SeqCst),
            replaced: self.replaced.load(Ordering::SeqCst),
            room: self.room().and_then(|room| room_state(&room)),
        }
    }
}

fn room_state(room: &Room) -> Option<RoomState> {
    let snapshot: Snapshot = room.driver.snapshot();
    let shared = room.shared()?;
    let os_periods_us = jamjam::audio::opened_ways().periods_us();
    let reports = shared.link_reports();
    let in_room = snapshot.room.is_some();
    let (invite_code, participants) = match snapshot.room {
        Some(view) => (view.invite_code, view.participants),
        None => (String::new(), Vec::new()),
    };
    let participants = participants
        .into_iter()
        .filter_map(|participant| {
            let id = Uuid::parse_str(&participant.id).ok()?;
            let report = reports.iter().find(|(peer, _)| *peer == id);
            let roundtrip_ms = report.and_then(|(_, report)| {
                let summary = LinkSummary::of(String::new(), report, os_periods_us);
                (summary.peer_info.is_some() && summary.stats.rtt_ms.is_some())
                    .then(|| breakdown_of(&summary, &room.settings).roundtrip_total_ms)
            });
            Some(ParticipantState {
                name: Untrusted(&participant.name).to_string(),
                link: link_name(report.map(|(_, report)| report.health())),
                audio_mismatch: participant.audio_mismatch,
                roundtrip_ms,
                volume: shared.gain_of(id).volume(),
                id: participant.id,
            })
        })
        .collect();
    let now = Instant::now();
    Some(RoomState {
        in_room,
        invite_code,
        reconnecting: snapshot.signaling_reconnect == Reconnect::Reconnecting,
        reconnect_failed: snapshot.signaling_reconnect == Reconnect::Failed,
        reconnect_refusal: snapshot.signaling_reconnect_error_code,
        participants,
        input_level: shared.input_level.load(Ordering::SeqCst),
        muted: shared.is_muted.load(Ordering::SeqCst),
        monitoring: shared.is_monitoring.load(Ordering::SeqCst),
        input_volume: shared.local_volume.load(Ordering::SeqCst),
        output_volume: shared.master_volume.load(Ordering::SeqCst),
        alone_seconds_left: lock(&room.alone).remaining(now).map(|left| left.as_secs()),
        audio_stopped: !shared.is_active.load(Ordering::SeqCst),
        device_problems: shared
            .device_problems
            .read()
            .map(|problems| problems.clone())
            .unwrap_or_default(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ひとりになってから10分たつと残り時間が0になること() {
        let mut alone = AloneClock::default();
        let start = Instant::now();

        alone.tick(0, start);
        alone.tick(0, start + Duration::from_secs(599));

        assert_eq!(
            alone.remaining(start + Duration::from_secs(599)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(alone.remaining(start + ALONE_LIMIT), Some(Duration::ZERO));
    }

    #[test]
    fn 誰かが入るとひとりの時間を数え直すこと() {
        let mut alone = AloneClock::default();
        let start = Instant::now();

        alone.tick(0, start);
        alone.tick(1, start + Duration::from_secs(500));
        assert_eq!(alone.remaining(start + Duration::from_secs(500)), None);

        alone.tick(0, start + Duration::from_secs(700));
        assert_eq!(
            alone.remaining(start + Duration::from_secs(700)),
            Some(ALONE_LIMIT)
        );
    }

    #[test]
    fn 表示名が空か長すぎるときは入室を断ること() {
        assert!(display_name("  ").is_err());
        assert!(display_name(&"あ".repeat(MAX_NAME_CHARS + 1)).is_err());
        assert_eq!(display_name(" 単体機 ").unwrap(), "単体機");
    }
}
