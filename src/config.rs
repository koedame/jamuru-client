//! Configuration persistence
//!
//! Provides TOML-based configuration file management for the jamuru application.
//! Lives in the core library because the CLI and the GUI share one config file:
//! a device or preset chosen from either is what the other starts with.
//! The Tauri command wrappers stay in `src-tauri/src/config.rs`.
//! Configuration is stored in platform-specific directories:
//! - Linux: ~/.config/jamuru/config.toml
//! - Windows: %APPDATA%\jamuru\config.toml
//! - macOS: ~/Library/Application Support/jamuru/config.toml
//!
//! `JAMJAM_CONFIG_DIR` names the directory instead, for instances on one machine that
//! must not share a device identity.

use std::fs;
use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::audio::{WasapiMode, LINUX_MIN_OUTPUT_PERIOD};

/// Application name used for configuration directory
const APP_NAME: &str = "jamuru";

/// Default buffer size in samples (64 samples @ 48kHz = 1.33ms)
pub const DEFAULT_BUFFER_SIZE: u32 = 64;

/// The version of the terms of use bundled with this build (`docs/terms.md`
/// ends with `版 N`; the app's tests check the two agree). Raise it when the
/// terms change in a way users must agree to again.
pub const TERMS_VERSION: u32 = 1;

/// Default sample rate in Hz (48kHz is the recommended value)
pub const DEFAULT_SAMPLE_RATE: u32 = 48000;

/// Valid sample rates
pub const VALID_SAMPLE_RATES: [u32; 3] = [44100, 48000, 96000];

/// The most channels a device is taken to have, and so the highest channel
/// number the settings accept. A device can offer many channels, but beyond
/// this a number is a mistake (the audio backends report at most this many).
pub const MAX_DEVICE_CHANNELS: u32 = 64;

/// Audio buffer sizes (frame sizes, in samples) the app offers and accepts.
/// The same set as the presets' frame sizes (`AudioPreset::frame_size`).
pub const VALID_BUFFER_SIZES: [u32; 4] = [32, 64, 128, 256];

/// The buffer sizes the settings offer on this platform: [`VALID_BUFFER_SIZES`]
/// without the ones the device cannot run at. On Linux PipeWire's period is at
/// least [`LINUX_MIN_OUTPUT_PERIOD`] frames, so a smaller buffer size only
/// arrives in lumps of that many frames. The config file and the
/// CLI still take any of [`VALID_BUFFER_SIZES`].
pub fn offered_buffer_sizes() -> Vec<u32> {
    let floor = if cfg!(target_os = "linux") {
        LINUX_MIN_OUTPUT_PERIOD
    } else {
        0
    };
    VALID_BUFFER_SIZES
        .into_iter()
        .filter(|&samples| samples >= floor)
        .collect()
}

/// jamuru server a development build uses: one running on this machine on the
/// development port 17890.
///
/// The app asks the server where its signaling server is each time it
/// connects (`jamjam::network::discover_signaling_url`), so this is the only
/// address the app holds.
pub const DEV_SERVER_URL: &str = "http://localhost:17890";

/// jamuru server a release build uses.
///
/// The source does not name it: whoever builds the release passes it in
/// `JAMJAM_SERVER_URL` at compile time. The app's build script refuses to
/// make a release without it, so `None` only reaches release builds of the
/// CLI and the library, which do not use a default server.
pub const RELEASE_SERVER_URL: Option<&str> = option_env!("JAMJAM_SERVER_URL");

/// jamuru server used when `server_url` is not set.
///
/// Chosen by the build profile at compile time, so a release build carries
/// only the production URL and `cargo tauri dev` keeps using the local
/// server.
pub const DEFAULT_SERVER_URL: &str = if cfg!(debug_assertions) {
    DEV_SERVER_URL
} else {
    match RELEASE_SERVER_URL {
        Some(url) => url,
        None => "",
    }
};

/// Whether `url` names an HTTP(S) server this app could send requests to.
/// [`DEFAULT_SERVER_URL`] can be empty (a from-source build with no release
/// server configured); transports built on it (usage reporting,
/// problem reports) check this before trying to send. Kept here, rather
/// than duplicated where it is used, because `tests/distribution_config_test.rs`
/// forbids `http://`/`https://` literals outside the core library (no other
/// source may name a server).
pub fn is_http_url(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// UI languages the app ships translations for.
pub const VALID_LANGUAGES: [&str; 2] = ["en", "ja"];

/// Available audio presets
///
/// Re-exported so that preset parameters and their latency budgets have
/// exactly one definition (see `audio::preset`). Defining them here as well
/// is what let the GUI, the zero-latency mode's table and the E2E thresholds drift
/// apart previously.
pub use crate::audio::AudioPreset;

/// Default peer name
const DEFAULT_PEER_NAME: &str = "User";

/// The longest peer name, in characters (not bytes: a Japanese name must get
/// as many characters as an English one). The signaling server accepts up to
/// 64, so this is the app's own limit; the settings and entry-name inputs use
/// the same number.
pub const MAX_PEER_NAME_CHARS: usize = 32;

/// Check a peer name and return it without the spaces around it
///
/// The one place that decides what a peer name may be: the settings command
/// and [`AppConfig::validate`] both go through it.
pub fn validate_peer_name(name: &str) -> Result<&str, String> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err("Peer name cannot be empty".to_string());
    }
    if trimmed.chars().count() > MAX_PEER_NAME_CHARS {
        return Err(format!(
            "Peer name cannot exceed {MAX_PEER_NAME_CHARS} characters"
        ));
    }
    Ok(trimmed)
}

/// What [`AppConfig::usage_reporting_on`] answers until the user chooses: on
/// only in a beta build. Reporting still waits for the terms of use.
pub const fn default_usage_reporting() -> bool {
    cfg!(feature = "usage-reporting-default-on")
}

fn default_sample_rate() -> u32 {
    DEFAULT_SAMPLE_RATE
}

fn default_channel_l() -> u32 {
    1
}

fn default_channel_r() -> Option<u32> {
    Some(2)
}

fn default_transmit_channels() -> u32 {
    2
}

fn default_limiter() -> bool {
    true
}

/// The delay of the audio device pair, as last measured in the settings,
/// with what it was measured on: the figure holds only for
/// those devices, that buffer size and that sample rate.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeviceDelay {
    /// From the output being handed a sound to the input taking it in, in ms.
    pub delay_ms: f64,
    /// How far the results it comes from were apart, in ms.
    pub spread_ms: f64,
    pub input_device_id: Option<String>,
    pub output_device_id: Option<String>,
    pub buffer_size: u32,
    pub sample_rate: u32,
    /// When it was measured, in seconds since the Unix epoch.
    pub measured_at: u64,
}

impl DeviceDelay {
    /// Whether the figure was measured on what `config` selects now.
    pub fn applies_to(&self, config: &AppConfig) -> bool {
        self.input_device_id == config.input_device_id
            && self.output_device_id == config.output_device_id
            && self.buffer_size == config.buffer_size
            && self.sample_rate == config.sample_rate
    }
}

/// Application configuration
///
/// Contains all persistent settings for the jamuru application.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppConfig {
    /// Selected input device ID (None = system default)
    #[serde(default)]
    pub input_device_id: Option<String>,

    /// Selected output device ID (None = system default)
    #[serde(default)]
    pub output_device_id: Option<String>,

    /// Audio buffer size in samples. Valid values: 32, 64, 128, 256
    #[serde(default = "default_buffer_size")]
    pub buffer_size: u32,

    /// Custom jamuru server URL (None = use the build's default server)
    #[serde(default)]
    pub server_url: Option<String>,

    /// Selected audio preset
    #[serde(default)]
    pub preset: AudioPreset,

    /// User's display name for sessions
    #[serde(default = "default_peer_name")]
    pub peer_name: String,

    /// Whether the app asks for the name before the person creates or enters
    /// a room. On until they tick "use this name from now on" there, or turn
    /// it off in Settings.
    #[serde(default = "default_ask_name_on_entry")]
    pub ask_name_on_entry: bool,
    /// Whether the audio packets are marked as voice, so that a Wi-Fi sends them ahead of other
    /// traffic. On unless turned off: on a busy Wi-Fi it cut the receive stalls and the
    /// round trip, and on a quiet line it changed nothing. Takes effect when the next session starts.
    #[serde(default = "default_voice_priority")]
    pub voice_priority: bool,
    /// Whether the app asks the router to forward the audio port to it, so that a peer behind
    /// a NAT that STUN cannot see through can still reach it (UPnP). On unless turned
    /// off. Takes effect when the room is next entered.
    #[serde(default = "default_open_router_port")]
    pub open_router_port: bool,

    /// Audio sample rate in Hz (44100, 48000, or 96000)
    /// Default: 48000 (recommended)
    #[serde(default = "default_sample_rate")]
    pub sample_rate: u32,

    /// Input channel L (1-based index, default: 1)
    #[serde(default = "default_channel_l")]
    pub input_channel_l: u32,

    /// Input channel R (1-based index, default: 2, None for mono)
    #[serde(default = "default_channel_r")]
    pub input_channel_r: Option<u32>,

    /// Output channel L (1-based index, default: 1)
    #[serde(default = "default_channel_l")]
    pub output_channel_l: u32,

    /// Output channel R (1-based index, default: 2, None for mono)
    #[serde(default = "default_channel_r")]
    pub output_channel_r: Option<u32>,

    /// Transmit channel count (1 for mono, 2 for stereo)
    #[serde(default = "default_transmit_channels")]
    pub transmit_channels: u32,

    /// Whether what is sent is held at 0 dBFS. On unless the user
    /// turns it off in Settings.
    #[serde(default = "default_limiter")]
    pub input_limiter: bool,

    /// Whether what is played is held at 0 dBFS. On unless the
    /// user turns it off in Settings.
    #[serde(default = "default_limiter")]
    pub output_limiter: bool,

    /// How a WASAPI device is opened on Windows. The standard
    /// shared way unless the user picks another in Settings.
    #[serde(default)]
    pub wasapi_mode: WasapiMode,

    /// UI language (None = not chosen yet; the GUI falls back to browser/OS
    /// detection). Set once the user picks one in Settings, so every window,
    /// not just the one that changed it, shows the same language.
    #[serde(default)]
    pub language: Option<String>,

    /// The user's choice on telling the jamuru server how the app runs
    /// (`telemetry`). `None` until they choose, and then not written to the
    /// file, so a beta build's starting value never carries into a release
    /// build. Read it through [`AppConfig::usage_reporting_on`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_reporting: Option<bool>,

    /// Whether the app installs a new release by itself. On unless
    /// the user turns it off in `config.toml`.
    #[serde(default = "default_auto_update")]
    pub auto_update: bool,

    /// Whether another participant's ask to buffer their audio for longer is taken, and
    /// whether the user is asked about each.
    #[serde(default)]
    pub buffer_asks: crate::network::buffer_request::Policy,

    /// The version of the terms of use the user agreed to on this device
    /// (`None` = not yet). Kept only here, never sent to the server. The app
    /// asks again when [`TERMS_VERSION`] is newer than this.
    #[serde(default)]
    pub terms_version: Option<u32>,

    /// When the user agreed to those terms, in seconds since the Unix epoch.
    #[serde(default)]
    pub terms_accepted_at: Option<u64>,

    /// The last measured delay of the device pair. Only the number is ever
    /// told to the others in a room.
    #[serde(default)]
    pub device_delay: Option<DeviceDelay>,
}

fn default_peer_name() -> String {
    DEFAULT_PEER_NAME.to_string()
}

fn default_auto_update() -> bool {
    true
}

fn default_ask_name_on_entry() -> bool {
    true
}

fn default_open_router_port() -> bool {
    true
}

fn default_voice_priority() -> bool {
    true
}

fn default_buffer_size() -> u32 {
    DEFAULT_BUFFER_SIZE
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            input_device_id: None,
            output_device_id: None,
            buffer_size: DEFAULT_BUFFER_SIZE,
            server_url: None,
            preset: AudioPreset::default(),
            peer_name: DEFAULT_PEER_NAME.to_string(),
            ask_name_on_entry: true,
            voice_priority: true,
            open_router_port: true,
            sample_rate: DEFAULT_SAMPLE_RATE,
            input_channel_l: 1,
            input_channel_r: Some(2),
            output_channel_l: 1,
            output_channel_r: Some(2),
            transmit_channels: 2,
            input_limiter: true,
            output_limiter: true,
            wasapi_mode: WasapiMode::default(),
            language: None,
            usage_reporting: None,
            auto_update: true,
            buffer_asks: crate::network::buffer_request::Policy::default(),
            terms_version: None,
            terms_accepted_at: None,
            device_delay: None,
        }
    }
}

impl AppConfig {
    pub fn usage_reporting_on(&self) -> bool {
        self.usage_reporting.unwrap_or_else(default_usage_reporting)
    }

    pub fn with_usage_reporting_resolved(mut self) -> Self {
        self.usage_reporting = Some(self.usage_reporting_on());
        self
    }

    pub fn after_damaged_file() -> Self {
        Self {
            usage_reporting: Some(false),
            ..Self::default()
        }
    }

    /// Whether the user has agreed to the terms of use in force
    /// ([`TERMS_VERSION`]).
    pub fn terms_accepted(&self) -> bool {
        self.terms_version == Some(TERMS_VERSION)
    }

    /// The measured delay, when it was measured on what is selected now.
    pub fn current_device_delay(&self) -> Option<&DeviceDelay> {
        self.device_delay
            .as_ref()
            .filter(|measured| measured.applies_to(self))
    }

    /// The jamuru server to use: the configured one, or
    /// [`DEFAULT_SERVER_URL`]
    pub fn effective_server_url(&self) -> &str {
        self.server_url.as_deref().unwrap_or(DEFAULT_SERVER_URL)
    }

    /// Validate the configuration values
    ///
    /// Returns an error message if any value is invalid.
    pub fn validate(&self) -> Result<(), String> {
        validate_peer_name(&self.peer_name)?;

        // Validate buffer size
        if !VALID_BUFFER_SIZES.contains(&self.buffer_size) {
            return Err(format!(
                "Invalid buffer size: {}. Valid values are {:?}",
                self.buffer_size, VALID_BUFFER_SIZES
            ));
        }

        // Validate sample rate
        if !VALID_SAMPLE_RATES.contains(&self.sample_rate) {
            return Err(format!(
                "Invalid sample rate: {}. Valid values are {:?}",
                self.sample_rate, VALID_SAMPLE_RATES
            ));
        }

        // Validate server URL if provided
        if let Some(ref url) = self.server_url {
            if !url.starts_with("http://") && !url.starts_with("https://") {
                return Err(format!(
                    "Invalid server URL: {}. Must start with http:// or https://",
                    url
                ));
            }
        }

        // Validate language if provided
        if let Some(ref language) = self.language {
            if !VALID_LANGUAGES.contains(&language.as_str()) {
                return Err(format!(
                    "Invalid language: {}. Valid values are {:?}",
                    language, VALID_LANGUAGES
                ));
            }
        }

        Ok(())
    }
}

/// Get the configuration directory path
///
/// Returns None if the configuration directory cannot be determined.
/// Shared with `identity_store`, which stores `device_identity.json`
/// alongside `config.toml`.
pub fn config_dir() -> Option<PathBuf> {
    config_dir_in(std::env::var_os(CONFIG_DIR_VARIABLE))
}

/// The environment variable that names the configuration directory, for several instances on
/// one machine that must not share a device identity. On Windows the directory is the system's
/// own (`%APPDATA%`), which `HOME` does not move.
const CONFIG_DIR_VARIABLE: &str = "JAMJAM_CONFIG_DIR";

fn config_dir_in(chosen: Option<std::ffi::OsString>) -> Option<PathBuf> {
    match chosen.filter(|dir| !dir.is_empty()) {
        Some(dir) => Some(PathBuf::from(dir)),
        None => ProjectDirs::from("", "", APP_NAME).map(|dirs| dirs.config_dir().to_path_buf()),
    }
}

/// Get the configuration file path
///
/// Returns None if the configuration directory cannot be determined.
pub fn config_path() -> Option<PathBuf> {
    config_dir().map(|dir| dir.join("config.toml"))
}

/// Why the configuration could not be loaded.
///
/// The two causes need different answers: a file that is not there is the
/// normal first run (use the defaults); a file that is there but cannot be
/// used in full holds the user's settings, and must not be written over
/// without a copy being kept.
#[derive(Debug, Clone, PartialEq)]
pub enum ConfigError {
    /// There is no config file (yet).
    Missing,
    /// The platform has no config directory to look in.
    NoDirectory,
    /// The file exists but cannot be read, parsed or validated.
    Broken(String),
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing => write!(f, "Config file does not exist"),
            Self::NoDirectory => write!(f, "Could not determine config path"),
            Self::Broken(reason) => write!(f, "{reason}"),
        }
    }
}

impl std::error::Error for ConfigError {}

impl From<ConfigError> for String {
    fn from(error: ConfigError) -> Self {
        error.to_string()
    }
}

/// Load configuration from the config file
///
/// Returns the loaded configuration, or why it could not be loaded. A missing
/// file is [`ConfigError::Missing`]; to carry on with defaults without
/// writing over a damaged file, use [`load_config_or_set_aside`].
pub fn load_config() -> Result<AppConfig, ConfigError> {
    load_config_from(&config_path().ok_or(ConfigError::NoDirectory)?)
}

/// [`load_config`] from the file at `path`.
pub fn load_config_from(path: &Path) -> Result<AppConfig, ConfigError> {
    let (config, reset) = read_config(path)?;
    if reset.is_empty() {
        Ok(config)
    } else {
        Err(ConfigError::Broken(format!(
            "Unusable settings in the config file: {}",
            reset.join(", ")
        )))
    }
}

/// The settings in the file at `path`, and the names of those that could not be
/// used and hold their fallback value instead. Fails only when the file as a
/// whole cannot be read.
fn read_config(path: &Path) -> Result<(AppConfig, Vec<String>), ConfigError> {
    let content = match fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(ConfigError::Missing),
        Err(e) => {
            return Err(ConfigError::Broken(format!(
                "Failed to read config file at {:?}: {}",
                path, e
            )))
        }
    };

    // Not `e` itself: its text quotes the offending line of the file, which can hold a secret
    // (an old build's token), and this reason goes to the log and the terminal.
    let table: toml::Table = toml::from_str(&content).map_err(|e| {
        let line = e.span().map(|span| {
            content[..span.start.min(content.len())]
                .bytes()
                .filter(|b| *b == b'\n')
                .count()
                + 1
        });
        ConfigError::Broken(match line {
            Some(line) => format!(
                "Failed to parse config file: {} (line {})",
                e.message(),
                line
            ),
            None => format!("Failed to parse config file: {}", e.message()),
        })
    })?;

    // `signaling_server_url` (a ws:// URL) became `server_url` (the server the app asks for its
    // signaling server). The value cannot carry over, as its meaning changed, so say that the
    // default server is used instead of doing it silently.
    if table.contains_key("signaling_server_url") {
        tracing::warn!(
            "config.toml sets signaling_server_url, which is no longer read; set server_url \
             (http:// or https://) to use another server"
        );
    }

    Ok(keep_usable(table))
}

/// Takes the settings in `table` one at a time, so that one this version cannot
/// use (written by a later version, or out of range) does not cost the others.
/// Such a setting gets what [`AppConfig::after_damaged_file`] has for it, which
/// is the cautious choice where it matters; its name is returned.
///
/// A setting is kept when the configuration still reads and validates with it
/// added, so a new field needs nothing here.
fn keep_usable(table: toml::Table) -> (AppConfig, Vec<String>) {
    let usable = |table: &toml::Table| {
        table
            .clone()
            .try_into::<AppConfig>()
            .ok()
            .filter(|config| config.validate().is_ok())
    };
    let mut fallback = toml::Table::try_from(AppConfig::after_damaged_file())
        .expect("the default settings serialize");
    let mut kept = toml::Table::new();
    let mut reset = Vec::new();
    for (name, value) in table {
        let mut with_it = kept.clone();
        with_it.insert(name.clone(), value);
        if usable(&with_it).is_some() {
            kept = with_it;
        } else {
            if let Some(value) = fallback.remove(&name) {
                kept.insert(name.clone(), value);
            }
            reset.push(name);
        }
    }
    let config = usable(&kept).expect("only usable settings and defaults were kept");
    (config, reset)
}

/// A config file that could not be used in full, kept under another name so
/// the settings in use can be saved without losing what the user had written.
#[derive(Debug, Clone, PartialEq)]
pub struct SetAside {
    /// Where the file was.
    pub from: PathBuf,
    /// Where it is kept now, as it was.
    pub to: PathBuf,
    /// What could not be used.
    pub unusable: Unusable,
}

/// How much of a config file could not be used.
#[derive(Debug, Clone, PartialEq)]
pub enum Unusable {
    /// The file as a whole, for this reason. The defaults are used.
    File(String),
    /// These settings only. The others are used.
    Settings(Vec<String>),
}

impl std::fmt::Display for SetAside {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { from, to, unusable } = self;
        match unusable {
            Unusable::File(reason) => write!(
                f,
                "{from:?} could not be used ({reason}); kept as {to:?} and starting from the default settings"
            ),
            Unusable::Settings(names) => write!(
                f,
                "{from:?} holds settings this version cannot use ({}); they are back to their defaults, and the file as it was is kept as {to:?}",
                names.join(", ")
            ),
        }
    }
}

/// What [`load_config_or_set_aside`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct LoadedConfig {
    pub config: AppConfig,
    /// Set when the file could not be used in full and a copy of it was kept.
    pub set_aside: Option<SetAside>,
}

/// [`load_config`], but a file that cannot be used in full does not stop the
/// start. A file that is not readable TOML is renamed to `config.toml.bak`
/// (`.bak2`, ... when that is taken) and the defaults are used. When only some
/// settings are unusable, those go back to their defaults and the file is
/// copied there before it is rewritten. Either way the next save cannot lose
/// what the user had written. A missing file yields the defaults quietly. Fails
/// only when the copy cannot be kept or the file replaced - the caller must
/// then not save.
pub fn load_config_or_set_aside() -> Result<LoadedConfig, String> {
    load_config_or_set_aside_from(&config_path().ok_or(ConfigError::NoDirectory)?)
}

/// [`load_config_or_set_aside`] for the file at `path`.
pub fn load_config_or_set_aside_from(path: &Path) -> Result<LoadedConfig, String> {
    load_or_set_aside(path, |from, to| fs::rename(from, to))
}

/// [`load_config_or_set_aside_from`] with the move (`rename(from, to)`) given, so a
/// test can make it fail.
fn load_or_set_aside(
    path: &Path,
    rename: impl FnOnce(&Path, &Path) -> std::io::Result<()>,
) -> Result<LoadedConfig, String> {
    match read_config(path) {
        Ok((config, reset)) if reset.is_empty() => Ok(LoadedConfig {
            config,
            set_aside: None,
        }),
        Ok((config, reset)) => keep_copy_and_rewrite(path, config, reset),
        Err(ConfigError::Missing) => Ok(LoadedConfig {
            config: AppConfig::default(),
            set_aside: None,
        }),
        Err(ConfigError::NoDirectory) => Err(ConfigError::NoDirectory.to_string()),
        Err(ConfigError::Broken(reason)) => {
            let to = reserve_backup_path(path).map_err(|e| {
                format!("{reason}; and no name for the backup could be reserved: {e}")
            })?;
            if let Err(e) = rename(path, &to) {
                // Give back the empty file that reserved the name; the damaged
                // file stays where it was, untouched.
                let _ = fs::remove_file(&to);
                return Err(format!(
                    "{reason}; and it could not be moved aside to {to:?}: {e}"
                ));
            }
            let set_aside = SetAside {
                from: path.to_path_buf(),
                to: to.clone(),
                unusable: Unusable::File(reason.clone()),
            };
            tracing::warn!("{set_aside}");
            let config = AppConfig::after_damaged_file();
            if let Err(e) = save_config_to(path, &config) {
                let restored = fs::rename(&to, path).map_or_else(
                    |back| format!("; it is left at {to:?}: {back}"),
                    |()| String::new(),
                );
                return Err(format!(
                    "{reason}; and fresh settings could not be written: {e}{restored}"
                ));
            }
            Ok(LoadedConfig {
                config,
                set_aside: Some(set_aside),
            })
        }
    }
}

/// Copies the file at `path` aside, then writes `config` (what could be read of
/// it) in its place, so the settings in `reset` are reported once.
fn keep_copy_and_rewrite(
    path: &Path,
    config: AppConfig,
    reset: Vec<String>,
) -> Result<LoadedConfig, String> {
    let names = reset.join(", ");
    let to = reserve_backup_path(path).map_err(|e| {
        format!("unusable settings ({names}); and no name for the backup could be reserved: {e}")
    })?;
    if let Err(e) = fs::copy(path, &to)
        .and_then(|_| save_config_to(path, &config).map_err(std::io::Error::other))
    {
        let _ = fs::remove_file(&to);
        return Err(format!(
            "unusable settings ({names}); and the file could not be copied to {to:?} and rewritten: {e}"
        ));
    }
    let set_aside = SetAside {
        from: path.to_path_buf(),
        to,
        unusable: Unusable::Settings(reset),
    };
    tracing::warn!("{set_aside}");
    Ok(LoadedConfig {
        config,
        set_aside: Some(set_aside),
    })
}

/// Reserves `config.toml.bak`, or the first of `config.toml.bak2`, `.bak3`, ... that does not
/// exist, by creating it empty (`create_new` fails if it is there, so two processes setting a
/// file aside at once cannot pick the same name); the rename then replaces the empty file.
/// An earlier backup is never replaced.
fn reserve_backup_path(path: &Path) -> std::io::Result<PathBuf> {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "config.toml".to_string());
    for n in 1u32.. {
        let suffix = if n == 1 {
            ".bak".to_string()
        } else {
            format!(".bak{n}")
        };
        let candidate = path.with_file_name(format!("{name}{suffix}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!("an unbounded range has a free name")
}

/// Save configuration to the config file
///
/// Creates the config directory if it doesn't exist.
pub fn save_config(config: &AppConfig) -> Result<(), String> {
    save_config_to(
        &config_path().ok_or("Could not determine config directory")?,
        config,
    )
}

/// [`save_config`] to the file at `path`.
pub fn save_config_to(path: &Path, config: &AppConfig) -> Result<(), String> {
    // Create config directory if it doesn't exist
    if let Some(config_dir) = path.parent() {
        if !config_dir.exists() {
            fs::create_dir_all(config_dir).map_err(|e| {
                format!("Failed to create config directory {:?}: {}", config_dir, e)
            })?;
        }
    }

    // Serialize config to TOML
    let content =
        toml::to_string_pretty(config).map_err(|e| format!("Failed to serialize config: {}", e))?;

    // Write beside it and rename over it, so a failure part-way (a full disk,
    // a crash) leaves the old file whole instead of a truncated one that the
    // next start could not read.
    let partial = path.with_extension("toml.partial");
    fs::write(&partial, content)
        .map_err(|e| format!("Failed to write config file {:?}: {}", partial, e))?;
    fs::rename(&partial, path)
        .map_err(|e| format!("Failed to replace config file {:?}: {}", path, e))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_a_config_directory_is_named_it_is_the_one_used() {
        assert_eq!(
            config_dir_in(Some("/tmp/one-instance".into())),
            Some(PathBuf::from("/tmp/one-instance"))
        );
    }

    #[test]
    fn when_no_config_directory_is_named_the_systems_own_is_used() {
        for unset in [None, Some(std::ffi::OsString::new())] {
            let dir = config_dir_in(unset).expect("a home directory");
            assert!(dir.ends_with(APP_NAME), "{dir:?}");
        }
    }

    fn measured_on(config: &AppConfig) -> DeviceDelay {
        DeviceDelay {
            delay_ms: 23.4,
            spread_ms: 0.8,
            input_device_id: config.input_device_id.clone(),
            output_device_id: config.output_device_id.clone(),
            buffer_size: config.buffer_size,
            sample_rate: config.sample_rate,
            measured_at: 1_762_300_000,
        }
    }

    #[test]
    fn when_the_devices_are_still_the_ones_measured_the_delay_is_current() {
        let mut config = AppConfig {
            input_device_id: Some("in-a".into()),
            output_device_id: Some("out-a".into()),
            ..AppConfig::default()
        };
        config.device_delay = Some(measured_on(&config));

        assert_eq!(
            config.current_device_delay().map(|d| d.delay_ms),
            Some(23.4)
        );
    }

    #[test]
    fn when_a_device_the_buffer_or_the_rate_changes_the_old_delay_is_not_current() {
        let base = AppConfig {
            input_device_id: Some("in-a".into()),
            ..AppConfig::default()
        };
        let measured = measured_on(&base);
        for changed in [
            AppConfig {
                input_device_id: Some("in-b".into()),
                ..base.clone()
            },
            AppConfig {
                output_device_id: Some("out-b".into()),
                ..base.clone()
            },
            AppConfig {
                buffer_size: 128,
                ..base.clone()
            },
            AppConfig {
                sample_rate: 96000,
                ..base.clone()
            },
        ] {
            let config = AppConfig {
                device_delay: Some(measured.clone()),
                ..changed
            };
            assert_eq!(config.current_device_delay(), None);
        }
    }

    #[test]
    fn a_measured_delay_survives_saving_and_loading_and_a_file_without_one_has_none() {
        let mut config = AppConfig::default();
        config.device_delay = Some(measured_on(&config));
        let text = toml::to_string_pretty(&config).expect("saves");

        let loaded: AppConfig = toml::from_str(&text).expect("loads");

        assert_eq!(loaded, config);
        let old: AppConfig = toml::from_str("buffer_size = 64").expect("loads");
        assert_eq!(old.device_delay, None);
    }

    #[test]
    fn test_default_config() {
        let config = AppConfig::default();
        assert_eq!(config.input_device_id, None);
        assert_eq!(config.output_device_id, None);
        assert_eq!(config.buffer_size, 64);
        assert_eq!(config.server_url, None);
    }

    #[test]
    fn when_the_file_still_holds_the_removed_room_history_it_loads_without_it() {
        let config: AppConfig = toml::from_str(
            "buffer_size = 128\n\n[[connection_history]]\nroom_code = \"ABC234\"\nconnected_at = \"2026-09-01T00:00:00Z\"\n",
        )
        .unwrap();

        assert_eq!(config.buffer_size, 128);
        assert!(!toml::to_string(&config).unwrap().contains("ABC234"));
    }

    #[test]
    fn when_no_terms_version_is_saved_the_terms_are_not_accepted() {
        assert!(!AppConfig::default().terms_accepted());
        let config: AppConfig = toml::from_str("buffer_size = 64").unwrap();
        assert!(!config.terms_accepted());
    }

    #[test]
    fn when_the_saved_terms_version_is_older_than_the_current_one_the_terms_are_not_accepted() {
        let config: AppConfig =
            toml::from_str(&format!("terms_version = {}", TERMS_VERSION - 1)).unwrap();
        assert!(!config.terms_accepted());
    }

    #[test]
    fn when_the_saved_terms_version_is_the_current_one_the_terms_are_accepted() {
        let config: AppConfig =
            toml::from_str(&format!("terms_version = {}", TERMS_VERSION)).unwrap();
        assert!(config.terms_accepted());
    }

    #[test]
    fn when_the_setting_is_absent_the_app_updates_itself() {
        assert!(AppConfig::default().auto_update);
        let config: AppConfig = toml::from_str("buffer_size = 64").unwrap();
        assert!(config.auto_update);
    }

    #[test]
    fn when_the_setting_is_off_in_the_file_the_app_does_not_update_itself() {
        let config: AppConfig = toml::from_str("auto_update = false").unwrap();
        assert!(!config.auto_update);
    }

    #[test]
    fn when_the_setting_is_absent_the_name_is_asked_before_entering_a_room() {
        assert!(AppConfig::default().ask_name_on_entry);
        let config: AppConfig = toml::from_str("peer_name = \"Aki\"").unwrap();
        assert!(config.ask_name_on_entry);
    }

    #[test]
    fn when_the_setting_is_off_in_the_file_the_name_is_not_asked() {
        let config: AppConfig = toml::from_str("ask_name_on_entry = false").unwrap();
        assert!(!config.ask_name_on_entry);
    }

    #[test]
    fn when_the_setting_is_absent_the_audio_packets_are_marked() {
        assert!(AppConfig::default().voice_priority);
        let config: AppConfig = toml::from_str("peer_name = \"Aki\"").unwrap();
        assert!(config.voice_priority);
    }

    #[test]
    fn when_the_setting_is_off_in_the_file_the_audio_packets_are_not_marked() {
        let config: AppConfig = toml::from_str("voice_priority = false").unwrap();
        assert!(!config.voice_priority);
    }

    #[test]
    fn when_the_setting_is_absent_the_router_is_asked_to_open_the_audio_port() {
        assert!(AppConfig::default().open_router_port);
        let config: AppConfig = toml::from_str("peer_name = \"Aki\"").unwrap();
        assert!(config.open_router_port);
    }

    #[test]
    fn when_the_setting_is_off_in_the_file_the_router_is_not_asked() {
        let config: AppConfig = toml::from_str("open_router_port = false").unwrap();
        assert!(!config.open_router_port);
    }

    #[test]
    fn test_server_url_falls_back_to_the_build_default() {
        let config = AppConfig::default();
        assert_eq!(config.effective_server_url(), DEFAULT_SERVER_URL);
    }

    #[test]
    fn test_configured_server_url_overrides_the_build_default() {
        let config = AppConfig {
            server_url: Some("https://server.example.com".to_string()),
            ..Default::default()
        };
        assert_eq!(config.effective_server_url(), "https://server.example.com");
    }

    #[test]
    fn test_config_validation_valid() {
        let config = AppConfig {
            input_device_id: Some("device1".to_string()),
            output_device_id: Some("device2".to_string()),
            buffer_size: 64,
            server_url: Some("https://example.com".to_string()),
            ..Default::default()
        };
        assert!(config.validate().is_ok());
    }

    #[test]
    fn test_config_validation_invalid_buffer_size() {
        let config = AppConfig {
            buffer_size: 100, // Invalid
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    /// The settings stop offering 32 on Linux, but the file and the CLI still
    /// take it (a PipeWire set to a period of 32, the measuring tools).
    #[test]
    fn a_buffer_size_the_settings_do_not_offer_is_still_valid_in_the_config() {
        for samples in VALID_BUFFER_SIZES {
            let config = AppConfig {
                buffer_size: samples,
                ..Default::default()
            };
            assert!(config.validate().is_ok(), "{samples} was refused");
        }
        assert!(offered_buffer_sizes()
            .iter()
            .all(|samples| VALID_BUFFER_SIZES.contains(samples)));
    }

    #[test]
    fn test_config_validation_invalid_url() {
        let config = AppConfig {
            server_url: Some("wss://example.com".to_string()), // Invalid, should be http/https
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_config_serialization_roundtrip() {
        let config = AppConfig {
            input_device_id: Some("input-device".to_string()),
            output_device_id: Some("output-device".to_string()),
            buffer_size: 128,
            server_url: Some("https://server.example.com".to_string()),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).unwrap();
        let parsed: AppConfig = toml::from_str(&toml_str).unwrap();

        assert_eq!(config, parsed);
    }

    /// The email-OTP account fields were removed, but a config.toml
    /// written by an older build that had accounts still contains them. Upgrading must not
    /// fail to parse, and the surviving settings must be preserved.
    #[test]
    fn test_config_with_removed_account_fields_still_deserializes() {
        let toml_str = r#"
            buffer_size = 128
            peer_name = "TestUser"
            account_token = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
            account_token_expires_at = 1800000000
        "#;

        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.buffer_size, 128);
        assert_eq!(config.peer_name, "TestUser");
        config
            .validate()
            .expect("a config carrying leftover account fields must still be valid");
    }

    #[test]
    fn test_config_deserialization_with_defaults() {
        // Test that missing fields get default values
        let toml_str = r#"
            input_device_id = "some-device"
        "#;

        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.input_device_id, Some("some-device".to_string()));
        assert_eq!(config.output_device_id, None);
        assert_eq!(config.buffer_size, 64); // Default
        assert_eq!(config.server_url, None);
        assert_eq!(config.sample_rate, 48000); // Default
    }

    #[test]
    fn peer_name_of_32_japanese_characters_is_accepted() {
        // 32 characters but 96 bytes in UTF-8
        let name = "あ".repeat(MAX_PEER_NAME_CHARS);
        let config = AppConfig {
            peer_name: name.clone(),
            ..Default::default()
        };
        assert!(config.validate().is_ok());
        assert_eq!(validate_peer_name(&name), Ok(name.as_str()));
    }

    #[test]
    fn peer_name_of_33_characters_is_refused_whatever_their_width() {
        for unit in ["a", "あ", "é"] {
            let config = AppConfig {
                peer_name: unit.repeat(MAX_PEER_NAME_CHARS + 1),
                ..Default::default()
            };
            assert!(config.validate().is_err(), "33 x {unit} was accepted");
        }
    }

    #[test]
    fn peer_name_is_measured_without_the_spaces_around_it() {
        let padded = format!("  {}  ", "a".repeat(MAX_PEER_NAME_CHARS));
        assert_eq!(
            validate_peer_name(&padded),
            Ok("a".repeat(MAX_PEER_NAME_CHARS).as_str())
        );
    }

    #[test]
    fn peer_name_of_only_spaces_is_refused() {
        assert!(validate_peer_name("   ").is_err());
        assert!(validate_peer_name("").is_err());
    }

    #[test]
    fn sample_rate_error_lists_every_valid_rate() {
        let config = AppConfig {
            sample_rate: 22050,
            ..Default::default()
        };
        let message = config.validate().unwrap_err();
        for rate in VALID_SAMPLE_RATES {
            assert!(message.contains(&rate.to_string()), "{message}");
        }
    }

    #[test]
    fn test_default_sample_rate() {
        let config = AppConfig::default();
        assert_eq!(config.sample_rate, 48000);
    }

    #[test]
    fn test_sample_rate_validation_valid() {
        for &rate in &[44100, 48000, 96000] {
            let config = AppConfig {
                sample_rate: rate,
                ..Default::default()
            };
            assert!(config.validate().is_ok(), "Rate {} should be valid", rate);
        }
    }

    #[test]
    fn test_sample_rate_validation_invalid() {
        let config = AppConfig {
            sample_rate: 22050, // Invalid
            ..Default::default()
        };
        assert!(config.validate().is_err());

        let config = AppConfig {
            sample_rate: 0,
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_sample_rate_deserialization() {
        let toml_str = r#"
            sample_rate = 96000
        "#;

        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.sample_rate, 96000);
    }

    #[test]
    fn test_sample_rate_backward_compatibility() {
        // Old config without sample_rate should use default
        let toml_str = r#"
            buffer_size = 128
            peer_name = "TestUser"
        "#;

        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.sample_rate, 48000); // Default
    }

    #[test]
    fn test_default_language_is_none() {
        // No language chosen yet: the GUI falls back to browser/OS detection.
        let config = AppConfig::default();
        assert_eq!(config.language, None);
    }

    #[test]
    fn test_language_backward_compatibility() {
        // A config.toml written before the `language` field existed has no `language` key.
        let toml_str = r#"
            buffer_size = 128
            peer_name = "TestUser"
        "#;

        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.language, None);
    }

    #[test]
    fn test_language_validation_valid() {
        for &language in &VALID_LANGUAGES {
            let config = AppConfig {
                language: Some(language.to_string()),
                ..Default::default()
            };
            assert!(
                config.validate().is_ok(),
                "language {} should be valid",
                language
            );
        }
    }

    #[test]
    fn test_language_validation_invalid() {
        let config = AppConfig {
            language: Some("fr".to_string()),
            ..Default::default()
        };
        assert!(config.validate().is_err());
    }

    #[test]
    fn test_language_deserialization() {
        let toml_str = r#"
            language = "ja"
        "#;

        let config: AppConfig = toml::from_str(toml_str).unwrap();
        assert_eq!(config.language, Some("ja".to_string()));
    }

    #[test]
    fn test_language_serialization_roundtrip() {
        let config = AppConfig {
            language: Some("ja".to_string()),
            ..Default::default()
        };

        let toml_str = toml::to_string(&config).unwrap();
        let parsed: AppConfig = toml::from_str(&toml_str).unwrap();

        assert_eq!(config, parsed);
    }

    #[test]
    fn when_the_file_is_not_there_loading_says_it_is_missing() {
        let dir = tempfile::tempdir().unwrap();

        assert_eq!(
            load_config_from(&dir.path().join("config.toml")),
            Err(ConfigError::Missing)
        );
    }

    #[test]
    fn when_the_file_cannot_be_parsed_loading_says_it_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "preset = [").unwrap();

        assert!(matches!(
            load_config_from(&path),
            Err(ConfigError::Broken(_))
        ));
    }

    #[test]
    fn when_the_file_fails_validation_loading_says_it_is_broken() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "sample_rate = 12345\n").unwrap();

        assert!(matches!(
            load_config_from(&path),
            Err(ConfigError::Broken(_))
        ));
    }

    #[test]
    fn when_the_file_is_missing_the_defaults_are_used_and_nothing_is_set_aside() {
        let dir = tempfile::tempdir().unwrap();

        let loaded = load_config_or_set_aside_from(&dir.path().join("config.toml")).unwrap();

        assert_eq!(loaded.config, AppConfig::default());
        assert_eq!(loaded.set_aside, None);
    }

    #[test]
    fn when_the_file_is_broken_it_is_kept_as_a_backup_and_the_defaults_are_used() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "preset = [").unwrap();

        let loaded = load_config_or_set_aside_from(&path).unwrap();

        assert_eq!(loaded.config, AppConfig::after_damaged_file());
        let set_aside = loaded.set_aside.expect("the file was set aside");
        assert_eq!(set_aside.to, dir.path().join("config.toml.bak"));
        assert_eq!(fs::read_to_string(&set_aside.to).unwrap(), "preset = [");
    }

    #[test]
    fn when_a_damaged_file_was_set_aside_the_next_load_still_has_usage_reporting_off() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "preset = [").unwrap();

        load_config_or_set_aside_from(&path).unwrap();
        let next = load_config_or_set_aside_from(&path).unwrap();

        assert_eq!(next.config.usage_reporting, Some(false));
        assert_eq!(next.set_aside, None);
    }

    #[test]
    fn when_fresh_settings_cannot_be_written_the_damaged_file_stays_where_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "preset = [").unwrap();
        fs::create_dir(path.with_extension("toml.partial")).unwrap();

        let result = load_config_or_set_aside_from(&path);

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "preset = [");
        assert!(!dir.path().join("config.toml.bak").exists());
    }

    #[test]
    fn when_the_file_cannot_be_moved_aside_no_empty_backup_is_left_and_the_file_is_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "preset = [").unwrap();

        let result = load_or_set_aside(&path, |_, _| {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "denied",
            ))
        });

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "preset = [");
        let files: Vec<_> = fs::read_dir(dir.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(files, vec![std::ffi::OsString::from("config.toml")]);
    }

    #[test]
    fn when_a_backup_is_already_there_a_second_broken_file_does_not_replace_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(dir.path().join("config.toml.bak"), "first").unwrap();
        fs::write(&path, "second = [").unwrap();

        let loaded = load_config_or_set_aside_from(&path).unwrap();

        assert_eq!(
            fs::read_to_string(dir.path().join("config.toml.bak")).unwrap(),
            "first"
        );
        let set_aside = loaded.set_aside.expect("the file was set aside");
        assert_eq!(set_aside.to, dir.path().join("config.toml.bak2"));
        assert_eq!(fs::read_to_string(&set_aside.to).unwrap(), "second = [");
    }

    #[test]
    fn when_the_file_is_fine_it_is_loaded_and_left_where_it_is() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, "peer_name = \"Ann\"\n").unwrap();

        let loaded = load_config_or_set_aside_from(&path).unwrap();

        assert_eq!(loaded.config.peer_name, "Ann");
        assert_eq!(loaded.set_aside, None);
        assert!(path.exists());
    }

    #[test]
    fn when_the_file_is_broken_the_reason_names_the_line_but_does_not_quote_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(
            &path,
            "peer_name = \"Ann\"\naccount_token = \"s3cret-value\" [\n",
        )
        .unwrap();

        let Err(ConfigError::Broken(reason)) = load_config_from(&path) else {
            panic!("expected a broken file");
        };

        assert!(reason.contains("line 2"), "{reason}");
        assert!(!reason.contains("s3cret-value"), "{reason}");
    }

    /// The settings a person has made, none of them at its default. Written out in full, without
    /// `..Default::default()`, so a new setting does not compile until it is given a value here.
    fn every_setting_made() -> AppConfig {
        let mut config = AppConfig {
            input_device_id: Some("in-a".into()),
            output_device_id: Some("out-a".into()),
            buffer_size: 256,
            server_url: Some("https://server.example.com".into()),
            preset: AudioPreset::HighQuality,
            peer_name: "Ann".into(),
            ask_name_on_entry: false,
            voice_priority: false,
            open_router_port: false,
            sample_rate: 96000,
            input_channel_l: 3,
            input_channel_r: Some(4),
            output_channel_l: 5,
            output_channel_r: Some(6),
            transmit_channels: 1,
            input_limiter: false,
            output_limiter: false,
            wasapi_mode: WasapiMode::Exclusive,
            language: Some("ja".into()),
            usage_reporting: Some(true),
            auto_update: false,
            buffer_asks: crate::network::buffer_request::Policy::Never,
            terms_version: Some(TERMS_VERSION),
            terms_accepted_at: Some(1_762_300_000),
            device_delay: None,
        };
        config.device_delay = Some(measured_on(&config));
        config
    }

    fn written(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    const FROM_A_LATER_VERSION: &str =
        "preset = \"studio\"\npeer_name = \"Ann\"\ninput_device_id = \"in-a\"\nterms_version = 1\n";

    #[test]
    fn when_a_setting_holds_a_value_this_version_does_not_know_the_others_are_kept() {
        let (_dir, path) = written(FROM_A_LATER_VERSION);

        let config = load_config_or_set_aside_from(&path).unwrap().config;

        assert_eq!(config.preset, AudioPreset::default());
        assert_eq!(config.peer_name, "Ann");
        assert_eq!(config.input_device_id.as_deref(), Some("in-a"));
        assert!(config.terms_accepted());
    }

    #[test]
    fn when_a_setting_was_reset_the_file_as_it_was_is_kept_and_the_next_load_is_quiet() {
        let (dir, path) = written(FROM_A_LATER_VERSION);

        let first = load_config_or_set_aside_from(&path).unwrap();
        let next = load_config_or_set_aside_from(&path).unwrap();

        assert_eq!(
            fs::read_to_string(dir.path().join("config.toml.bak")).unwrap(),
            FROM_A_LATER_VERSION
        );
        assert_eq!(next.config, first.config);
        assert_eq!(next.set_aside, None);
        assert!(!dir.path().join("config.toml.bak2").exists());
    }

    #[test]
    fn when_a_setting_is_reset_it_is_named_and_its_value_is_not_quoted() {
        let (_dir, path) =
            written("sample_rate = 12345\nserver_url = \"ws://s3cret@example.com\"\n");

        let loaded = load_config_or_set_aside_from(&path).unwrap();

        let said = loaded.set_aside.expect("something was reset").to_string();
        assert!(said.contains("sample_rate"), "{said}");
        assert!(said.contains("server_url"), "{said}");
        assert!(!said.contains("12345"), "{said}");
        assert!(!said.contains("s3cret"), "{said}");
    }

    #[test]
    fn when_the_agreed_terms_version_cannot_be_read_the_terms_are_not_accepted() {
        let (_dir, path) = written("terms_version = \"one\"\npeer_name = \"Ann\"\n");

        let config = load_config_or_set_aside_from(&path).unwrap().config;

        assert!(!config.terms_accepted());
        assert_eq!(config.peer_name, "Ann");
    }

    #[test]
    fn when_the_usage_reporting_choice_cannot_be_read_nothing_is_reported() {
        let (_dir, path) = written("usage_reporting = \"sometimes\"\n");

        let config = load_config_or_set_aside_from(&path).unwrap().config;

        assert_eq!(config.usage_reporting, Some(false));
    }

    #[test]
    fn when_any_one_setting_cannot_be_read_only_that_one_goes_back() {
        let made = toml::Table::try_from(every_setting_made()).unwrap();
        let fallback = toml::Table::try_from(AppConfig::after_damaged_file()).unwrap();
        for key in made.keys() {
            let mut file = made.clone();
            file.insert(key.clone(), toml::Value::Array(vec![true.into()]));
            let (_dir, path) = written(&toml::to_string(&file).unwrap());

            let config = load_config_or_set_aside_from(&path).unwrap().config;

            let mut expected = made.clone();
            match fallback.get(key) {
                Some(value) => expected.insert(key.clone(), value.clone()),
                None => expected.remove(key),
            };
            assert_eq!(toml::Table::try_from(config).unwrap(), expected, "{key}");
        }
    }

    #[test]
    fn when_the_repaired_settings_cannot_be_written_the_file_stays_where_it_was() {
        let (dir, path) = written(FROM_A_LATER_VERSION);
        fs::create_dir(path.with_extension("toml.partial")).unwrap();

        let result = load_config_or_set_aside_from(&path);

        assert!(result.is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), FROM_A_LATER_VERSION);
        assert!(!dir.path().join("config.toml.bak").exists());
    }
}
