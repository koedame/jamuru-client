//! Configuration Tauri commands
//!
//! The configuration model and its file I/O live in the core library
//! (`jamjam::config`) so the CLI shares one config file with the GUI.
//! This module is the IPC surface over it.

use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter};

pub use jamjam::config::{
    config_path, load_config_or_set_aside, save_config_to, AppConfig, AudioPreset,
    DEFAULT_SAMPLE_RATE, DEFAULT_SERVER_URL, VALID_SAMPLE_RATES,
};

/// The saved configuration, or the defaults when there is none.
///
/// A missing file is the normal first run and yields the defaults quietly. A
/// file that exists but cannot be used is moved aside to `config.toml.bak`
/// (logged), so the defaults - and the next save - do not write over the
/// user's settings unseen.
pub fn saved_or_default() -> AppConfig {
    startup_config().config
}

/// The configuration the app starts from (see [`startup_config`]).
#[derive(Debug, Clone, PartialEq)]
pub struct StartupConfig {
    pub config: AppConfig,
    /// Set when the saved file could not be used and could not be set aside:
    /// it is still on disk, so nothing may be saved over it. Says why.
    pub save_blocked: Option<String>,
    /// The name the saved file is kept under, when it could not be used in full.
    pub set_aside_as: Option<String>,
}

/// [`saved_or_default`], also telling whether saving must be refused.
pub fn startup_config() -> StartupConfig {
    startup_from(load_config_or_set_aside())
}

fn startup_from(loaded: Result<jamjam::config::LoadedConfig, String>) -> StartupConfig {
    match loaded {
        Ok(loaded) => StartupConfig {
            config: loaded.config,
            save_blocked: None,
            set_aside_as: loaded.set_aside.and_then(|set_aside| {
                let name = set_aside.to.file_name()?;
                Some(name.to_string_lossy().into_owned())
            }),
        },
        Err(e) => {
            tracing::warn!(
                "Could not read the saved settings, using the defaults without saving: {}",
                e
            );
            StartupConfig {
                config: AppConfig::after_damaged_file(),
                save_blocked: Some(e),
                set_aside_as: None,
            }
        }
    }
}

/// Called with the new configuration after each successful save
type SavedHook = Box<dyn Fn(&AppConfig) + Send + Sync>;

/// State for configuration management
///
/// The one place the app's configuration is changed: every change is a
/// read-modify-write under one lock ([`Self::update_with`]), so two made at
/// once - the user in one window and a helper, say - cannot both start from
/// the same old config and have the second undo the first.
pub struct ConfigState {
    /// Where the configuration is saved; `None` when the platform has no
    /// config directory, in which case every save fails.
    path: Option<PathBuf>,
    config: Mutex<AppConfig>,
    on_saved: Mutex<Option<SavedHook>>,
    /// Why every save is refused (the saved file is damaged and could not be
    /// set aside, so a save would write over it).
    save_blocked: Option<String>,
    /// See [`StartupConfig::set_aside_as`].
    set_aside_as: Option<String>,
}

impl ConfigState {
    /// Create a new ConfigState starting from the configuration
    /// loaded at startup (see [`startup_config`]); it is not read again, so
    /// a file that was damaged and set aside is not looked at twice.
    pub fn new(startup: StartupConfig) -> Self {
        let mut state = Self::with(config_path(), startup.config);
        state.save_blocked = startup.save_blocked;
        state.set_aside_as = startup.set_aside_as;
        state
    }

    /// A ConfigState saving to the file at `path`, starting from `config`
    /// (what is in the file is not read).
    #[cfg(test)]
    pub fn at(path: PathBuf, config: AppConfig) -> Self {
        Self::with(Some(path), config)
    }

    fn with(path: Option<PathBuf>, config: AppConfig) -> Self {
        Self {
            path,
            config: Mutex::new(config),
            on_saved: Mutex::new(None),
            save_blocked: None,
            set_aside_as: None,
        }
    }

    /// Calls `hook` with the new configuration after each successful save.
    pub fn on_saved(&self, hook: impl Fn(&AppConfig) + Send + Sync + 'static) {
        if let Ok(mut on_saved) = self.on_saved.lock() {
            *on_saved = Some(Box::new(hook));
        }
    }

    /// Get a clone of the current configuration
    pub fn get(&self) -> Result<AppConfig, String> {
        self.config
            .lock()
            .map(|guard| guard.clone())
            .map_err(|e| format!("Failed to lock config: {}", e))
    }

    /// The jamuru server to connect through
    ///
    /// Falls back to the build default when the config cannot be read, so the
    /// connection screen and diagnostics always use the same server.
    pub fn server_url(&self) -> String {
        self.get()
            .map(|c| c.effective_server_url().to_string())
            .unwrap_or_else(|_| DEFAULT_SERVER_URL.to_string())
    }

    /// Changes the configuration and saves it, as one step.
    ///
    /// `change` gets the configuration as it is and returns the one to save,
    /// with a value to hand back. Nothing changes - in memory or on disk - if
    /// `change` fails, the result does not validate, or it cannot be saved
    /// (or saving is blocked: see [`StartupConfig::save_blocked`]).
    pub fn update_with<T, E: From<String>>(
        &self,
        change: impl FnOnce(&AppConfig) -> Result<(AppConfig, T), E>,
    ) -> Result<(AppConfig, T), E> {
        let mut config = self
            .config
            .lock()
            .map_err(|e| format!("Failed to lock config: {}", e))?;
        if let Some(why) = &self.save_blocked {
            return Err(format!("The settings were not saved: {why}").into());
        }
        let (next, value) = change(&config)?;
        next.validate()?;
        let path = self
            .path
            .as_deref()
            .ok_or_else(|| "Could not determine config directory".to_string())?;
        save_config_to(path, &next)?;
        *config = next.clone();

        // Still under the lock, so hooks see the saves in the order they
        // happened (a late hook with an older config would undo a newer one).
        // A hook must not change the config itself.
        if let Ok(on_saved) = self.on_saved.lock() {
            if let Some(hook) = on_saved.as_ref() {
                hook(&next);
            }
        }
        drop(config);
        Ok((next, value))
    }

    /// [`Self::update_with`] for a change that cannot fail by itself.
    pub fn modify(&self, change: impl FnOnce(&mut AppConfig)) -> Result<AppConfig, String> {
        self.update_with(|current| {
            let mut next = current.clone();
            change(&mut next);
            Ok::<_, String>((next, ()))
        })
        .map(|(config, ())| config)
    }
}

impl Default for ConfigState {
    fn default() -> Self {
        Self::new(startup_config())
    }
}

// =============================================================================
// Tauri Commands
// =============================================================================

/// Load configuration from disk
///
/// Returns the current configuration (from file or defaults if file doesn't exist).
#[tauri::command]
pub fn config_load(state: tauri::State<'_, ConfigState>) -> Result<AppConfig, String> {
    state.get().map(AppConfig::with_usage_reporting_resolved)
}

/// The name the settings file was kept under at startup because some or all of
/// it could not be read, or `None` when all of it was.
#[tauri::command]
pub fn config_get_set_aside_file(state: tauri::State<'_, ConfigState>) -> Option<String> {
    state.set_aside_as.clone()
}

/// Turn usage reporting on or off
#[tauri::command]
pub fn config_set_usage_reporting(
    enabled: bool,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    state.modify(|config| config.usage_reporting = Some(enabled))?;
    Ok(())
}

/// Get the jamuru server URL from configuration
///
/// Returns None if using the default server.
#[tauri::command]
pub fn config_get_server_url(
    state: tauri::State<'_, ConfigState>,
) -> Result<Option<String>, String> {
    let config = state.get()?;
    Ok(config.server_url)
}

/// Set the jamuru server URL in configuration
///
/// Pass None to use the default server.
#[tauri::command]
pub fn config_set_server_url(
    url: Option<String>,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    state.modify(|config| config.server_url = url)?;
    Ok(())
}

/// Get the jamuru server URL the app will actually use.
///
/// Unlike [`config_get_server_url`], never `None`: resolves to the build
/// default when no override is configured, so the UI can always show what it
/// is (or will be) connecting to.
#[tauri::command]
pub fn config_get_effective_server_url(state: tauri::State<'_, ConfigState>) -> String {
    state.server_url()
}

/// Preset information returned to the frontend
#[derive(Debug, Clone, Serialize)]
pub struct PresetInfo {
    /// Preset identifier (e.g., "zero-latency")
    pub id: String,
    /// Recommended buffer size in samples
    pub buffer_size: u32,
    /// Recommended jitter buffer frames
    pub jitter_buffer_frames: u32,
}

/// Get the current preset
#[tauri::command]
pub fn config_get_preset(state: tauri::State<'_, ConfigState>) -> Result<String, String> {
    let config = state.get()?;
    Ok(config.preset.name().to_string())
}

/// List all available presets
#[tauri::command]
pub fn config_list_presets() -> Vec<PresetInfo> {
    let offered = jamjam::config::offered_buffer_sizes();
    AudioPreset::all()
        .into_iter()
        .filter(|p| offered.contains(&p.frame_size()))
        .map(|p| PresetInfo {
            id: p.name().to_string(),
            buffer_size: p.frame_size(),
            jitter_buffer_frames: p.jitter_buffer_frames(),
        })
        .collect()
}

// =============================================================================
// Peer Name Commands
// =============================================================================

/// Get the user's display name
///
/// Returns the configured peer name for use in sessions.
#[tauri::command]
pub fn config_get_peer_name(state: tauri::State<'_, ConfigState>) -> Result<String, String> {
    let config = state.get()?;
    Ok(config.peer_name)
}

/// Set the user's display name
///
/// Updates and persists the peer name used in sessions.
#[tauri::command]
pub fn config_set_peer_name(
    name: String,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    let trimmed = jamjam::config::validate_peer_name(&name)?;
    state.modify(|config| config.peer_name = trimmed.to_string())?;
    Ok(())
}

/// Turn the name check before creating or entering a room on or off
///
/// Off is what ticking "use this name from now on" in that check does.
#[tauri::command]
pub fn config_set_ask_name_on_entry(
    enabled: bool,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    state.modify(|config| config.ask_name_on_entry = enabled)?;
    Ok(())
}

/// Turn the marking of the audio packets as voice on or off; takes effect when the next session starts
#[tauri::command]
pub fn config_set_voice_priority(
    enabled: bool,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    state.modify(|config| config.voice_priority = enabled)?;
    Ok(())
}

/// Turn asking the router to forward the audio port on or off; takes effect when the room is next entered
#[tauri::command]
pub fn config_set_open_router_port(
    enabled: bool,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    state.modify(|config| config.open_router_port = enabled)?;
    Ok(())
}

// =============================================================================
// Language Commands
// =============================================================================

/// Get the persisted UI language
///
/// Returns None if the user has not chosen one yet (the GUI falls back to
/// browser/OS detection in that case).
#[tauri::command]
pub fn config_get_language(state: tauri::State<'_, ConfigState>) -> Result<Option<String>, String> {
    let config = state.get()?;
    Ok(config.language)
}

/// Set the UI language and notify every open window
///
/// Persists the choice so a restarted window shows it too, and emits
/// `i18n:language-changed` so windows other than the one the user changed it
/// in (e.g. the main window while the settings window is open) switch
/// immediately. A Tauri event rather than the localStorage `storage` event,
/// because separate webviews don't fire `storage` consistently.
#[tauri::command]
pub fn config_set_language(
    language: String,
    app: AppHandle,
    state: tauri::State<'_, ConfigState>,
) -> Result<(), String> {
    state.modify(|config| config.language = Some(language.clone()))?;

    app.emit("i18n:language-changed", language)
        .map_err(|e| e.to_string())
}

// =============================================================================
// Sample Rate Commands
// =============================================================================

/// Get the configured sample rate
///
/// Returns the current sample rate in Hz.
#[tauri::command]
pub fn config_get_sample_rate(state: tauri::State<'_, ConfigState>) -> Result<u32, String> {
    let config = state.get()?;
    Ok(config.sample_rate)
}

/// A sample rate the app offers
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleRateInfo {
    /// Sample rate in Hz
    pub rate: u32,
    /// Human-readable label
    pub label: String,
    /// Whether this is the recommended rate
    pub recommended: bool,
}

pub fn sample_rates() -> Vec<SampleRateInfo> {
    VALID_SAMPLE_RATES
        .iter()
        .map(|&rate| SampleRateInfo {
            rate,
            label: format!("{} Hz", rate),
            recommended: rate == DEFAULT_SAMPLE_RATE,
        })
        .collect()
}

// =============================================================================
// Channel Configuration Commands
// =============================================================================

/// Get transmit channel count
///
/// Returns 1 for mono, 2 for stereo
#[tauri::command]
pub fn config_get_transmit_channels(state: tauri::State<'_, ConfigState>) -> Result<u32, String> {
    let config = state.get()?;
    Ok(config.transmit_channels)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn when_the_damaged_file_could_not_be_set_aside_the_defaults_are_used_and_saving_is_blocked() {
        let startup = startup_from(Err("no room for a backup".to_string()));

        assert_eq!(startup.config, AppConfig::after_damaged_file());
        assert_eq!(
            startup.save_blocked.as_deref(),
            Some("no room for a backup")
        );
    }

    #[test]
    fn when_the_settings_file_was_set_aside_at_startup_the_screen_is_told_its_new_name() {
        let startup = startup_from(Ok(jamjam::config::LoadedConfig {
            config: AppConfig::default(),
            set_aside: Some(jamjam::config::SetAside {
                from: PathBuf::from("dir/config.toml"),
                to: PathBuf::from("dir/config.toml.bak"),
                unusable: jamjam::config::Unusable::Settings(vec!["preset".into()]),
            }),
        }));

        assert_eq!(startup.set_aside_as.as_deref(), Some("config.toml.bak"));
    }

    #[test]
    fn when_saving_is_blocked_a_change_fails_and_the_file_on_disk_is_not_overwritten() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "preset = [").unwrap();
        let mut state = ConfigState::at(path.clone(), AppConfig::default());
        state.save_blocked = Some("no room for a backup".to_string());

        let before = state.get().unwrap().usage_reporting_on();

        let result = state.modify(|config| config.usage_reporting = Some(!before));

        assert!(result.is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "preset = [");
        assert_eq!(state.get().unwrap().usage_reporting_on(), before);
    }
}
