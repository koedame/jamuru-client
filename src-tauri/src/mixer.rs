//! The mixer: where the faders stand.
//!
//! The backend owns this, not the screen. Each strip - the microphone, and
//! each of the others in the room - has a volume, a pan and (for the others) a
//! mute. The screen reads [`Snapshot`] with `mixer_get`, hears `mixer:changed`
//! when it changes, and acts with one command per operation, so a window that
//! draws this app's screen from another place (the one of someone helping)
//! starts from the faders as they are and follows them.
//!
//! What is heard follows the strips: the microphone's and that of each
//! participant are set on the audio engine as they change, and the
//! microphone's again whenever a session starts.

use std::collections::BTreeMap;
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use uuid::Uuid;

use crate::streaming::StreamingState;

/// Announces a change of the mixer. The payload is the new [`Snapshot`].
pub const CHANGED_EVENT: &str = "mixer:changed";

/// The fader position that is 0 dB: the gain the audio plays at unchanged.
const UNITY_VOLUME: u32 = 80;
/// The top of the fader.
const MAX_VOLUME: u32 = 100;
const MAX_PAN: i32 = 100;

/// The microphone's strip. Whether it is muted, and heard back, are the audio
/// engine's (`streaming_set_mute`, `streaming_set_monitoring`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Strip {
    /// 0 to 100; 80 is 0 dB.
    pub volume: u32,
    /// -100 (left) to 100 (right).
    pub pan: i32,
}

impl Default for Strip {
    fn default() -> Self {
        Self {
            volume: UNITY_VOLUME,
            pan: 0,
        }
    }
}

/// The strip of another participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PeerStrip {
    pub volume: u32,
    pub pan: i32,
    /// Silences them without moving the fader, so unmuting brings it back.
    pub muted: bool,
}

impl Default for PeerStrip {
    fn default() -> Self {
        let Strip { volume, pan } = Strip::default();
        Self {
            volume,
            pan,
            muted: false,
        }
    }
}

impl PeerStrip {
    /// The gain to play them at, in percent of unity gain.
    fn gain_percent(self) -> u32 {
        if self.muted {
            0
        } else {
            gain_percent(self.volume)
        }
    }
}

/// The gain, in percent of unity gain, a fader at `volume` plays at.
fn gain_percent(volume: u32) -> u32 {
    (volume * 100 + UNITY_VOLUME / 2) / UNITY_VOLUME
}

/// The whole mixer at one moment.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapshot {
    /// Rises with every change, so a reader that hears an old snapshot after a
    /// newer one can tell.
    pub revision: u64,
    pub local: Strip,
    /// One strip for each participant of the room, by their id.
    pub peers: BTreeMap<String, PeerStrip>,
}

#[derive(Default)]
struct Inner {
    revision: u64,
    local: Strip,
    peers: BTreeMap<String, PeerStrip>,
}

impl Inner {
    fn view(&self) -> Snapshot {
        Snapshot {
            revision: self.revision,
            local: self.local,
            peers: self.peers.clone(),
        }
    }
}

/// The mixer, managed by Tauri.
#[derive(Default)]
pub struct MixerState {
    inner: Mutex<Inner>,
}

impl MixerState {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn snapshot(&self) -> Snapshot {
        self.lock().view()
    }

    fn local(&self) -> Strip {
        self.lock().local
    }

    fn peer(&self, id: &str) -> PeerStrip {
        self.lock().peers.get(id).copied().unwrap_or_default()
    }

    /// Changes the mixer with `change`, which says whether it changed anything,
    /// and announces the result when it did.
    fn change<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        change: impl FnOnce(&mut Inner) -> bool,
    ) -> Snapshot {
        let (snapshot, changed) = {
            let mut inner = self.lock();
            let changed = change(&mut inner);
            if changed {
                inner.revision += 1;
            }
            (inner.view(), changed)
        };
        if changed {
            if let Err(e) = app.emit(CHANGED_EVENT, &snapshot) {
                tracing::warn!("Could not announce the mixer change: {}", e);
            }
        }
        snapshot
    }

    pub fn carry<R: Runtime>(&self, app: &AppHandle<R>, from: &str, to: &str) {
        let mut moved = None;
        self.change(app, |inner| {
            moved = inner.peers.remove(from);
            if let Some(strip) = moved {
                inner.peers.insert(to.to_string(), strip);
            }
            moved.is_some()
        });
        if let Some(strip) = moved {
            apply_peer(app, to, strip);
        }
        if let (Some(audio), Ok(from), Ok(to)) = (
            app.try_state::<StreamingState>(),
            Uuid::parse_str(from),
            Uuid::parse_str(to),
        ) {
            audio.carry_peer_buffer(from, to);
        }
    }

    /// Gives each of `ids` a strip and drops the strips of anyone else: a
    /// participant who is new stands at the default, and one who left leaves
    /// nothing behind - on the audio engine either.
    pub fn keep_only<R: Runtime>(&self, app: &AppHandle<R>, ids: &[String]) {
        self.change(app, |inner| {
            let before = inner.peers.len();
            inner.peers.retain(|id, _| ids.contains(id));
            let mut changed = inner.peers.len() != before;
            for id in ids {
                if !inner.peers.contains_key(id) {
                    inner.peers.insert(id.clone(), PeerStrip::default());
                    changed = true;
                }
            }
            changed
        });
        if let Some(audio) = app.try_state::<StreamingState>() {
            let peers: Vec<Uuid> = ids
                .iter()
                .filter_map(|id| Uuid::parse_str(id).ok())
                .collect();
            audio.keep_peer_gains(&peers);
            audio.keep_peer_buffers(&peers);
        }
    }
}

/// Sets `audio` to the microphone's strip and to `peer`'s, a participant an
/// audio link is about to be opened to. They are heard with the faders where
/// they stand.
pub async fn set_on_audio<R: Runtime>(app: &AppHandle<R>, peer: &str) {
    let mixer = app.state::<MixerState>();
    apply_local(app, mixer.local()).await;
    apply_peer(app, peer, mixer.peer(peer));
}

async fn apply_local<R: Runtime>(app: &AppHandle<R>, strip: Strip) {
    let audio = app.state::<StreamingState>();
    audio.set_local_volume(gain_percent(strip.volume));
    audio.set_local_pan(strip.pan);
}

/// Sets how `peer` is played. Heard on the next frame when there is an audio
/// link to them, and kept for when there is.
fn apply_peer<R: Runtime>(app: &AppHandle<R>, peer: &str, strip: PeerStrip) {
    let Ok(peer) = Uuid::parse_str(peer) else {
        return;
    };
    let audio = app.state::<StreamingState>();
    audio.set_peer_volume(peer, strip.gain_percent());
    audio.set_peer_pan(peer, strip.pan);
}

async fn set_local<R: Runtime>(app: &AppHandle<R>, edit: impl FnOnce(&mut Strip)) -> Snapshot {
    let mixer = app.state::<MixerState>();
    let snapshot = mixer.change(app, |inner| {
        let before = inner.local;
        edit(&mut inner.local);
        inner.local != before
    });
    apply_local(app, snapshot.local).await;
    snapshot
}

async fn set_peer<R: Runtime>(
    app: &AppHandle<R>,
    peer: &str,
    edit: impl FnOnce(&mut PeerStrip),
) -> Result<Snapshot, String> {
    let mixer = app.state::<MixerState>();
    let mut known = true;
    let snapshot = mixer.change(app, |inner| match inner.peers.get_mut(peer) {
        Some(strip) => {
            let before = *strip;
            edit(strip);
            *strip != before
        }
        None => {
            known = false;
            false
        }
    });
    if !known {
        return Err(format!("There is no participant {} in the room", peer));
    }
    apply_peer(app, peer, snapshot.peers[peer]);
    Ok(snapshot)
}

// =============================================================================
// Commands
// =============================================================================

/// The mixer as it is.
#[tauri::command]
pub fn mixer_get(state: tauri::State<'_, MixerState>) -> Snapshot {
    state.snapshot()
}

/// Moves the microphone's fader.
#[tauri::command]
pub async fn mixer_set_local_volume(volume: u32, app: AppHandle) -> Snapshot {
    set_local(&app, |strip| strip.volume = volume.min(MAX_VOLUME)).await
}

/// Moves the microphone's pan.
#[tauri::command]
pub async fn mixer_set_local_pan(pan: i32, app: AppHandle) -> Snapshot {
    set_local(&app, |strip| strip.pan = pan.clamp(-MAX_PAN, MAX_PAN)).await
}

/// Moves the fader of the participant `peer_id`.
#[tauri::command]
pub async fn mixer_set_peer_volume(
    peer_id: String,
    volume: u32,
    app: AppHandle,
) -> Result<Snapshot, String> {
    set_peer(&app, &peer_id, |strip| {
        strip.volume = volume.min(MAX_VOLUME)
    })
    .await
}

/// Moves the pan of the participant `peer_id`.
#[tauri::command]
pub async fn mixer_set_peer_pan(
    peer_id: String,
    pan: i32,
    app: AppHandle,
) -> Result<Snapshot, String> {
    set_peer(&app, &peer_id, |strip| {
        strip.pan = pan.clamp(-MAX_PAN, MAX_PAN)
    })
    .await
}

/// Mutes or unmutes the participant `peer_id`.
#[tauri::command]
pub async fn mixer_set_peer_muted(
    peer_id: String,
    muted: bool,
    app: AppHandle,
) -> Result<Snapshot, String> {
    set_peer(&app, &peer_id, |strip| strip.muted = muted).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::test::{mock_app, MockRuntime};
    use tauri::Listener;

    fn app() -> tauri::App<MockRuntime> {
        let app = mock_app();
        app.manage(MixerState::new());
        app.manage(StreamingState::new());
        app
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(ToString::to_string).collect()
    }

    fn peer_ids(snapshot: Snapshot) -> Vec<String> {
        snapshot.peers.into_keys().collect()
    }

    /// The ids of two participants, as the room gives them
    const BEN: &str = "00000000-0000-0000-0000-000000000002";
    const CHO: &str = "00000000-0000-0000-0000-000000000003";

    /// The volume (percent of unity gain) and pan `peer` is played at, or
    /// `None` when the audio keeps nothing for them
    fn heard_at(app: &tauri::App<MockRuntime>, peer: &str) -> Option<(u32, i32)> {
        app.state::<StreamingState>()
            .peer_gain(Uuid::parse_str(peer).unwrap())
    }

    #[test]
    fn a_fader_is_at_80_is_zero_db_and_plays_the_audio_unchanged() {
        assert_eq!(gain_percent(80), 100);
        assert_eq!(gain_percent(0), 0);
        assert_eq!(gain_percent(100), 125);
    }

    #[test]
    fn a_participant_is_in_the_room_gets_a_strip_at_the_default_and_one_who_left_loses_theirs() {
        let app = app();
        let mixer = app.state::<MixerState>();

        mixer.keep_only(app.handle(), &ids(&["a", "b"]));
        assert_eq!(peer_ids(mixer.snapshot()), ["a", "b"]);
        assert_eq!(mixer.snapshot().peers["a"], PeerStrip::default());

        mixer.keep_only(app.handle(), &ids(&["b"]));
        assert_eq!(peer_ids(mixer.snapshot()), ["b"]);
    }

    #[test]
    fn the_room_is_as_it_was_says_nothing_new() {
        let app = app();
        let mixer = app.state::<MixerState>();
        mixer.keep_only(app.handle(), &ids(&["a"]));
        let revision = mixer.snapshot().revision;

        mixer.keep_only(app.handle(), &ids(&["a"]));

        assert_eq!(mixer.snapshot().revision, revision);
    }

    #[tokio::test]
    async fn a_fader_is_moved_is_kept_and_announced_with_a_rising_revision() {
        let app = app();
        let handle = app.handle().clone();
        app.state::<MixerState>().keep_only(&handle, &ids(&["a"]));
        let heard = std::sync::Arc::new(Mutex::new(Vec::new()));
        let listener = heard.clone();
        handle.listen_any(CHANGED_EVENT, move |event| {
            listener.lock().unwrap().push(event.payload().to_string());
        });

        let first = set_peer(&handle, "a", |strip| strip.volume = 30)
            .await
            .unwrap();
        let second = set_peer(&handle, "a", |strip| strip.pan = -40)
            .await
            .unwrap();

        assert_eq!(second.peers["a"].volume, 30);
        assert_eq!(second.peers["a"].pan, -40);
        assert!(second.revision > first.revision);
        assert_eq!(app.state::<MixerState>().snapshot(), second);
        // Each move is announced once, with the strip it ended at.
        for _ in 0..50 {
            if heard.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        let heard = heard.lock().unwrap();
        assert_eq!(heard.len(), 2);
        assert!(heard[1].contains("\"pan\":-40"), "{}", heard[1]);
    }

    #[tokio::test]
    async fn a_fader_is_moved_to_where_it_is_announces_nothing() {
        let app = app();
        let handle = app.handle().clone();
        app.state::<MixerState>().keep_only(&handle, &ids(&["a"]));
        let revision = app.state::<MixerState>().snapshot().revision;

        set_peer(&handle, "a", |strip| strip.volume = UNITY_VOLUME)
            .await
            .unwrap();

        assert_eq!(app.state::<MixerState>().snapshot().revision, revision);
    }

    #[tokio::test]
    async fn a_participant_who_is_not_in_the_room_is_refused_and_changes_nothing() {
        let app = app();
        let handle = app.handle().clone();
        app.state::<MixerState>().keep_only(&handle, &ids(&["a"]));
        let before = app.state::<MixerState>().snapshot();

        let refused = set_peer(&handle, "nobody", |strip| strip.muted = true).await;

        assert!(refused.is_err());
        assert_eq!(app.state::<MixerState>().snapshot(), before);
    }

    #[tokio::test]
    async fn the_microphone_is_moved_is_set_on_the_audio_in_percent_of_unity_gain() {
        let app = app();
        let handle = app.handle().clone();

        set_local(&handle, |strip| {
            strip.volume = 40;
            strip.pan = 25;
        })
        .await;

        assert_eq!(app.state::<StreamingState>().local_gain(), (50, 25));
    }

    /// The bug this guards: only the strip of the one participant the audio
    /// went to was set on the audio, so in a room of three the fader of the
    /// other did nothing.
    #[tokio::test]
    async fn the_fader_of_any_participant_is_moved_sets_how_that_one_is_played_and_no_one_else() {
        let app = app();
        let handle = app.handle().clone();
        app.state::<MixerState>()
            .keep_only(&handle, &ids(&[BEN, CHO]));

        set_peer(&handle, CHO, |strip| {
            strip.volume = 40;
            strip.pan = -30;
        })
        .await
        .unwrap();
        set_peer(&handle, BEN, |strip| strip.muted = true)
            .await
            .unwrap();

        assert_eq!(heard_at(&app, CHO), Some((50, -30)));
        assert_eq!(heard_at(&app, BEN), Some((0, 0)));
    }

    #[tokio::test]
    async fn a_participant_leaves_the_room_leaves_nothing_on_the_audio() {
        let app = app();
        let handle = app.handle().clone();
        let mixer = app.state::<MixerState>();
        mixer.keep_only(&handle, &ids(&[BEN, CHO]));
        set_peer(&handle, BEN, |strip| strip.volume = 40)
            .await
            .unwrap();
        set_peer(&handle, CHO, |strip| strip.volume = 40)
            .await
            .unwrap();

        mixer.keep_only(&handle, &ids(&[CHO]));

        assert_eq!(heard_at(&app, BEN), None);
        assert_eq!(heard_at(&app, CHO), Some((50, 0)));
    }

    #[tokio::test]
    async fn a_muted_participant_comes_back_under_a_new_id_stays_muted_on_the_screen_and_the_audio()
    {
        let app = app();
        let handle = app.handle().clone();
        let mixer = app.state::<MixerState>();
        let audio = app.state::<StreamingState>();
        mixer.keep_only(&handle, &ids(&[BEN]));
        set_peer(&handle, BEN, |strip| {
            strip.volume = 40;
            strip.muted = true;
        })
        .await
        .unwrap();
        let (ben, cho) = (Uuid::parse_str(BEN).unwrap(), Uuid::parse_str(CHO).unwrap());
        let link = audio.shared().gain_of(ben);
        let buffer = audio.shared().buffer_of(ben);

        mixer.carry(&handle, BEN, CHO);
        mixer.keep_only(&handle, &ids(&[CHO]));
        assert_eq!(link.volume(), 0);
        set_on_audio(&handle, CHO).await;
        audio.shared().rename_peer(ben, cho, link.clone());

        let strip = mixer.snapshot().peers[CHO];
        assert_eq!((strip.volume, strip.muted), (40, true));
        assert_eq!(link.volume(), 0);
        assert_eq!(heard_at(&app, CHO), Some((0, 0)));
        assert!(std::sync::Arc::ptr_eq(
            &audio.shared().buffer_of(cho),
            &buffer
        ));
    }

    #[tokio::test]
    async fn a_fader_is_moved_before_the_audio_has_taken_the_new_id_is_what_is_heard() {
        let app = app();
        let handle = app.handle().clone();
        let mixer = app.state::<MixerState>();
        let audio = app.state::<StreamingState>();
        mixer.keep_only(&handle, &ids(&[BEN]));
        let (ben, cho) = (Uuid::parse_str(BEN).unwrap(), Uuid::parse_str(CHO).unwrap());
        let link = audio.shared().gain_of(ben);
        mixer.carry(&handle, BEN, CHO);
        mixer.keep_only(&handle, &ids(&[CHO]));

        set_peer(&handle, CHO, |strip| strip.volume = 40)
            .await
            .unwrap();
        audio.shared().rename_peer(ben, cho, link.clone());

        assert_eq!(link.volume(), 50);
        assert_eq!(heard_at(&app, CHO), Some((50, 0)));
    }

    #[tokio::test]
    async fn a_link_is_opened_with_the_faders_where_they_stand_muted_being_silence() {
        let app = app();
        let handle = app.handle().clone();
        let mixer = app.state::<MixerState>();
        mixer.keep_only(&handle, &ids(&[BEN]));
        set_local(&handle, |strip| strip.volume = 100).await;
        set_peer(&handle, BEN, |strip| {
            strip.volume = 40;
            strip.pan = -30;
        })
        .await
        .unwrap();

        set_on_audio(&handle, BEN).await;
        assert_eq!(heard_at(&app, BEN), Some((50, -30)));
        assert_eq!(app.state::<StreamingState>().local_gain().0, 125);

        set_peer(&handle, BEN, |strip| strip.muted = true)
            .await
            .unwrap();
        set_on_audio(&handle, BEN).await;
        assert_eq!(heard_at(&app, BEN), Some((0, -30)));
    }

    #[tokio::test]
    async fn the_app_is_started_again_has_the_faders_at_their_defaults_wherever_they_were_moved() {
        let before = app();
        let handle = before.handle().clone();
        before
            .state::<MixerState>()
            .keep_only(&handle, &ids(&["a"]));
        set_local(&handle, |strip| {
            strip.volume = 40;
            strip.pan = 25;
        })
        .await;
        set_peer(&handle, "a", |strip| strip.volume = 30)
            .await
            .unwrap();

        let again = app();
        again
            .state::<MixerState>()
            .keep_only(again.handle(), &ids(&["a"]));
        let start = again.state::<MixerState>().snapshot();

        assert_eq!((start.local.volume, start.local.pan), (80, 0));
        let peer = start.peers["a"];
        assert_eq!((peer.volume, peer.pan, peer.muted), (80, 0, false));
    }
}
