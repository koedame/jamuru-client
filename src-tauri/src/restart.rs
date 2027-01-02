//! Restarting the app.
//!
//! Tauri restarts from a worker thread by asking the main thread's event loop
//! to exit and restarting when it has. A main thread that is stuck (a call into
//! a hung audio driver) never gets there: nothing restarts, the old
//! process stays and no new one starts. So the restart is given a time, and
//! when it has not happened by then the new instance is started from here and
//! the old process is ended without waiting for the main thread.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jamjam::telemetry::{HangStage, UsageReporter};
use tauri::{AppHandle, Manager, Runtime};

use crate::streaming::{streaming_stop, StreamingState};
use crate::usage::UsageState;

/// Audio that is still running is stopped before the restart, so that the
/// exit does not wait for a driver under a live stream. It is not waited for
/// longer than this.
const STOP_AUDIO_LIMIT: Duration = Duration::from_secs(3);

/// How long the exit through the main thread has to restart the app.
const GRACE: Duration = Duration::from_secs(10);

/// How long the old process has to end after the new instance is started.
#[cfg(unix)]
const EXIT_LIMIT: Duration = Duration::from_secs(3);

static RESTARTING: AtomicBool = AtomicBool::new(false);

/// Whether the app is ending to start again rather than being quit.
pub(crate) fn is_restarting() -> bool {
    RESTARTING.load(Ordering::SeqCst)
}

/// Restarts the app; does not return.
pub(crate) async fn restart<R: Runtime>(app: &AppHandle<R>) {
    RESTARTING.store(true, Ordering::SeqCst);
    stop_audio(app).await;
    // An update installed for this restart is what starts.
    crate::updater::handing_over();
    let handle = app.clone();
    let reporter = app
        .try_state::<UsageState>()
        .map(|usage| usage.reporter().clone());
    after(GRACE, move || start_new_instance(&handle, reporter));
    crate::links::restarting();
    tracing::info!("Restarting");
    app.restart()
}

async fn stop_audio<R: Runtime>(app: &AppHandle<R>) {
    let Some(streaming) = app.try_state::<StreamingState>() else {
        return;
    };
    match tokio::time::timeout(STOP_AUDIO_LIMIT, streaming_stop(streaming)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("Stopping the audio before the restart failed: {}", e),
        Err(_) => tracing::warn!(
            "Stopping the audio before the restart did not finish in {:?}",
            STOP_AUDIO_LIMIT
        ),
    }
}

/// Runs `action` on a thread of its own once `delay` has passed. A thread and
/// not a task: the runtime's workers may be the ones that are stuck.
fn after(delay: Duration, action: impl FnOnce() + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(delay);
        action();
    });
}

fn start_new_instance<R: Runtime>(app: &AppHandle<R>, reporter: Option<UsageReporter>) -> ! {
    tracing::error!(
        "The restart did not happen within {:?}; starting the new instance and ending this one",
        GRACE
    );
    // Local and unconditional (`write_hang`): otherwise this is only ever
    // the line above, in a log nobody but the user could see.
    if let Some(reporter) = reporter {
        let stalled_ms = u32::try_from(GRACE.as_millis()).unwrap_or(u32::MAX);
        reporter.write_hang(HangStage::Restart, Some(stalled_ms));
    }
    // The exit that would let go of the one-copy lock is the one
    // that is stuck: without this the new instance finds the old one still
    // holding it, hands over to it and ends, and nothing runs.
    tauri_plugin_single_instance::destroy(app);
    // Ending the process runs exit handlers, which can wait on the same thing
    // the main thread does.
    #[cfg(unix)]
    after(EXIT_LIMIT, || unsafe { libc::_exit(0) });
    tauri::process::restart(&app.env())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::streaming::StreamingCommand;
    use std::path::{Path, PathBuf};
    use std::sync::mpsc;
    use std::time::{SystemTime, UNIX_EPOCH};
    use tauri::test::MockRuntime;

    const RESTART_DIR_ENV: &str = "JAMURU_TEST_RESTART_DIR";

    fn now_ms() -> u128 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis()
    }

    fn noted_at(dir: &Path, what: &str) -> u128 {
        std::fs::read_to_string(dir.join(what))
            .unwrap_or_else(|_| panic!("the app never {what}"))
            .parse()
            .unwrap()
    }

    fn act_as_the_app(dir: PathBuf, begin: impl FnOnce(AppHandle<MockRuntime>) + Send + 'static) {
        if dir.join("launched").exists() {
            std::fs::write(dir.join("started_again"), now_ms().to_string()).unwrap();
            return;
        }
        std::fs::write(dir.join("launched"), "").unwrap();
        let app = tauri::test::mock_app();
        app.manage(StreamingState::new());
        let commands =
            tauri::async_runtime::block_on(app.state::<StreamingState>().attach_session_for_test());
        let handle = app.handle().clone();
        std::thread::spawn(move || begin(handle));
        if let Ok(StreamingCommand::Stop) = commands.recv_timeout(Duration::from_secs(10)) {
            std::fs::write(dir.join("stopped_the_audio"), now_ms().to_string()).unwrap();
            app.state::<StreamingState>().end_session_for_test();
        }
        std::thread::park_timeout(Duration::from_secs(40));
        std::process::exit(3);
    }

    fn restarted_with_a_stuck_main_thread(
        test: &str,
        begin: impl FnOnce(AppHandle<MockRuntime>) + Send + 'static,
    ) {
        if let Some(dir) = std::env::var_os(RESTART_DIR_ENV) {
            return act_as_the_app(PathBuf::from(dir), begin);
        }
        let dir = tempfile::tempdir().unwrap();

        let old = std::process::Command::new(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture"])
            .env(RESTART_DIR_ENV, dir.path())
            .output()
            .unwrap();

        assert!(old.status.success(), "the old process: {old:?}");
        let stopped = noted_at(dir.path(), "stopped_the_audio");
        let started_again = noted_at(dir.path(), "started_again");
        let waited = started_again.saturating_sub(stopped);
        assert!(
            (10_000..20_000).contains(&waited),
            "the new instance started {waited} ms after the audio stopped"
        );
    }

    #[test]
    fn the_main_thread_does_not_restart_the_app_so_after_ten_seconds_a_new_one_starts_and_the_old_one_ends(
    ) {
        restarted_with_a_stuck_main_thread(
            "restart::tests::the_main_thread_does_not_restart_the_app_so_after_ten_seconds_a_new_one_starts_and_the_old_one_ends",
            |app| tauri::async_runtime::block_on(restart(&app)),
        );
    }

    #[cfg(feature = "debug-tools")]
    #[test]
    fn the_debug_portal_restarts_the_app_stopping_the_audio_first() {
        restarted_with_a_stuck_main_thread(
            "restart::tests::the_debug_portal_restarts_the_app_stopping_the_audio_first",
            |app| {
                let answer = tauri::async_runtime::block_on(crate::rpc::dispatch(
                    &app,
                    crate::rpc::Portal::Debug,
                    crate::rpc::Call {
                        method: "debug.restart".to_string(),
                        params: serde_json::Value::Null,
                        window: None,
                        timeout: Duration::from_secs(5),
                    },
                ));
                assert_eq!(answer.unwrap(), serde_json::json!({ "restarting": true }));
            },
        );
    }

    #[test]
    fn when_the_time_has_passed_the_action_runs() {
        let (ran, waiting) = mpsc::channel();

        after(Duration::from_millis(20), move || ran.send(()).unwrap());

        assert!(waiting.recv_timeout(Duration::from_secs(5)).is_ok());
    }
}
