//! Diagnostic log file.
//!
//! Every build, including the one users install, writes `jamuru.log` to the
//! OS log directory. A release app has no console and no developer tools, so
//! this file is the only way to see what the app did when something does not
//! work. Rust `tracing` events, the core library's events and the webview's
//! `console` output all end up in it.
//!
//! The webview reaches the file through [`log_frontend`], an app command, and
//! not through tauri-plugin-log's own JavaScript command: plugin commands need
//! a capability, and the log has to keep working when the capabilities are
//! exactly what is broken.

use std::path::Path;

use tauri::{plugin::TauriPlugin, AppHandle, Manager, Runtime};
use tauri_plugin_log::{log, RotationStrategy, Target, TargetKind};

use crate::config::{AppConfig, ConfigState};
use crate::desktop;

mod redact;
mod site_limit;

pub(crate) use redact::{redact_device_id, redaction_enabled};
use redact::{redact_network_identifiers, redact_personal_identifiers};
pub use redact::{
    redact_secrets, register_device, register_participant_name, register_room, strip_userinfo,
};
use site_limit::SiteLimiter;

/// `jamuru.log` in the OS log directory.
const LOG_FILE_STEM: &str = "jamuru";

/// A file is rotated once a write would push it past this size.
const MAX_FILE_BYTES: u128 = 5 * 1024 * 1024;

/// The active file plus two older generations.
const KEPT_FILES: usize = 3;

/// Overrides the levels, e.g. `JAMURU_LOG=trace` or `JAMURU_LOG=info,jamuru=trace`.
pub const ENV_VAR: &str = "JAMURU_LOG";

/// Target of the lines that come from the webview.
const WEBVIEW_TARGET: &str = "webview";

/// Targets that are this project's own code (the core library, this crate and
/// the webview). They log at debug by default, dependencies at info.
const OWN_TARGETS: [&str; 3] = ["jamuru", "jamjam_app_lib", WEBVIEW_TARGET];

/// One console call can carry a whole array or DOM dump. Without a cap a single
/// line could rotate the useful history out of the file.
const MAX_WEBVIEW_MESSAGE_BYTES: usize = 8 * 1024;

/// Which targets log at which level.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogSpec {
    default: log::LevelFilter,
    targets: Vec<(String, log::LevelFilter)>,
    /// Parts of `JAMURU_LOG` that are not a level or `target=level`.
    ignored: Vec<String>,
}

impl LogSpec {
    /// Own code at debug, everything else at info.
    pub fn defaults() -> Self {
        Self {
            default: log::LevelFilter::Info,
            targets: OWN_TARGETS
                .iter()
                .map(|t| (t.to_string(), log::LevelFilter::Debug))
                .collect(),
            ignored: Vec::new(),
        }
    }

    pub fn from_env() -> Self {
        Self::parse(std::env::var(ENV_VAR).ok().as_deref())
    }

    /// Comma-separated parts. A bare level sets every target, this project's own
    /// included; `target=level` sets one target and wins over the bare level
    /// wherever the two are written (`jamuru=trace,info` and `info,jamuru=trace`
    /// mean the same).
    pub fn parse(spec: Option<&str>) -> Self {
        let mut parsed = Self::defaults();
        let mut bare = None;
        let mut named = Vec::new();
        for part in spec.unwrap_or("").split(',').map(str::trim) {
            if part.is_empty() {
                continue;
            }
            match part.split_once('=') {
                None => match part.parse::<log::LevelFilter>() {
                    Ok(level) => bare = Some(level),
                    Err(_) => parsed.ignored.push(part.to_string()),
                },
                Some((target, level)) => match level.trim().parse::<log::LevelFilter>() {
                    Ok(level) if !target.trim().is_empty() => {
                        named.push((target.trim().to_string(), level))
                    }
                    _ => parsed.ignored.push(part.to_string()),
                },
            }
        }
        if let Some(level) = bare {
            parsed.default = level;
            for (_, own) in parsed.targets.iter_mut() {
                *own = level;
            }
        }
        for (target, level) in named {
            parsed.set_target(&target, level);
        }
        parsed
    }

    fn set_target(&mut self, target: &str, level: log::LevelFilter) {
        match self.targets.iter_mut().find(|(t, _)| t == target) {
            Some((_, existing)) => *existing = level,
            None => self.targets.push((target.to_string(), level)),
        }
    }

    fn describe(&self) -> String {
        let targets: Vec<String> = self
            .targets
            .iter()
            .map(|(target, level)| format!("{}={}", target, level))
            .collect();
        format!("default={} {}", self.default, targets.join(" "))
    }
}

fn builder(spec: &LogSpec) -> tauri_plugin_log::Builder {
    let file = Target::new(TargetKind::LogDir {
        file_name: Some(LOG_FILE_STEM.to_string()),
    });
    // A console exists for `cargo tauri dev` and for the GUI E2E harness, which
    // reads the app's stderr when a scenario fails.
    #[cfg(any(debug_assertions, feature = "e2e-control"))]
    let targets = vec![file, Target::new(TargetKind::Stderr)];
    #[cfg(not(any(debug_assertions, feature = "e2e-control")))]
    let targets = vec![file];

    let redact = redaction_enabled();
    let mut builder = tauri_plugin_log::Builder::new()
        .targets(targets)
        .rotation_strategy(RotationStrategy::KeepSome(KEPT_FILES))
        .max_file_size(MAX_FILE_BYTES)
        .level(spec.default)
        // UTC with a `Z` and milliseconds: unambiguous when a user pastes the
        // file, and precise enough to read connect timings from it.
        .format(move |out, message, record| {
            let message = redact_network_identifiers(&message.to_string(), redact);
            let message = redact_personal_identifiers(&message, redact);
            out.finish(format_args!(
                "{} {:<5} [{}] {}",
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
                record.level(),
                record.target(),
                message
            ))
        });
    for (target, level) in &spec.targets {
        builder = builder.level_for(target.clone(), *level);
    }
    builder
}

/// Installs the logger while the app is being built.
///
/// Not tauri-plugin-log's own plugin: that one aborts the app when the log
/// directory cannot be created, and a diagnostic feature must not be able to
/// keep the app from starting. Without a log file the app runs as before.
pub fn init<R: Runtime>(spec: LogSpec) -> TauriPlugin<R> {
    tauri::plugin::Builder::new("jamuru-log")
        .setup(move |app, _api| {
            match builder(&spec).split(app) {
                Ok((_, max_level, logger)) => {
                    let logger = Box::new(SiteLimiter::new(logger));
                    if let Err(e) = tauri_plugin_log::attach_logger(max_level, logger) {
                        eprintln!("jamuru: another logger is already installed: {}", e);
                    } else {
                        install_panic_hook();
                    }
                }
                Err(e) => eprintln!("jamuru: could not open the log file: {}", e),
            }
            Ok(())
        })
        .build()
}

/// A panic in a command or a task otherwise only prints to a stderr nobody
/// sees in an installed app.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        tracing::error!(
            "panic in thread '{}': {}",
            thread.name().unwrap_or("<unnamed>"),
            info
        );
        previous(info);
    }));
}

/// The first lines of a session: what build this is, where it runs, where the
/// log is and which settings were in effect.
pub fn log_startup<R: Runtime>(app: &AppHandle<R>, spec: &LogSpec) {
    tracing::info!(
        "jamuru {} starting (os={} arch={})",
        app.package_info().version,
        std::env::consts::OS,
        std::env::consts::ARCH
    );
    match app.path().app_log_dir() {
        Ok(dir) => tracing::info!(
            "log file: {} (levels: {})",
            dir.join(format!("{}.log", LOG_FILE_STEM)).display(),
            spec.describe()
        ),
        Err(e) => tracing::warn!("log directory is unknown: {}", e),
    }
    for part in &spec.ignored {
        tracing::warn!("Ignoring '{}' in {}", part, ENV_VAR);
    }
    match app.state::<ConfigState>().get() {
        Ok(config) => tracing::info!("config: {}", summarize_config(&config)),
        Err(e) => tracing::error!("config could not be read: {}", e),
    }
}

/// Lists the settings worth reading in a bug report. Named fields rather than
/// the config's `Debug` output: a field added to the config later must not
/// reach the file until someone decides it belongs there.
fn summarize_config(config: &AppConfig) -> String {
    let redact = redaction_enabled();
    let device = |id: &Option<String>| {
        let name = id.clone().unwrap_or_else(|| "system default".to_string());
        redact_device_id(&name, redact)
    };
    let channel = |l: u32, r: Option<u32>| match r {
        Some(r) => format!("{}/{}", l, r),
        None => format!("{}", l),
    };
    redact_secrets(&format!(
        "server={} input={:?} output={:?} buffer={} sample_rate={} preset={:?} \
         input_channels={} output_channels={} transmit_channels={} \
         input_limiter={} output_limiter={} voice_priority={} open_router_port={}",
        strip_userinfo(config.effective_server_url()),
        device(&config.input_device_id),
        device(&config.output_device_id),
        config.buffer_size,
        config.sample_rate,
        config.preset,
        channel(config.input_channel_l, config.input_channel_r),
        channel(config.output_channel_l, config.output_channel_r),
        config.transmit_channels,
        config.input_limiter,
        config.output_limiter,
        config.voice_priority,
        config.open_router_port,
    ))
}

/// The text one webview message becomes in the file.
fn webview_line(label: &str, message: &str) -> String {
    let mut message = redact_secrets(message);
    if message.len() > MAX_WEBVIEW_MESSAGE_BYTES {
        let mut cut = MAX_WEBVIEW_MESSAGE_BYTES;
        while !message.is_char_boundary(cut) {
            cut -= 1;
        }
        let dropped = message.len() - cut;
        message.truncate(cut);
        message.push_str(&format!("... [{} more bytes dropped]", dropped));
    }
    format!("[{}] {}", label, message)
}

/// Writes a line from the webview into the log file.
///
/// `level` is the `console` method's name (`error`, `warn`, `info`, `debug`).
///
/// `async` so it runs on the async runtime: a synchronous command runs on the
/// main thread, where every line the webview logs would queue behind the
/// commands it is describing (device enumeration takes tens of milliseconds).
#[tauri::command]
pub async fn log_frontend(level: String, message: String, webview: tauri::Webview) {
    let level = match level.as_str() {
        "error" => log::Level::Error,
        "warn" => log::Level::Warn,
        "debug" => log::Level::Debug,
        _ => log::Level::Info,
    };
    log::log!(target: WEBVIEW_TARGET, level, "{}", webview_line(webview.label(), &message));
}

/// Opens the folder that holds `jamuru.log` in the OS file manager and returns
/// its path, so the settings screen can also show where it is.
#[tauri::command]
pub fn log_open_dir(app: AppHandle) -> Result<String, String> {
    let dir = app
        .path()
        .app_log_dir()
        .map_err(|e| format!("The log folder is unknown: {}", e))?;
    open_dir_with(desktop::opener(), &dir)
}

/// Every error names the folder, so a user whose desktop has no file manager
/// can still open it by hand.
fn open_dir_with(opener: &str, dir: &Path) -> Result<String, String> {
    desktop::open_with(opener, dir)
        .map_err(|e| format!("Could not open the log folder {}: {}", dir.display(), e))?;
    Ok(dir.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use log::LevelFilter;

    fn level_of(spec: &LogSpec, target: &str) -> LevelFilter {
        spec.targets
            .iter()
            .find(|(t, _)| t == target)
            .map(|(_, l)| *l)
            .unwrap_or(spec.default)
    }

    #[test]
    fn env_var_unset_logs_own_code_at_debug_and_dependencies_at_info() {
        let spec = LogSpec::parse(None);

        assert_eq!(level_of(&spec, "jamuru"), LevelFilter::Debug);
        assert_eq!(level_of(&spec, "jamjam_app_lib"), LevelFilter::Debug);
        assert_eq!(level_of(&spec, "webview"), LevelFilter::Debug);
        assert_eq!(level_of(&spec, "tao"), LevelFilter::Info);
    }

    #[test]
    fn env_var_is_a_bare_level_applies_to_own_code_and_dependencies() {
        let spec = LogSpec::parse(Some("trace"));

        assert_eq!(level_of(&spec, "jamuru"), LevelFilter::Trace);
        assert_eq!(level_of(&spec, "tao"), LevelFilter::Trace);
    }

    #[test]
    fn env_var_names_a_target_only_that_target_changes() {
        let spec = LogSpec::parse(Some("info, tao=debug"));

        assert_eq!(level_of(&spec, "tao"), LevelFilter::Debug);
        assert_eq!(level_of(&spec, "wry"), LevelFilter::Info);
        assert_eq!(level_of(&spec, "jamuru"), LevelFilter::Info);
    }

    #[test]
    fn env_var_names_a_target_and_a_bare_level_the_target_wins_in_either_order() {
        for spec in ["jamuru=trace,info", "info,jamuru=trace"] {
            let spec = LogSpec::parse(Some(spec));

            assert_eq!(level_of(&spec, "jamuru"), LevelFilter::Trace);
            assert_eq!(level_of(&spec, "jamjam_app_lib"), LevelFilter::Info);
            assert_eq!(level_of(&spec, "tao"), LevelFilter::Info);
        }
    }

    #[test]
    fn env_var_has_an_invalid_part_the_rest_still_applies_and_the_part_is_reported() {
        let spec = LogSpec::parse(Some("loud,jamuru=trace,tao=,=debug"));

        assert_eq!(level_of(&spec, "jamuru"), LevelFilter::Trace);
        assert_eq!(spec.ignored, vec!["loud", "tao=", "=debug"]);
    }

    #[test]
    fn webview_message_holds_a_room_password_the_file_line_does_not() {
        let line = webview_line(
            "main",
            r#"join failed {"roomCode":"ABC-123","password":"hunter2 with spaces","peer":"x"} retry password=hunter3&x=1"#,
        );

        assert!(!line.contains("hunter2"), "{}", line);
        assert!(!line.contains("hunter3"), "{}", line);
        assert!(line.contains("ABC-123"), "{}", line);
        assert!(line.contains(r#""password":"***""#), "{}", line);
        assert!(line.starts_with("[main] "), "{}", line);
    }

    #[test]
    fn webview_message_exceeds_the_cap_it_is_cut_on_a_char_boundary() {
        let line = webview_line("main", &"あ".repeat(MAX_WEBVIEW_MESSAGE_BYTES));

        assert!(line.contains("more bytes dropped"), "{}", line.len());
        assert!(line.len() < MAX_WEBVIEW_MESSAGE_BYTES + 64);
    }

    #[test]
    fn opener_is_missing_the_error_names_the_log_folder() {
        let err =
            open_dir_with("jamuru-no-such-opener", Path::new("/logs/me.koeda.jamuru")).unwrap_err();

        assert!(err.contains("/logs/me.koeda.jamuru"), "{}", err);
    }

    #[cfg(unix)]
    #[test]
    fn opener_starts_the_result_is_the_log_folder_path() {
        let opened = open_dir_with("true", Path::new("/logs/me.koeda.jamuru"));

        assert_eq!(opened, Ok("/logs/me.koeda.jamuru".to_string()));
    }

    #[test]
    fn config_summary_lists_the_settings_and_omits_the_credentials_in_the_server_url() {
        let config = AppConfig {
            server_url: Some("https://user:hunter2@signal.example.com/ws".to_string()),
            input_device_id: Some("USB Interface".to_string()),
            buffer_size: 128,
            ..AppConfig::default()
        };

        let summary = summarize_config(&config);

        assert!(
            summary.contains("server=https://signal.example.com/ws"),
            "{}",
            summary
        );
        assert!(summary.contains(r#"input="USB Interface""#), "{}", summary);
        assert!(summary.contains("buffer=128"), "{}", summary);
        assert!(!summary.contains("hunter2"), "{}", summary);
    }

    #[test]
    fn config_summary_has_a_device_serial_number_only_the_product_name_survives() {
        let config = AppConfig {
            input_device_id: Some(
                "coreaudio:AppleUSBAudioEngine:Yamaha Corporation:AG06/AG03:20221310:1,2"
                    .to_string(),
            ),
            ..AppConfig::default()
        };

        let summary = summarize_config(&config);

        assert!(summary.contains(r#"input="AG06/AG03""#), "{}", summary);
        assert!(!summary.contains("20221310"), "{}", summary);
    }

    fn rust_files_under(dir: &Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).expect("source directory") {
            let path = entry.expect("directory entry").path();
            if path.is_dir() {
                rust_files_under(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "rs") {
                found.push(path);
            }
        }
    }

    /// What reaches the console of an installed app ends up in the system
    /// journal on Linux, and nothing masks it on the way. Everything the app
    /// has to say goes through `tracing`, whose lines pass the redaction above.
    /// This file is the exception: it reports that the logger itself could not
    /// start, before there is one, and says nothing about a peer.
    #[test]
    fn the_app_writes_to_the_console_only_from_the_logger_that_cannot_start() {
        const CONSOLE_MACROS: [&str; 5] = ["println!", "eprintln!", "print!", "eprint!", "dbg!"];
        let mut files = Vec::new();
        rust_files_under(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("src"),
            &mut files,
        );
        assert!(files.len() > 10, "found only {:?}", files);

        let mut offenders = Vec::new();
        for file in files {
            if file.file_name().is_some_and(|name| name == "logging.rs") {
                continue;
            }
            let text = std::fs::read_to_string(&file).expect("source file");
            for (number, line) in text.lines().enumerate() {
                if line.trim_start().starts_with("//") {
                    continue;
                }
                for name in CONSOLE_MACROS {
                    let mut from = 0;
                    while let Some(at) = line[from..].find(name) {
                        let start = from + at;
                        let part_of_longer_name = line[..start]
                            .chars()
                            .next_back()
                            .is_some_and(|c| c.is_alphanumeric() || c == '_');
                        if !part_of_longer_name {
                            offenders.push(format!(
                                "{}:{}: {}",
                                file.display(),
                                number + 1,
                                line.trim()
                            ));
                        }
                        from = start + name.len();
                    }
                }
            }
        }

        assert!(
            offenders.is_empty(),
            "these write to the console, unmasked; use tracing instead:\n{}",
            offenders.join("\n")
        );
    }
}
