use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri_plugin_log::log;

use super::WEBVIEW_TARGET;

/// One call site (a `tracing` macro in the source) writes at most this many
/// records per window; the rest are counted. A stream that fails on every
/// packet would otherwise write hundreds of lines a second and rotate the
/// useful history out of the file within a minute.
const SITE_WINDOW: Duration = Duration::from_secs(10);
const RECORDS_PER_SITE_WINDOW: u32 = 5;

struct Site {
    window_started: Duration,
    written: u32,
    held_back: u32,
}

/// Limits how often one call site can write (see [`SITE_WINDOW`]).
///
/// The webview's lines are not limited here: the webview has its own limiter
/// (`ui/src/lib/logging.ts`) that also saves the IPC call.
pub(super) struct SiteLimiter {
    inner: Box<dyn log::Log>,
    now: Box<dyn Fn() -> Duration + Send + Sync>,
    sites: Mutex<HashMap<(String, u32, log::Level), Site>>,
}

impl SiteLimiter {
    pub(super) fn new(inner: Box<dyn log::Log>) -> Self {
        let started = Instant::now();
        Self::with_clock(inner, Box::new(move || started.elapsed()))
    }

    fn with_clock(inner: Box<dyn log::Log>, now: Box<dyn Fn() -> Duration + Send + Sync>) -> Self {
        Self {
            inner,
            now,
            sites: Mutex::new(HashMap::new()),
        }
    }

    /// Whether this record may be written, and how many records from the same
    /// site were held back before it.
    fn admit(&self, record: &log::Record) -> Option<u32> {
        let key = (
            record.file().unwrap_or_default().to_string(),
            record.line().unwrap_or_default(),
            record.level(),
        );
        let now = (self.now)();
        let mut sites = self.sites.lock().unwrap_or_else(|e| e.into_inner());
        let site = sites.entry(key).or_insert(Site {
            window_started: now,
            written: 0,
            held_back: 0,
        });

        if now.saturating_sub(site.window_started) >= SITE_WINDOW {
            let held = std::mem::take(&mut site.held_back);
            site.window_started = now;
            site.written = 1;
            return Some(held);
        }
        if site.written < RECORDS_PER_SITE_WINDOW {
            site.written += 1;
            return Some(0);
        }
        site.held_back += 1;
        None
    }
}

impl log::Log for SiteLimiter {
    fn enabled(&self, metadata: &log::Metadata) -> bool {
        self.inner.enabled(metadata)
    }

    fn log(&self, record: &log::Record) {
        if record.target() == WEBVIEW_TARGET {
            return self.inner.log(record);
        }
        let Some(held_back) = self.admit(record) else {
            return;
        };
        if held_back > 0 {
            // `record.file()` is the compiler's `file!()`, which on a CI
            // build is the absolute path of the build machine's checkout
            // (e.g. `/Users/runner/work/.../connection.rs`). That path means
            // nothing to whoever reads a pasted log, so only the file name
            // is kept.
            let file_name = record
                .file()
                .and_then(|f| f.rsplit(['/', '\\']).next())
                .unwrap_or("?");
            self.inner.log(
                &log::Record::builder()
                    .args(format_args!(
                        "{} similar record(s) from {}:{} were held back",
                        held_back,
                        file_name,
                        record.line().unwrap_or(0)
                    ))
                    .level(record.level())
                    .target(record.target())
                    .build(),
            );
        }
        self.inner.log(record);
    }

    fn flush(&self) {
        self.inner.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records the lines that reached the file.
    struct Collect(std::sync::Arc<Mutex<Vec<String>>>);

    impl log::Log for Collect {
        fn enabled(&self, _: &log::Metadata) -> bool {
            true
        }
        fn log(&self, record: &log::Record) {
            self.0.lock().unwrap().push(record.args().to_string());
        }
        fn flush(&self) {}
    }

    /// Logs a warning as if it came from `connection.rs` at `line`.
    fn warn_from(limiter: &SiteLimiter, line: u32, message: &str) {
        log::Log::log(
            limiter,
            &log::Record::builder()
                .args(format_args!("{}", message))
                .level(log::Level::Warn)
                .target("jamuru")
                .file(Some("connection.rs"))
                .line(Some(line))
                .build(),
        );
    }

    #[test]
    fn a_call_site_repeats_within_the_window_the_excess_is_held_back_and_counted_after_it() {
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock_reader = clock.clone();
        let limiter = SiteLimiter::with_clock(
            Box::new(Collect(written.clone())),
            Box::new(move || {
                Duration::from_secs(clock_reader.load(std::sync::atomic::Ordering::SeqCst))
            }),
        );

        for i in 0..20 {
            warn_from(&limiter, 10, &format!("bad frame {}", i));
        }
        warn_from(&limiter, 99, "another site is not limited");
        assert_eq!(
            written.lock().unwrap().len(),
            RECORDS_PER_SITE_WINDOW as usize + 1
        );

        clock.store(SITE_WINDOW.as_secs(), std::sync::atomic::Ordering::SeqCst);
        warn_from(&limiter, 10, "bad frame 20");

        let written = written.lock().unwrap();
        assert!(
            written
                .iter()
                .any(|line| line.contains("15 similar record(s) from connection.rs:10")),
            "{:?}",
            written
        );
        assert_eq!(written.last().unwrap(), "bad frame 20");
    }

    #[test]
    fn a_line_comes_from_the_webview_the_site_limiter_does_not_touch_it() {
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let limiter = SiteLimiter::new(Box::new(Collect(written.clone())));
        let from_webview = log::Record::builder()
            .args(format_args!("same"))
            .level(log::Level::Info)
            .target(WEBVIEW_TARGET)
            .build();

        for _ in 0..20 {
            log::Log::log(&limiter, &from_webview);
        }

        assert_eq!(written.lock().unwrap().len(), 20);
    }

    #[test]
    fn a_held_back_notice_names_a_ci_build_path_only_the_file_name_survives() {
        let written = std::sync::Arc::new(Mutex::new(Vec::new()));
        let clock = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let clock_reader = clock.clone();
        let limiter = SiteLimiter::with_clock(
            Box::new(Collect(written.clone())),
            Box::new(move || {
                Duration::from_secs(clock_reader.load(std::sync::atomic::Ordering::SeqCst))
            }),
        );
        let ci_path = "/Users/runner/work/jamuru-client/jamuru-client/src/network/connection.rs";

        for i in 0..20 {
            let message = format!("bad frame {}", i);
            log::Log::log(
                &limiter,
                &log::Record::builder()
                    .args(format_args!("{}", message))
                    .level(log::Level::Warn)
                    .target("jamuru")
                    .file(Some(ci_path))
                    .line(Some(1057))
                    .build(),
            );
        }
        clock.store(SITE_WINDOW.as_secs(), std::sync::atomic::Ordering::SeqCst);
        log::Log::log(
            &limiter,
            &log::Record::builder()
                .args(format_args!("bad frame 20"))
                .level(log::Level::Warn)
                .target("jamuru")
                .file(Some(ci_path))
                .line(Some(1057))
                .build(),
        );

        let written = written.lock().unwrap();
        assert!(
            written
                .iter()
                .any(|line| line.contains("from connection.rs:1057")),
            "{:?}",
            written
        );
        assert!(
            !written.iter().any(|line| line.contains("/Users/runner")),
            "{:?}",
            written
        );
    }
}
