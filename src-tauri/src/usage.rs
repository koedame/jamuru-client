//! Usage reporting in the app (`jamjam::telemetry`)
//!
//! Holds the reporter for the app's lifetime and connects it to what the app
//! does: launch, a change of settings or audio device, joining and leaving a
//! room, errors, a panic. While the user has "usage reporting" off, every call
//! here does nothing.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use jamjam::audio_session::SessionError;
use jamjam::config::AppConfig;
use jamjam::network::{ClientInfo, NetworkError, SignalingFailure};
use jamjam::telemetry::{
    snapshot, AppStart, AudioEnv, Component, EndReason, ErrorCode, EventBody, Hang, HttpTransport,
    NoTransport, ReadAudioEnv, SessionMode, Transport, UsageReporter,
};
use tauri::{AppHandle, Manager, Runtime};

use crate::streaming::StreamingState;
use crate::watchdog;

/// How often the open session's link is read for the totals.
#[cfg(not(test))]
const SAMPLE_INTERVAL: Duration = Duration::from_secs(2);
#[cfg(test)]
const SAMPLE_INTERVAL: Duration = Duration::from_millis(20);

/// How long a change of settings or devices must stay quiet before it is
/// reported, so a run of changes goes out as its last state.
#[cfg(not(test))]
const CHANGE_SETTLE: Duration = Duration::from_secs(2);
#[cfg(test)]
const CHANGE_SETTLE: Duration = Duration::from_millis(50);

/// Runs a task that waits out `CHANGE_SETTLE` before it reports. In tests it
/// runs on the test's own runtime, so a test with a paused clock decides when
/// the wait is over instead of racing a real timer on another runtime.
#[cfg(not(test))]
fn spawn_settling(task: impl std::future::Future<Output = ()> + Send + 'static) {
    tauri::async_runtime::spawn(task);
}
#[cfg(test)]
fn spawn_settling(task: impl std::future::Future<Output = ()> + Send + 'static) {
    let handle = tokio::spawn(task);
    SETTLING.with(|tasks| tasks.borrow_mut().push(handle));
}

#[cfg(test)]
thread_local! {
    /// The tasks `spawn_settling` started on this test's thread, for
    /// `tests::let_the_changes_settle` to wait for.
    static SETTLING: std::cell::RefCell<Vec<tokio::task::JoinHandle<()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// How long the audio devices may take to describe. A driver that has hung
/// never answers, and what is being reported is not worth waiting for.
#[cfg(not(test))]
const AUDIO_ENV_TIMEOUT: Duration = jamjam::audio::LIST_TIMEOUT;
#[cfg(test)]
const AUDIO_ENV_TIMEOUT: Duration = Duration::from_secs(1);

/// The longest the app waits to send the last events when it is closed.
#[cfg(not(test))]
const EXIT_FLUSH_TIMEOUT: Duration = Duration::from_secs(2);
#[cfg(test)]
const EXIT_FLUSH_TIMEOUT: Duration = Duration::from_millis(50);

/// Tauri-managed state: the reporter.
#[derive(Clone)]
pub struct UsageState {
    reporter: UsageReporter,
    changes: Arc<Changes>,
    read_audio_env: ReadAudioEnv,
    /// A hang found at startup while reporting was off: not yet folded into
    /// the reporter (that needs consent), waiting for the screen to ask the
    /// user and answer with `usage_send_previous_hang`.
    pending_hang: Arc<Mutex<Option<PendingHang>>>,
}

struct PendingHang {
    hang: Hang,
    launch_id: String,
    app_version: String,
}

/// What was last reported about the machine's settings and audio devices,
/// and the count of changes seen so far. A change is reported only when its
/// state differs from the last one reported, and only if no newer change
/// arrived while it settled.
#[derive(Default)]
struct Changes {
    settings_seen: AtomicU64,
    devices_seen: AtomicU64,
    reported_app_start: Mutex<Option<AppStart>>,
    reported_audio_env: Mutex<Option<AudioEnv>>,
}

impl UsageState {
    /// The reporter for this launch, on or off as `config` says.
    pub fn new(config: &AppConfig, app_version: &str) -> Self {
        let transport: Arc<dyn Transport> = match HttpTransport::for_build() {
            Some(http) => Arc::new(http),
            None => Arc::new(NoTransport),
        };
        Self::with_reporter(UsageReporter::new(
            jamjam::telemetry::state_dir(),
            app_version,
            transport,
            config.usage_reporting_on(),
        ))
    }

    pub fn with_reporter(reporter: UsageReporter) -> Self {
        Self {
            reporter,
            changes: Arc::default(),
            read_audio_env: Arc::new(snapshot::audio_env),
            pending_hang: Arc::default(),
        }
    }

    /// What `watchdog::previous_incident` found at startup, if anything, and
    /// what an earlier launch found but never got to show
    /// (`watchdog::read_pending_hang`) - a restart (the app updating itself
    /// included) is a normal exit, so it does not on its own mean the
    /// confirmation screen has asked yet. While reporting is already on,
    /// this is queued at once like a crash and the pending file is cleared;
    /// `jamuru.log` is not attached, because reporting being on covers
    /// the aggregated items only and the log can carry other people's
    /// identifiers. While it is off, it is kept (in memory and on
    /// disk, so a further restart before the screen asks still finds it)
    /// until the screen asks and answers (`usage_previous_hang`,
    /// `usage_send_previous_hang`).
    pub fn apply_previous_incident(&self, incident: Option<(Hang, String, String)>) {
        let dir = self.reporter.state_dir();
        let incident = incident.or_else(|| dir.and_then(watchdog::read_pending_hang));
        let Some((hang, launch_id, app_version)) = incident else {
            return;
        };
        if self.reporter.is_enabled() {
            self.reporter
                .record_previous_hang(hang, &launch_id, &app_version);
            if let Some(dir) = dir {
                watchdog::clear_pending_hang(dir);
            }
        } else {
            if let Some(dir) = dir {
                watchdog::save_pending_hang(dir, hang, &launch_id, &app_version);
            }
            *self.pending_hang.lock().unwrap() = Some(PendingHang {
                hang,
                launch_id,
                app_version,
            });
        }
    }

    /// The one pending hang report, if there is one, removed either way it
    /// is about to be used next (sent or discarded): clears the disk copy
    /// `apply_previous_incident` may have saved alongside it, so neither is
    /// found again by a launch after this one.
    fn take_pending_hang(&self) -> Option<PendingHang> {
        let pending = self.pending_hang.lock().unwrap().take();
        if pending.is_some() {
            if let Some(dir) = self.reporter.state_dir() {
                watchdog::clear_pending_hang(dir);
            }
        }
        pending
    }

    pub fn reporter(&self) -> &UsageReporter {
        &self.reporter
    }

    /// What this app tells the server about itself when it enters a room
    /// ([`ClientInfo`]), whether or not usage reporting is on. Built by
    /// [`jamjam::telemetry::client_info`], which the CLI calls too; this adds
    /// the WebView version, which only the app knows.
    pub async fn client_info(&self, config: &AppConfig) -> ClientInfo {
        let app_version = self.reporter.app_version().to_string();
        let share_devices = config.usage_reporting_on();
        let config = config.clone();
        let read = self.read_audio_env.clone();
        let machine = app_start_of(&config);
        tauri::async_runtime::spawn_blocking(move || {
            jamjam::telemetry::client_info(
                &app_version,
                machine,
                &config,
                share_devices,
                read,
                AUDIO_ENV_TIMEOUT,
            )
        })
        .await
        .expect("building the room entry information does not panic")
    }

    /// Reports this launch: the crash of the last one if there was one, then
    /// what this machine is like. Sent in the background.
    pub fn report_launch(&self, config: AppConfig) {
        let reporter = self.reporter.clone();
        let changes = self.changes.clone();
        let read_audio_env = self.read_audio_env.clone();
        tauri::async_runtime::spawn(async move {
            reporter.report_previous_crash();
            let app_start = app_start_of(&config);
            *changes.reported_app_start.lock().unwrap() = Some(app_start.clone());
            reporter.record(EventBody::AppStart(app_start));
            let audio_env = audio_env_within(
                read_audio_env,
                config.input_device_id.clone(),
                config.output_device_id.clone(),
            )
            .await;
            if let Some(audio_env) = audio_env {
                *changes.reported_audio_env.lock().unwrap() = Some(audio_env.clone());
                reporter.record(EventBody::AudioEnv(audio_env));
            }
            reporter.flush().await;
        });
    }

    /// The settings file was saved. Follows the `usage_reporting` setting,
    /// then reports the settings again if they now differ from the last
    /// `app_start` sent. Turning reporting on reports the whole launch, which
    /// already carries the settings.
    pub fn settings_saved(&self, config: &AppConfig) {
        let was_enabled = self.reporter.is_enabled();
        self.apply_setting(config);
        if !was_enabled || !self.reporter.is_enabled() {
            return;
        }
        let seen = self.changes.settings_seen.fetch_add(1, Ordering::SeqCst) + 1;
        let (reporter, changes, config) =
            (self.reporter.clone(), self.changes.clone(), config.clone());
        spawn_settling(async move {
            tokio::time::sleep(CHANGE_SETTLE).await;
            if changes.settings_seen.load(Ordering::SeqCst) != seen {
                return;
            }
            let app_start = app_start_of(&config);
            {
                let mut reported = changes.reported_app_start.lock().unwrap();
                if reported.as_ref() == Some(&app_start) {
                    return;
                }
                *reported = Some(app_start.clone());
            }
            reporter.record(EventBody::AppStart(app_start));
            reporter.flush().await;
        });
    }

    /// The user chose another input or output device (`None`: the OS
    /// default). Reports the devices in use if they now differ from the last
    /// `audio_env` sent.
    pub fn devices_selected(&self, input_id: Option<String>, output_id: Option<String>) {
        if !self.reporter.is_enabled() {
            return;
        }
        let seen = self.changes.devices_seen.fetch_add(1, Ordering::SeqCst) + 1;
        let (reporter, changes) = (self.reporter.clone(), self.changes.clone());
        let read_audio_env = self.read_audio_env.clone();
        spawn_settling(async move {
            tokio::time::sleep(CHANGE_SETTLE).await;
            if changes.devices_seen.load(Ordering::SeqCst) != seen {
                return;
            }
            let Some(audio_env) = audio_env_within(read_audio_env, input_id, output_id).await
            else {
                return;
            };
            {
                let mut reported = changes.reported_audio_env.lock().unwrap();
                if reported.as_ref() == Some(&audio_env) {
                    return;
                }
                *reported = Some(audio_env.clone());
            }
            reporter.record(EventBody::AudioEnv(audio_env));
            reporter.flush().await;
        });
    }

    /// Follows a change of the `usage_reporting` setting. Turning it on
    /// reports this launch at once; turning it off throws away what was kept.
    pub fn apply_setting(&self, config: &AppConfig) {
        match (config.usage_reporting_on(), self.reporter.is_enabled()) {
            (true, false) => {
                self.reporter.set_enabled(true);
                if self.reporter.is_enabled() {
                    self.report_launch(config.clone());
                }
            }
            (false, true) => self.reporter.set_enabled(false),
            _ => {}
        }
    }

    /// Sends what is waiting, in the background.
    pub fn flush_in_background(&self) {
        let reporter = self.reporter.clone();
        tauri::async_runtime::spawn(async move { reporter.flush().await });
    }

    /// The user made or joined a room. `participants` counts them too.
    pub fn session_started<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        mode: SessionMode,
        participants: u32,
    ) {
        let Some(session_id) = self.reporter.begin_session(mode) else {
            return;
        };
        self.reporter
            .with_session(|tally| tally.set_participants(participants));
        spawn_sampler(app.clone(), session_id);
    }

    /// The session ended for `reason`. Its totals go out at once.
    pub fn session_ended(&self, streaming: &StreamingState, reason: EndReason) {
        if self.reporter.session_id().is_none() {
            return;
        }
        read_link(streaming, &self.reporter);
        self.reporter.end_session(reason);
        self.flush_in_background();
    }

    /// The room was told `candidates` as the user's addresses, found with the router asked
    /// (or not) as `streaming` last did: the session keeps the addresses and how that went.
    pub fn addresses_told(
        &self,
        streaming: &StreamingState,
        candidates: &[jamjam::network::AddressCandidate],
    ) {
        let router_result = streaming.router_result();
        self.reporter.with_session(|tally| {
            tally.set_local_candidates(candidates);
            tally.set_upnp(router_result);
        });
    }

    pub fn participant_joined(&self) {
        self.reporter
            .with_session(|tally| tally.participant_joined());
    }

    pub fn participant_left(&self) {
        self.reporter.with_session(|tally| tally.participant_left());
    }

    /// The app is closing: closes an open session and gives the last events
    /// a moment to go out.
    pub fn app_exiting(&self, streaming: &StreamingState) {
        if !self.reporter.is_enabled() {
            return;
        }
        if self.reporter.session_id().is_some() {
            read_link(streaming, &self.reporter);
            self.reporter.end_session(EndReason::AppQuit);
        }
        let reporter = self.reporter.clone();
        let (done, waiting) = mpsc::channel();
        // `flush` can get stuck in a call that never yields back to the
        // executor (seen hanging in network setup on macOS, never on
        // Windows). A `tokio::time::timeout` around it, run with `block_on`
        // on this thread, cannot bound that: both the timeout and the flush
        // are polled by the same call, so a flush that never returns from a
        // single poll never lets the timeout be checked either. Running it
        // on a thread of its own instead - the same fix `restart` already
        // applies to a main thread stuck elsewhere - means only
        // that thread is left stuck; this one moves on once the OS-timed
        // wait below elapses regardless.
        thread::spawn(move || {
            tauri::async_runtime::block_on(async move {
                let _ = tokio::time::timeout(EXIT_FLUSH_TIMEOUT, reporter.flush()).await;
            });
            let _ = done.send(());
        });
        let _ = waiting.recv_timeout(EXIT_FLUSH_TIMEOUT + Duration::from_millis(500));
    }
}

/// This launch's `app_start`: the machine and the settings in `config`.
fn app_start_of(config: &AppConfig) -> AppStart {
    let mut app_start = snapshot::app_start(config);
    app_start.webview_version = tauri::webview_version()
        .ok()
        .and_then(|version| major_of(&version));
    app_start
}

/// The `audio_env` for the devices with these ids, or `None` when the drivers
/// do not answer in time. Asking a driver that hung never returns, so it is
/// asked on a thread of its own: no task of the runtime waits for it, and
/// what is not known is not reported.
async fn audio_env_within(
    read: ReadAudioEnv,
    input_id: Option<String>,
    output_id: Option<String>,
) -> Option<AudioEnv> {
    tauri::async_runtime::spawn_blocking(move || {
        jamjam::telemetry::read_audio_env_within(read, input_id, output_id, AUDIO_ENV_TIMEOUT)
    })
    .await
    .ok()?
}

/// The NDJSON the next send will contain, for the "what is sent" view.
#[tauri::command]
pub fn usage_preview(state: tauri::State<'_, UsageState>) -> String {
    state.reporter.preview_ndjson()
}

/// A hang found at startup while usage reporting is off, if there is one
/// still waiting for the user to say whether to send it. `None` once it has
/// been answered (`usage_send_previous_hang`) or if reporting is already on
/// (it went out with the rest, unasked, the way a crash does).
#[tauri::command]
pub fn usage_previous_hang(state: tauri::State<'_, UsageState>) -> Option<Hang> {
    state.pending_hang.lock().unwrap().as_ref().map(|p| p.hang)
}

/// Whether answering "send" to [`usage_previous_hang`] also attaches
/// `jamuru.log` ([`attaches_log`]), so the confirmation screen can say so
/// accurately.
#[tauri::command]
pub fn usage_previous_hang_attaches_log(app: AppHandle) -> bool {
    attaches_log(&app)
}

/// Before 1.0.0, only verification users run the app, so the confirmed hang
/// report also attaches `jamuru.log` through the "Report a problem"
/// send path. The automatic one sent while reporting is already on never
/// does. From 1.0.0 neither does.
fn major_attaches_log(major: u64) -> bool {
    major < 1
}

fn attaches_log<R: Runtime>(app: &AppHandle<R>) -> bool {
    major_attaches_log(app.package_info().version.major)
}

/// The comment sent with the `jamuru.log` [`attaches_log`] attaches to the
/// confirmed hang report, naming the stage and launch it is
/// about so a report read on the server side does not need to be matched up
/// with the structured `hang` event by anything but this text (the same
/// `launch_id` is on both).
fn hang_report_comment(hang: &Hang, launch_id: &str) -> String {
    format!(
        "(automatic report: did not exit cleanly last time, stuck while {:?}; launch {launch_id})",
        hang.stage
    )
}

/// Answers the one pending hang report: `send` true sends it on its own,
/// without turning `usage_reporting` on; `send` false discards it. Either
/// way, `usage_previous_hang` returns `None` afterwards.
///
/// While `send` is true and [`attaches_log`] holds, this also sends
/// `jamuru.log` through the same path "Report a problem" uses
/// (`report_problem::send_log_report`), so the two features share one
/// receiver and one body shape instead of a second one being built here.
/// That send is best-effort: a failure is logged and does not
/// change the `Ok(())` this returns, matching `send_one_off_hang` itself
/// not surfacing a delivery failure either.
#[tauri::command]
pub async fn usage_send_previous_hang(app: AppHandle, send: bool) -> Result<(), String> {
    send_previous_hang(&app, send).await
}

/// Sending refuses until the user has agreed to the terms, and leaves the
/// pending report where it is, so it can still be answered after agreeing.
/// Discarding reaches nothing, so it needs no agreement.
async fn send_previous_hang<R: Runtime>(app: &AppHandle<R>, send: bool) -> Result<(), String> {
    if send {
        crate::terms::require_accepted(app)?;
    }
    let state = app.state::<UsageState>();
    let Some(pending) = state.take_pending_hang() else {
        return Ok(());
    };
    if send {
        state
            .reporter()
            .clone()
            .send_one_off_hang(pending.hang, &pending.launch_id, &pending.app_version)
            .await;
        if attaches_log(app) {
            let comment = hang_report_comment(&pending.hang, &pending.launch_id);
            if let Err(err) = crate::report_problem::send_log_report(app, &comment).await {
                tracing::warn!("hang report: could not attach jamuru.log: {err}");
            }
        }
    }
    Ok(())
}

/// Reads the streaming totals into the open session: underruns and
/// reconnects since the last reading, and one reading of each link. The
/// packets FEC rebuilt are totalled over the links.
///
/// `StreamingState` counts from zero each time streaming starts, so a total
/// that went down means a new start and its whole value is new. (A new start
/// that passes the old total before the next reading is counted short.)
fn read_link(streaming: &StreamingState, reporter: &UsageReporter) {
    let readings = streaming.link_readings();
    let (underruns, reconnects) = (streaming.underruns(), streaming.reconnects());
    let (link, giveups) = (streaming.link_snapshot(), streaming.silence_giveups());
    let link_failures = streaming.link_failures();
    let mut new_giveups = 0;
    reporter.with_session(|tally| {
        for (rtt_ms, loss_rate, _) in &readings {
            tally.sample(*rtt_ms, *loss_rate);
        }
        let fec_totals: Vec<u64> = readings.iter().filter_map(|reading| reading.2).collect();
        if !fec_totals.is_empty() {
            tally.sample_fec_total(fec_totals.iter().sum());
        }
        tally.add_xruns_total(underruns);
        tally.add_reconnects_total(reconnects);
        tally.set_link(link);
        tally.add_link_failures_total(link_failures);
        new_giveups = tally.new_silence_giveups(giveups);
    });
    for _ in 0..new_giveups {
        reporter.record_error(Component::Ice, ErrorCode::NoPackets);
    }
}

fn spawn_sampler<R: Runtime>(app: AppHandle<R>, session_id: String) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(SAMPLE_INTERVAL).await;
            let usage = app.state::<UsageState>();
            if usage.reporter.session_id().as_deref() != Some(session_id.as_str()) {
                return;
            }
            read_link(&app.state::<StreamingState>(), &usage.reporter);
        }
    });
}

/// The major number of a version (`128.0.6613.84` -> `128`), or `None` when it
/// does not start with a short number.
fn major_of(version: &str) -> Option<String> {
    let major = version.split('.').next()?;
    (!major.is_empty() && major.len() <= 4 && major.bytes().all(|b| b.is_ascii_digit()))
        .then(|| major.to_string())
}

/// Records why streaming failed, from the error the session ended with.
/// Only the kind of failure is kept.
pub fn record_streaming_failure(reporter: &UsageReporter, error: &SessionError) {
    if let Some((component, code)) = classify_streaming_error(error) {
        reporter.record_error(component, code);
    }
}

/// What kind of failure `error` is, when the app could not reach the
/// signaling server. Only the kind is kept: the message can carry an address.
pub fn signaling_connect_failure_code(error: &NetworkError) -> ErrorCode {
    match error {
        NetworkError::SignalingUnreachable { failure, .. } => match failure {
            SignalingFailure::Http4xx => ErrorCode::Http4xx,
            SignalingFailure::Http5xx => ErrorCode::Http5xx,
            SignalingFailure::Timeout => ErrorCode::Timeout,
            SignalingFailure::Tls => ErrorCode::Tls,
            SignalingFailure::Dns => ErrorCode::Dns,
            SignalingFailure::Other => ErrorCode::ConnectFailed,
        },
        NetworkError::ClockSkew { .. } => ErrorCode::Http4xx,
        _ => ErrorCode::ConnectFailed,
    }
}

/// What kind of failure `error` is, when a signaling connection that was up
/// stopped delivering: the server closing it is told apart from the rest.
pub fn signaling_loss_code(error: &NetworkError) -> ErrorCode {
    match error {
        NetworkError::ConnectionClosed | NetworkError::Replaced => ErrorCode::WsClosed,
        _ => ErrorCode::Disconnected,
    }
}

/// What a session that ended in failure says about where it failed. It
/// is told by the kind of the failure, never by its message.
///
/// `None`: not a failure of the user's setup (a test or the CLI writing the
/// output to a file), so nothing is reported.
fn classify_streaming_error(error: &SessionError) -> Option<(Component, ErrorCode)> {
    match error {
        SessionError::Socket(_) => Some((Component::Ice, ErrorCode::StreamFailed)),
        // One driver opens the input and the output together; the output is
        // the side the session cannot go on without
        SessionError::Asio(_) | SessionError::Playback(_) => {
            Some((Component::AudioOutput, ErrorCode::DeviceOpenFailed))
        }
        SessionError::OutputFile(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jamjam::telemetry::HangStage;

    /// The whole path a room takes through the app: the session opens, the
    /// sampler reads the link on its own timer, a peer joins, and leaving
    /// closes the session and stops the sampler. Runs on a mock app, so the
    /// state lookups and the spawned tasks are the ones the real app uses.
    #[tokio::test]
    async fn when_a_room_is_joined_and_left_the_session_is_recorded_and_the_sampler_stops() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            Arc::new(NoTransport),
            true,
        );
        let app = tauri::test::mock_app();
        app.manage(UsageState::with_reporter(reporter.clone()));
        app.manage(StreamingState::new());
        let usage = app.state::<UsageState>();

        usage.session_started(app.handle(), SessionMode::Join, 3);
        let session_id = reporter.session_id().expect("the session is open");
        // Long enough for the sampler to have read the link several times.
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(reporter.session_id().as_deref(), Some(session_id.as_str()));
        usage.participant_joined();
        usage.session_ended(&app.state::<StreamingState>(), EndReason::Left);

        assert_eq!(reporter.session_id(), None);
        let lines: Vec<serde_json::Value> = reporter
            .preview_ndjson()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert_eq!(lines[0]["event"], "session_start");
        assert_eq!(lines[0]["mode"], "join");
        assert_eq!(lines[1]["event"], "session_end");
        assert_eq!(lines[1]["session_id"], lines[0]["session_id"]);
        assert_eq!(lines[1]["end_reason"], "left");
        assert_eq!(lines[1]["peers_max"], 4);
        assert_eq!(lines[1]["xrun_count"], 0);
    }

    /// The kind of route and the times the link facts hold reach the line
    /// that "what is sent" shows, through the same reading the sampler does.
    #[tokio::test]
    async fn when_a_link_came_up_the_session_end_in_the_preview_carries_its_route_and_times() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            Arc::new(NoTransport),
            true,
        );
        let app = tauri::test::mock_app();
        app.manage(UsageState::with_reporter(reporter.clone()));
        app.manage(StreamingState::new());
        let usage = app.state::<UsageState>();
        let streaming = app.state::<StreamingState>();
        let mut ours = jamjam::network::Connection::new("127.0.0.1:0")
            .await
            .unwrap();
        let mut theirs = jamjam::network::Connection::new("127.0.0.1:0")
            .await
            .unwrap();
        let (ours_key, theirs_key) = (
            jamjam::network::LinkIdentity::generate(),
            jamjam::network::LinkIdentity::generate(),
        );
        ours.verify_peer(&ours_key, &theirs_key.public_key())
            .unwrap();
        theirs
            .verify_peer(&theirs_key, &ours_key.public_key())
            .unwrap();
        ours.connect(theirs.local_addr()).await.unwrap();
        theirs.connect(ours.local_addr()).await.unwrap();
        // Audio goes once the two have agreed keys, so keep sending until one arrives.
        for _ in 0..1000 {
            theirs.send_audio(&[0.0f32; 64], 0).await.unwrap();
            if ours.link_facts().snapshot().first_audio_ms.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        streaming.set_link_facts_for_test(ours.link_facts());

        usage.session_started(app.handle(), SessionMode::Join, 2);
        usage.session_ended(&streaming, EndReason::Left);

        let lines = reported_lines(&reporter);
        let end = &lines[1];
        assert_eq!(end["event"], "session_end");
        assert_eq!(end["route"], "loopback");
        assert_eq!(end["route_confirmed"], false);
        assert!(end["connect_ms"].is_u64(), "{end}");
        assert!(end["first_audio_ms"].is_u64(), "{end}");
    }

    /// A link whose check ended in an error is a failure the session end counts, once however
    /// often the sampler reads the total, even though no link ever came up to describe.
    #[tokio::test]
    async fn when_a_link_could_not_be_set_up_the_session_end_counts_one_failure_and_no_route() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            Arc::new(NoTransport),
            true,
        );
        let app = tauri::test::mock_app();
        app.manage(UsageState::with_reporter(reporter.clone()));
        app.manage(StreamingState::new());
        let usage = app.state::<UsageState>();
        let streaming = app.state::<StreamingState>();

        usage.session_started(app.handle(), SessionMode::Join, 2);
        streaming.add_link_failure_for_test();
        tokio::time::sleep(Duration::from_millis(150)).await;
        usage.session_ended(&streaming, EndReason::Disconnected);

        let lines = reported_lines(&reporter);
        let end = lines.iter().find(|l| l["event"] == "session_end").unwrap();
        assert_eq!(end["link_failures"], 1, "{end}");
        assert_eq!(end["peers_max"], 2);
        assert!(end.get("route").is_none(), "{end}");
    }

    /// What asking the router came to is what the session end says, for each way it can go.
    #[tokio::test]
    async fn when_the_room_was_told_its_addresses_the_session_end_says_how_the_router_answered() {
        use jamjam::network::UpnpResult;
        let cases = [
            (UpnpResult::Opened, "opened"),
            (UpnpResult::Off, "off"),
            (UpnpResult::NoRouter, "no_router"),
            (UpnpResult::NotPublic, "not_public"),
            (UpnpResult::Refused, "refused"),
            (UpnpResult::TimedOut, "timed_out"),
        ];
        for (result, word) in cases {
            let dir = tempfile::tempdir().unwrap();
            let reporter = UsageReporter::new(
                Some(dir.path().to_path_buf()),
                "test",
                Arc::new(NoTransport),
                true,
            );
            let app = tauri::test::mock_app();
            app.manage(UsageState::with_reporter(reporter.clone()));
            app.manage(StreamingState::new());
            let usage = app.state::<UsageState>();
            let streaming = app.state::<StreamingState>();
            streaming.set_router_result_for_test(Some(result));

            usage.session_started(app.handle(), SessionMode::Join, 2);
            usage.addresses_told(&streaming, &[]);
            usage.session_ended(&streaming, EndReason::Left);

            let lines = reported_lines(&reporter);
            let end = lines.iter().find(|l| l["event"] == "session_end").unwrap();
            assert_eq!(end["upnp"], word, "{end}");
        }
    }

    #[tokio::test]
    async fn when_an_established_link_was_given_up_for_silence_one_no_packets_error_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            Arc::new(NoTransport),
            true,
        );
        let app = tauri::test::mock_app();
        app.manage(UsageState::with_reporter(reporter.clone()));
        app.manage(StreamingState::new());
        let usage = app.state::<UsageState>();
        let streaming = app.state::<StreamingState>();

        usage.session_started(app.handle(), SessionMode::Join, 2);
        streaming.add_silence_giveup_for_test();
        // Long enough for the sampler to read the total several times: the
        // one give-up must still be counted once.
        tokio::time::sleep(Duration::from_millis(150)).await;
        usage.session_ended(&streaming, EndReason::Disconnected);

        let errors: Vec<serde_json::Value> = reported_lines(&reporter)
            .into_iter()
            .filter(|line| line["event"] == "error")
            .collect();
        assert_eq!(errors.len(), 1, "{errors:?}");
        assert_eq!(errors[0]["component"], "ice");
        assert_eq!(errors[0]["code"], "no_packets");
        assert_eq!(errors[0]["count"], 1);
    }

    #[tokio::test]
    async fn when_reporting_is_off_a_room_records_nothing_and_starts_no_sampler() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            Arc::new(NoTransport),
            false,
        );
        let app = tauri::test::mock_app();
        app.manage(UsageState::with_reporter(reporter.clone()));
        app.manage(StreamingState::new());
        let usage = app.state::<UsageState>();

        usage.session_started(app.handle(), SessionMode::Create, 1);
        usage.session_ended(&app.state::<StreamingState>(), EndReason::Left);

        assert_eq!(reporter.session_id(), None);
        assert_eq!(reporter.pending_count(), 0);
        assert_eq!(reporter.preview_ndjson(), "");
    }

    /// A transport whose `send` blocks the thread polling it directly,
    /// without ever reaching an `.await` point - the way a synchronous
    /// system call inside a real HTTP client's setup can (seen hanging in
    /// network setup on macOS, never on Windows). A `tokio::time::timeout`
    /// placed around a future built this way cannot interrupt it, since the
    /// timeout and the send are driven by the same `poll` call.
    struct HangingTransport;

    impl Transport for HangingTransport {
        fn send(&self, _body: Vec<u8>) -> jamjam::telemetry::Delivery<'_> {
            Box::pin(async {
                std::thread::sleep(Duration::from_secs(3600));
                true
            })
        }
    }

    #[derive(Default)]
    struct HeldTransport {
        started: tokio::sync::Notify,
        release: tokio::sync::Notify,
    }

    impl Transport for HeldTransport {
        fn send(&self, _body: Vec<u8>) -> jamjam::telemetry::Delivery<'_> {
            Box::pin(async {
                self.started.notify_one();
                self.release.notified().await;
                true
            })
        }
    }

    #[test]
    fn when_the_flush_never_yields_app_exiting_still_returns_within_the_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            Arc::new(HangingTransport),
            true,
        );
        reporter.begin_session(SessionMode::Join);
        let usage = UsageState::with_reporter(reporter);
        let streaming = StreamingState::new();

        let started = std::time::Instant::now();
        usage.app_exiting(&streaming);
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(2),
            "app_exiting took {elapsed:?} instead of returning within the timeout"
        );
    }

    /// A mock app with usage reporting `enabled`, and the launch's settings
    /// and devices already reported, as they are once the app has started.
    fn launched(enabled: bool) -> (tauri::App<tauri::test::MockRuntime>, UsageReporter) {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(Some(dir.keep()), "test", Arc::new(NoTransport), enabled);
        let app = tauri::test::mock_app();
        let usage = UsageState::with_reporter(reporter.clone());
        *usage.changes.reported_app_start.lock().unwrap() = Some(app_start_of(&reporting_config()));
        *usage.changes.reported_audio_env.lock().unwrap() = Some(AudioEnv {
            input: Some(jamjam::telemetry::Device {
                name: "Launch microphone".to_string(),
                kind: jamjam::telemetry::DeviceKind::Usb,
                channels: 2,
                sample_rates: vec![48000],
                min_buffer_frames: None,
                is_default: true,
            }),
            output: None,
            input_id: None,
            output_id: None,
        });
        app.manage(usage);
        (app, reporter)
    }

    /// Waits until every change reported so far has been dealt with: settled,
    /// its devices read (or given up on) and recorded. The reads run on
    /// threads of their own, in real time, which a paused clock does not
    /// wait for; waiting for the tasks that started them does not depend on
    /// how long the machine takes.
    async fn let_the_changes_settle() {
        let tasks = SETTLING.with(|tasks| std::mem::take(&mut *tasks.borrow_mut()));
        for task in tasks {
            task.await.unwrap();
        }
    }

    /// A reader of the devices that never comes back until the returned
    /// sender is dropped, as a hung driver does not.
    fn hung_reader() -> (ReadAudioEnv, std::sync::mpsc::Sender<()>) {
        let (release, released) = std::sync::mpsc::channel::<()>();
        let released = Mutex::new(released);
        let read: ReadAudioEnv = Arc::new(move |_, _| {
            let _ = released.lock().unwrap().recv();
            unnamed_devices(None)
        });
        (read, release)
    }

    fn unnamed_devices(input_id: Option<&str>) -> AudioEnv {
        AudioEnv {
            input: None,
            output: None,
            input_id: input_id.map(str::to_string),
            output_id: None,
        }
    }

    /// The state of `app`, reading the devices with `read` instead of from the
    /// machine's drivers: how long a real listing takes is not what these
    /// tests are about.
    fn reading_devices_with(
        app: &tauri::App<tauri::test::MockRuntime>,
        read: ReadAudioEnv,
    ) -> UsageState {
        let mut usage = app.state::<UsageState>().inner().clone();
        usage.read_audio_env = read;
        usage
    }

    /// A reader of the devices that finds none, whatever is chosen.
    fn devices_answering_at_once() -> ReadAudioEnv {
        Arc::new(|input_id, _| unnamed_devices(input_id))
    }

    fn reported_lines(reporter: &UsageReporter) -> Vec<serde_json::Value> {
        reporter
            .preview_ndjson()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    /// The settings of a user who has reporting on.
    fn reporting_config() -> AppConfig {
        AppConfig {
            usage_reporting: Some(true),
            ..AppConfig::default()
        }
    }

    fn config_with_buffer_size(buffer_size: u32) -> AppConfig {
        AppConfig {
            buffer_size,
            ..reporting_config()
        }
    }

    fn named_microphone_reader() -> ReadAudioEnv {
        Arc::new(|input_id, _| AudioEnv {
            input: Some(jamjam::telemetry::Device {
                name: "Taro's AirPods".to_string(),
                kind: jamjam::telemetry::DeviceKind::Bluetooth,
                channels: 1,
                sample_rates: vec![48000],
                min_buffer_frames: None,
                is_default: false,
            }),
            output: None,
            input_id: input_id.map(str::to_string),
            output_id: None,
        })
    }

    #[tokio::test]
    async fn when_reporting_is_off_the_room_entry_info_carries_no_device_name_or_id() {
        let (app, _) = launched(false);
        let usage = reading_devices_with(&app, named_microphone_reader());
        let config = AppConfig {
            input_device_id: Some("coreaudio:Taro's AirPods".to_string()),
            usage_reporting: Some(false),
            ..AppConfig::default()
        };

        let info = usage.client_info(&config).await;

        let text = serde_json::to_string(&info).unwrap();
        assert!(!text.contains("AirPods"), "{text}");
        assert!(info.audio.input.is_none() && info.audio.input_id.is_none());
        assert_eq!(info.app_version, "test");
    }

    #[tokio::test]
    async fn when_a_one_off_report_is_being_sent_the_room_entry_info_carries_no_device_name_or_id()
    {
        let dir = tempfile::tempdir().unwrap();
        let transport = Arc::new(HeldTransport::default());
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "test",
            transport.clone(),
            false,
        );
        let mut usage = UsageState::with_reporter(reporter.clone());
        usage.read_audio_env = named_microphone_reader();
        let sending = tokio::spawn(async move {
            let hang = Hang {
                stage: HangStage::AppExit,
                stalled_ms: Some(6000),
            };
            reporter.send_one_off_hang(hang, "launch", "test").await;
        });
        transport.started.notified().await;
        let config = AppConfig {
            input_device_id: Some("coreaudio:Taro's AirPods".to_string()),
            usage_reporting: Some(false),
            ..AppConfig::default()
        };

        let info = usage.client_info(&config).await;

        let text = serde_json::to_string(&info).unwrap();
        assert!(!text.contains("AirPods"), "{text}");
        transport.release.notify_one();
        sending.await.unwrap();
    }

    #[tokio::test]
    async fn when_reporting_is_on_the_room_entry_info_carries_the_device_name_and_id() {
        let (app, _) = launched(true);
        let usage = reading_devices_with(&app, named_microphone_reader());
        let config = AppConfig {
            input_device_id: Some("coreaudio:Taro's AirPods".to_string()),
            usage_reporting: Some(true),
            ..AppConfig::default()
        };

        let info = usage.client_info(&config).await;

        assert_eq!(info.audio.input.unwrap().name, "Taro's AirPods");
        assert_eq!(
            info.audio.input_id.as_deref(),
            Some("coreaudio:Taro's AirPods")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_settings_change_after_launch_the_new_settings_are_reported() {
        let (app, reporter) = launched(true);
        let usage = app.state::<UsageState>();

        usage.settings_saved(&config_with_buffer_size(128));
        tokio::time::sleep(CHANGE_SETTLE * 4).await;

        let lines = reported_lines(&reporter);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["event"], "app_start");
        assert_eq!(lines[0]["settings"]["buffer_size"], 128);
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_settings_change_several_times_in_a_row_only_the_last_state_is_reported() {
        let (app, reporter) = launched(true);
        let usage = app.state::<UsageState>();

        for buffer_size in [32, 64, 128] {
            usage.settings_saved(&config_with_buffer_size(buffer_size));
        }
        tokio::time::sleep(CHANGE_SETTLE * 4).await;

        let lines = reported_lines(&reporter);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["settings"]["buffer_size"], 128);
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_settings_are_saved_unchanged_nothing_is_reported() {
        let (app, reporter) = launched(true);
        let usage = app.state::<UsageState>();

        usage.settings_saved(&reporting_config());
        tokio::time::sleep(CHANGE_SETTLE * 4).await;

        assert_eq!(reporter.preview_ndjson(), "");
    }

    /// The device IDs travel in `audio_env`, so choosing a device is one line:
    /// saving the settings for it must not send `app_start` as well.
    #[tokio::test(start_paused = true)]
    async fn when_only_the_chosen_device_ids_change_in_the_settings_no_app_start_is_reported() {
        let (app, reporter) = launched(true);
        let usage = app.state::<UsageState>();

        usage.settings_saved(&AppConfig {
            input_device_id: Some("alsa:hw:CARD=Alice,DEV=0".to_string()),
            output_device_id: Some("alsa:hw:CARD=Bob,DEV=1".to_string()),
            ..reporting_config()
        });
        tokio::time::sleep(CHANGE_SETTLE * 4).await;

        assert_eq!(reporter.preview_ndjson(), "");
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_settings_change_and_change_back_within_the_wait_nothing_is_reported() {
        let (app, reporter) = launched(true);
        let usage = app.state::<UsageState>();

        usage.settings_saved(&config_with_buffer_size(128));
        usage.settings_saved(&reporting_config());
        tokio::time::sleep(CHANGE_SETTLE * 4).await;

        assert_eq!(reporter.preview_ndjson(), "");
    }

    #[tokio::test(start_paused = true)]
    async fn when_reporting_is_off_a_change_of_settings_or_devices_reports_nothing() {
        let (app, reporter) = launched(false);
        let usage = app.state::<UsageState>();

        usage.settings_saved(&AppConfig {
            buffer_size: 128,
            usage_reporting: Some(false),
            ..AppConfig::default()
        });
        usage.devices_selected(Some("no-such-device".to_string()), None);
        tokio::time::sleep(CHANGE_SETTLE * 4).await;

        assert_eq!(reporter.pending_count(), 0);
        assert_eq!(reporter.preview_ndjson(), "");
    }

    #[tokio::test(start_paused = true)]
    async fn when_another_device_is_chosen_the_devices_in_use_are_reported() {
        let (app, reporter) = launched(true);
        let usage = reading_devices_with(&app, devices_answering_at_once());

        // A device that reads as none differs from the microphone reported at
        // launch.
        usage.devices_selected(Some("no-such-device".to_string()), None);
        let_the_changes_settle().await;

        let lines = reported_lines(&reporter);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["event"], "audio_env");
        assert_eq!(lines[0]["input"], serde_json::Value::Null);
    }

    #[tokio::test(start_paused = true)]
    async fn when_devices_are_chosen_several_times_in_a_row_they_are_reported_once() {
        let (app, reporter) = launched(true);
        let usage = reading_devices_with(&app, devices_answering_at_once());

        for id in ["no-such-device", "another-missing-device", "a-third-one"] {
            usage.devices_selected(Some(id.to_string()), None);
        }
        let_the_changes_settle().await;

        assert_eq!(reported_lines(&reporter).len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_devices_in_use_are_the_ones_already_reported_nothing_is_reported() {
        let (app, reporter) = launched(true);
        let usage = reading_devices_with(&app, devices_answering_at_once());
        *usage.changes.reported_audio_env.lock().unwrap() =
            Some(unnamed_devices(Some("no-such-device")));

        usage.devices_selected(Some("no-such-device".to_string()), None);
        let_the_changes_settle().await;

        assert_eq!(reporter.preview_ndjson(), "");
    }

    #[tokio::test(start_paused = true)]
    async fn when_the_driver_hangs_while_the_devices_are_read_nothing_is_reported() {
        let (app, reporter) = launched(true);
        let (read, release) = hung_reader();
        let usage = reading_devices_with(&app, read);

        usage.devices_selected(Some("no-such-device".to_string()), None);
        let_the_changes_settle().await;

        assert_eq!(reporter.preview_ndjson(), "");
        drop(release);
    }

    /// The point of the limit: a task of the runtime that asks a hung driver
    /// must not be the one that waits, or the runtime stops with it. With a
    /// single worker, a ticker that keeps ticking shows nothing was blocked.
    #[tokio::test(flavor = "current_thread")]
    async fn when_the_driver_hangs_while_the_devices_are_read_the_runtime_keeps_running() {
        let (read, release) = hung_reader();
        let ticks = Arc::new(AtomicU64::new(0));
        let ticker = {
            let ticks = ticks.clone();
            tokio::spawn(async move {
                loop {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                    ticks.fetch_add(1, Ordering::SeqCst);
                }
            })
        };

        let audio_env = audio_env_within(read, None, None).await;

        ticker.abort();
        drop(release);
        assert!(audio_env.is_none());
        assert!(
            ticks.load(Ordering::SeqCst) >= 10,
            "the runtime was blocked while the driver hung: {} ticks in {:?}",
            ticks.load(Ordering::SeqCst),
            AUDIO_ENV_TIMEOUT
        );
    }

    #[tokio::test]
    async fn when_the_driver_answers_the_devices_are_read() {
        let read: ReadAudioEnv = Arc::new(|input_id, _| unnamed_devices(input_id));

        let audio_env = audio_env_within(read, Some("mic".to_string()), None).await;

        assert_eq!(audio_env.unwrap().input_id.as_deref(), Some("mic"));
    }

    #[test]
    fn when_the_webview_version_has_a_major_number_only_the_major_is_kept() {
        assert_eq!(major_of("128.0.6613.84").as_deref(), Some("128"));
        assert_eq!(major_of("2.44.0").as_deref(), Some("2"));
        assert_eq!(major_of("17").as_deref(), Some("17"));
    }

    #[test]
    fn a_pre_1_0_0_app_version_attaches_the_log_and_a_1_0_0_or_later_one_does_not() {
        assert!(major_attaches_log(0));
        assert!(!major_attaches_log(1));
        assert!(!major_attaches_log(2));
    }

    #[test]
    fn the_confirmed_hang_reports_comment_names_the_stage_and_launch() {
        let comment = hang_report_comment(
            &Hang {
                stage: HangStage::Restart,
                stalled_ms: Some(9000),
            },
            "launch-42",
        );

        assert!(comment.contains("Restart"));
        assert!(comment.contains("launch-42"));
    }

    #[test]
    fn when_the_webview_version_is_not_a_number_nothing_is_kept() {
        assert_eq!(major_of("Edge/128"), None);
        assert_eq!(major_of(""), None);
        assert_eq!(major_of("123456.1"), None);
    }

    /// Every way a session can end in failure is told apart here, with the
    /// words the session itself gives (`SessionError`'s messages): a new
    /// kind of failure has to be placed, or the match stops compiling.
    #[test]
    fn when_a_session_ends_in_a_failure_the_error_is_placed_by_where_it_failed() {
        let cases = [
            (
                SessionError::Socket("x".into()),
                Some((Component::Ice, ErrorCode::StreamFailed)),
            ),
            (
                SessionError::Asio("x".into()),
                Some((Component::AudioOutput, ErrorCode::DeviceOpenFailed)),
            ),
            (
                SessionError::Playback("x".into()),
                Some((Component::AudioOutput, ErrorCode::DeviceOpenFailed)),
            ),
            (SessionError::OutputFile("x".into()), None),
        ];
        for (error, placed) in cases {
            assert_eq!(classify_streaming_error(&error), placed, "{error}");
        }
    }

    #[test]
    fn when_a_session_fails_the_message_is_not_what_decides_the_error() {
        let with_an_address = SessionError::Playback("no device at 10.0.0.5".into());
        let with_nothing = SessionError::Playback(String::new());
        assert_eq!(
            classify_streaming_error(&with_an_address),
            classify_streaming_error(&with_nothing)
        );
    }

    #[test]
    fn when_the_signaling_server_could_not_be_reached_the_error_names_how() {
        let unreachable = |failure| NetworkError::SignalingUnreachable {
            failure,
            message: "reaching 10.0.0.5 failed".to_string(),
        };
        for (failure, code) in [
            (SignalingFailure::Http4xx, ErrorCode::Http4xx),
            (SignalingFailure::Http5xx, ErrorCode::Http5xx),
            (SignalingFailure::Timeout, ErrorCode::Timeout),
            (SignalingFailure::Tls, ErrorCode::Tls),
            (SignalingFailure::Dns, ErrorCode::Dns),
            (SignalingFailure::Other, ErrorCode::ConnectFailed),
        ] {
            assert_eq!(
                signaling_connect_failure_code(&unreachable(failure)),
                code,
                "{failure:?}"
            );
        }
        assert_eq!(
            signaling_connect_failure_code(&NetworkError::SignalingError("x".into())),
            ErrorCode::ConnectFailed
        );
        assert_eq!(
            signaling_connect_failure_code(&NetworkError::ClockSkew { offset_secs: 375 }),
            ErrorCode::Http4xx
        );
    }

    #[test]
    fn when_the_server_closed_the_signaling_connection_the_error_is_ws_closed() {
        assert_eq!(
            signaling_loss_code(&NetworkError::ConnectionClosed),
            ErrorCode::WsClosed
        );
        assert_eq!(
            signaling_loss_code(&NetworkError::SignalingError("Receive failed".into())),
            ErrorCode::Disconnected
        );
    }

    /// A launch killed with no stage active is found by the very next one,
    /// but while reporting is off that only lives in `pending_hang` until
    /// the confirmation screen asks - and an update restarting the app is a
    /// plain `RunEvent::Exit`, exactly like the clean exit
    /// `mark_clean_exit` expects, so it must not erase what is still
    /// waiting to be shown.
    #[test]
    fn a_pending_hang_survives_a_clean_restart_before_the_screen_has_asked() {
        let dir = tempfile::tempdir().unwrap();
        let reporter_for = |app_version: &str| {
            UsageReporter::new(
                Some(dir.path().to_path_buf()),
                app_version,
                Arc::new(NoTransport) as Arc<dyn Transport>,
                false,
            )
        };
        // Reporting stays off throughout, so `apply_previous_incident` never
        // takes the branch that needs a real send; the handle only has to
        // exist.
        let app = tauri::test::mock_app();

        // Launch 1 is force-killed with no stage active: `running.json` is
        // left behind instead of being cleared by `mark_clean_exit`.
        let killed = reporter_for("0.1.0-36");
        drop(crate::watchdog::Watchdog::install(killed.clone()));

        // Launch 2 (the relaunch) finds it, and - reporting being off -
        // only keeps it in memory and on disk, waiting for the screen.
        let relaunch = reporter_for("0.1.0-36");
        let found = crate::watchdog::previous_incident(&relaunch);
        assert!(found.is_some(), "the killed launch's marker was found");
        let usage2 = UsageState::with_reporter(relaunch.clone());
        usage2.apply_previous_incident(found);
        let watchdog2 = crate::watchdog::Watchdog::install(relaunch.clone());

        // The auto-updater restarts launch 2 before its own screen ever
        // asked about the still-pending incident: an ordinary clean exit.
        watchdog2.mark_clean_exit();
        assert!(
            crate::watchdog::previous_incident(&reporter_for("0.1.0-36")).is_none(),
            "launch 2 exited cleanly, so it left nothing new of its own"
        );

        // Launch 3 (the new version the update installed) finds nothing
        // new either, but must still surface the original incident.
        let next = reporter_for("0.1.0-37");
        let found_next = crate::watchdog::previous_incident(&next);
        assert!(found_next.is_none(), "nothing new happened in launch 2");
        let usage3 = UsageState::with_reporter(next.clone());
        usage3.apply_previous_incident(found_next);

        app.manage(usage3);
        let hang = usage_previous_hang(app.state::<UsageState>())
            .expect("the incident from launch 1 survived the clean restart");
        assert_eq!(hang.stage, HangStage::Unknown);
        assert_eq!(hang.stalled_ms, None);

        // Once the screen finally asks and the user answers - declining
        // here, `usage_send_previous_hang`'s other branch - it is gone for
        // good - not found again by a further launch. Taken through the
        // same `take_pending_hang` the command itself calls; only the
        // concrete `AppHandle` the command also needs is out of reach of a
        // mock app, and it is not part of what this regression is about.
        assert!(app.state::<UsageState>().take_pending_hang().is_some());
        assert!(usage_previous_hang(app.state::<UsageState>()).is_none());
        assert!(crate::watchdog::read_pending_hang(dir.path()).is_none());
    }

    /// A device with usage reporting already on never shows the
    /// confirmation screen: the incident is queued into the structured
    /// report at once, like a crash, and nothing is left pending for a
    /// screen to ask about. `jamuru.log` is not attached on this path.
    #[tokio::test]
    async fn when_reporting_is_already_on_a_previous_incident_is_recorded_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "0.1.0-36",
            Arc::new(NoTransport),
            true,
        );
        let usage = UsageState::with_reporter(reporter.clone());

        usage.apply_previous_incident(Some((
            Hang {
                stage: HangStage::AppExit,
                stalled_ms: Some(6000),
            },
            "launch-killed-1".to_string(),
            "0.1.0-36".to_string(),
        )));

        let lines = reported_lines(&reporter);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["event"], "hang");
        assert_eq!(lines[0]["launch_id"], "launch-killed-1");
        assert!(
            usage.pending_hang.lock().unwrap().is_none(),
            "an already-on device has nothing left for a confirmation screen to ask about"
        );
    }

    #[tokio::test]
    async fn the_terms_are_not_agreed_to_and_the_previous_hang_is_sent_refuses_and_keeps_it_pending(
    ) {
        let reporter = UsageReporter::new(None, "test", Arc::new(NoTransport), false);
        let usage = UsageState::with_reporter(reporter);
        usage.apply_previous_incident(Some((
            Hang {
                stage: HangStage::AppExit,
                stalled_ms: Some(6000),
            },
            "launch-killed-1".to_string(),
            "0.1.0-36".to_string(),
        )));
        let app = tauri::test::mock_app();
        app.manage(usage);
        app.manage(crate::terms::TermsState::new(false));

        let sent = send_previous_hang(app.handle(), true).await;

        assert!(sent.is_err());
        assert!(app
            .state::<UsageState>()
            .pending_hang
            .lock()
            .unwrap()
            .is_some());
    }

    #[test]
    fn a_hang_kept_for_the_screen_is_sent_alone_once_reporting_is_on_and_no_longer_waits_to_be_asked_about(
    ) {
        let dir = tempfile::tempdir().unwrap();
        crate::watchdog::save_pending_hang(
            dir.path(),
            Hang {
                stage: HangStage::AppExit,
                stalled_ms: Some(6000),
            },
            "launch-killed-1",
            "0.1.0-36",
        );
        let reporter = UsageReporter::new(
            Some(dir.path().to_path_buf()),
            "0.1.0-37",
            Arc::new(NoTransport),
            true,
        );
        let usage = UsageState::with_reporter(reporter.clone());

        usage.apply_previous_incident(None);

        let lines = reported_lines(&reporter);
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0]["event"], "hang");
        assert!(usage.take_pending_hang().is_none());
        assert!(crate::watchdog::read_pending_hang(dir.path()).is_none());
    }
}
