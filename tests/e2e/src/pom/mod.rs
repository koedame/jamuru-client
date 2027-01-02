//! Page object model for the jamuru desktop app.
//!
//! Scenarios describe what a *user* does and sees. They go through the
//! screens in [`screens`]; they never see a CSS selector, a window label or
//! an HTTP call. That indirection is the point: a UI restructure should
//! change page objects, not tests.
//!
//! Requires the app to be built with the `e2e-control` feature - see
//! [`App::launch`].

pub mod driver;
pub mod element;
pub mod fake_relay;
pub mod loopback_audio;
pub mod screens;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use driver::{Driver, DriverResult};
use screens::{ConnectionScreen, ConsentScreen, HelperScreen, SessionScreen, SettingsScreen};

/// How long to wait for the app to answer its first health check. Generous
/// because it covers process start plus webview creation on a cold cache.
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the app's standard output and standard error are captured, inside
/// the throwaway `$HOME`.
const CONSOLE_FILE: &str = "console.txt";

/// Default for waits on UI transitions.
pub const UI_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a window the app creates on demand (the settings window) may take
/// to load its page after the app has created it. It is a second webview, so
/// it pays the same start-up cost as the main window: well under a second on
/// an idle machine, but on a loaded runner with software rendering a fresh
/// webview has been seen to run no script for more than [`UI_TIMEOUT`]
/// although the window already existed and the press that opened it had been
/// delivered.
pub const WINDOW_LOAD_TIMEOUT: Duration = Duration::from_secs(30);

/// A running jamuru app under test.
pub struct App {
    driver: Driver,
    process: Child,
    /// Isolated `$HOME` for this run; dropped (and deleted) with the app.
    _home: tempfile::TempDir,
    binary: PathBuf,
}

pub struct UncontrolledApp {
    process: Child,
    home: tempfile::TempDir,
}

impl UncontrolledApp {
    pub fn launch(control_port: Option<&str>) -> DriverResult<Self> {
        let home =
            tempfile::tempdir().map_err(|e| format!("could not create a temp HOME: {}", e))?;
        seed_config(home.path(), None, None, "", Terms::Agreed)?;
        let mut command = Command::new(default_binary_path());
        command
            .env_remove("JAMJAM_E2E_CONTROL_PORT")
            .env("HOME", home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Some(value) = control_port {
            command.env("JAMJAM_E2E_CONTROL_PORT", value);
        }
        let process = command
            .spawn()
            .map_err(|e| format!("could not start the app: {}", e))?;
        Ok(Self { process, home })
    }

    pub fn process_id(&self) -> u32 {
        self.process.id()
    }

    pub fn log_text(&self) -> String {
        std::fs::read_to_string(self.home.path().join(log_file_relative_path())).unwrap_or_default()
    }
}

impl Drop for UncontrolledApp {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl App {
    /// The operating-system id of the app's process
    pub fn process_id(&self) -> u32 {
        self.process.id()
    }

    /// Builds nothing - it launches the binary at `binary` and waits for the
    /// control channel.
    ///
    /// The caller must have built that binary **with the `e2e-control`
    /// feature**. A plain `cargo build` overwrites the same path without the
    /// feature, and the app then starts normally but never opens the port,
    /// which looks like a hang. [`Self::launch`] resolves and checks the path
    /// so that failure mode reports itself.
    pub fn launch_binary(binary: &Path) -> DriverResult<Self> {
        Self::launch_binary_with_devices(binary, None, None)
    }

    /// [`Self::launch_binary`], pinning the audio devices in the seeded config.
    pub fn launch_binary_with_devices(
        binary: &Path,
        input_device: Option<&str>,
        output_device: Option<&str>,
    ) -> DriverResult<Self> {
        Self::launch_binary_with_env(binary, input_device, output_device, &[])
    }

    /// [`Self::launch_binary_with_devices`], also setting environment variables
    /// for the app (for example `JAMURU_LOG`).
    pub fn launch_binary_with_env(
        binary: &Path,
        input_device: Option<&str>,
        output_device: Option<&str>,
        env: &[(&str, &str)],
    ) -> DriverResult<Self> {
        Self::launch_binary_seeded(binary, input_device, output_device, "", None, &[], env)
    }

    /// Launches the release build with the jamuru server pinned to
    /// `server_url` and `args` on its command line (an invite link, as the OS
    /// passes it).
    ///
    /// A release build uses the server it was built with unless the config
    /// says otherwise, and the scenarios that need the app connected use a
    /// local one. Build it first, with any remote server - the config replaces it:
    /// `JAMJAM_SERVER_URL=https://jamuru.example.com cargo build --release --manifest-path src-tauri/Cargo.toml --features e2e-control`
    pub fn launch_release(server_url: &str, args: &[&str]) -> DriverResult<Self> {
        Self::launch_binary_seeded(
            &release_binary_path(),
            None,
            None,
            &server_url_setting(server_url),
            None,
            args,
            &[],
        )
    }

    fn launch_binary_seeded(
        binary: &Path,
        input_device: Option<&str>,
        output_device: Option<&str>,
        settings: &str,
        identity: Option<&[u8; 32]>,
        args: &[&str],
        env: &[(&str, &str)],
    ) -> DriverResult<Self> {
        Self::launch_binary_with_terms(
            binary,
            input_device,
            output_device,
            settings,
            identity,
            args,
            env,
            Terms::Agreed,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn launch_binary_with_terms(
        binary: &Path,
        input_device: Option<&str>,
        output_device: Option<&str>,
        settings: &str,
        identity: Option<&[u8; 32]>,
        args: &[&str],
        env: &[(&str, &str)],
        terms: Terms,
    ) -> DriverResult<Self> {
        if !binary.exists() {
            return Err(format!(
                "app binary not found at {}. Build it first:\n  \
                 cargo build --manifest-path src-tauri/Cargo.toml --features e2e-control \
                 (add --release for the release build)",
                binary.display()
            ));
        }

        let port = free_port()?;
        // A throwaway $HOME keeps the run from reading or writing the
        // developer's real config.toml and device_identity.json - the
        // `directories` crate derives the app data dir from it. Product code
        // needs no test-only override for this.
        let home =
            tempfile::tempdir().map_err(|e| format!("could not create a temp HOME: {}", e))?;
        seed_config(home.path(), input_device, output_device, settings, terms)?;
        if let Some(secret) = identity {
            seed_identity(home.path(), secret)?;
        }

        // Stdout and stderr go to one file in the throwaway $HOME so a
        // scenario can read what the app printed, in the order it printed it.
        let console = std::fs::File::create(home.path().join(CONSOLE_FILE))
            .map_err(|e| format!("could not create the console file: {}", e))?;
        let console_err = console
            .try_clone()
            .map_err(|e| format!("could not share the console file: {}", e))?;

        let process = Command::new(binary)
            .stdout(console)
            .stderr(console_err)
            .args(args)
            .env("JAMJAM_E2E_CONTROL_PORT", port.to_string())
            .env("HOME", home.path())
            // Where the log file and the config land on Linux; an inherited
            // value would put them outside the throwaway $HOME, and the
            // config seeded below would never be read.
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .envs(env.iter().copied())
            .spawn()
            .map_err(|e| format!("could not start {}: {}", binary.display(), e))?;

        let app = Self {
            driver: Driver::new(port),
            process,
            _home: home,
            binary: binary.to_path_buf(),
        };

        app.wait_for_control_channel(port)?;

        Ok(app)
    }

    fn wait_for_control_channel(&self, port: u16) -> DriverResult<()> {
        wait_for(LAUNCH_TIMEOUT, || self.driver.is_healthy()).map_err(|_| {
            format!(
                "app did not open its control channel on port {} within {:?}. \
                 Was it built with --features e2e-control?",
                port, LAUNCH_TIMEOUT
            )
        })
    }

    pub fn restart(&mut self) -> DriverResult<()> {
        let _ = self.process.kill();
        let _ = self.process.wait();

        let port = free_port()?;
        self.process = Command::new(&self.binary)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .env("JAMJAM_E2E_CONTROL_PORT", port.to_string())
            .env("HOME", self._home.path())
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_CONFIG_HOME")
            .spawn()
            .map_err(|e| format!("could not start {}: {}", self.binary.display(), e))?;
        self.driver = Driver::new(port);
        self.wait_for_control_channel(port)
    }

    pub fn config_text(&self) -> String {
        config_dir(self._home.path())
            .ok()
            .and_then(|dir| std::fs::read_to_string(dir.join("config.toml")).ok())
            .unwrap_or_default()
    }

    /// Launches the app from its conventional build location.
    pub fn launch() -> DriverResult<Self> {
        Self::launch_with_devices(None, None)
    }

    /// Launches from the conventional build location with `env` set for the app.
    pub fn launch_with_env(env: &[(&str, &str)]) -> DriverResult<Self> {
        Self::launch_binary_with_env(&default_binary_path(), None, None, env)
    }

    /// Launches with the audio devices pinned in the app's own config file.
    ///
    /// The device is seeded through `config.toml` rather than the settings UI
    /// because streaming reads it at start-up; changing it afterwards would
    /// race the connect sequence. Writing into the throwaway `$HOME` keeps it
    /// scoped to this run.
    pub fn launch_with_devices(
        input_device: Option<&str>,
        output_device: Option<&str>,
    ) -> DriverResult<Self> {
        Self::launch_binary_with_devices(&default_binary_path(), input_device, output_device)
    }

    /// [`Self::launch_with_devices`], also writing `settings` (TOML lines such
    /// as `input_channel_l = 5`) into the app's `config.toml`.
    pub fn launch_with_devices_and_settings(
        input_device: Option<&str>,
        output_device: Option<&str>,
        settings: &str,
    ) -> DriverResult<Self> {
        Self::launch_binary_seeded(
            &default_binary_path(),
            input_device,
            output_device,
            settings,
            None,
            &[],
            &[],
        )
    }

    /// Launches the debug build with the jamuru server pinned to
    /// `server_url`, for scenarios about what the connection screen shows
    /// when that URL is wrong or unreachable (a leftover dev/test value in
    /// `config.toml`, for example). [`Self::launch_release`] is the
    /// release-build equivalent.
    pub fn launch_with_server_url(server_url: &str) -> DriverResult<Self> {
        Self::launch_binary_seeded(
            &default_binary_path(),
            None,
            None,
            &server_url_setting(server_url),
            None,
            &[],
            &[],
        )
    }

    /// Launches the debug build as someone who has not agreed to the terms of
    /// use yet (a first launch), with the jamuru server pinned to
    /// `server_url`.
    pub fn launch_first_run_with_server_url(server_url: &str) -> DriverResult<Self> {
        Self::launch_binary_with_terms(
            &default_binary_path(),
            None,
            None,
            &server_url_setting(server_url),
            None,
            &[],
            &[],
            Terms::NotYet,
        )
    }

    /// The consent screen shown on a first launch.
    pub fn consent_screen(&self) -> ConsentScreen<'_> {
        ConsentScreen::new(&self.driver)
    }

    /// Launches the debug build as the device whose secret key is `secret`
    /// (`jamjam::network::DeviceIdentity::from_secret_bytes`), so a scenario
    /// can tell the signaling server which device the app is before it
    /// connects - the app lists rooms as soon as it starts.
    pub fn launch_as_device(secret: &[u8; 32]) -> DriverResult<Self> {
        Self::launch_binary_seeded(
            &default_binary_path(),
            None,
            None,
            "",
            Some(secret),
            &[],
            &[],
        )
    }

    /// The app's log file inside the throwaway `$HOME`. The path mirrors what
    /// Tauri derives for the log directory of the app identifier on each platform.
    pub fn log_file_path(&self) -> PathBuf {
        self._home.path().join(log_file_relative_path())
    }

    /// Where the app keeps the install ID and the record of a crash, inside the
    /// throwaway `$HOME` (`ProjectDirs` of `jamuru`, then `usage`).
    pub fn usage_state_dir(&self) -> PathBuf {
        let home = self._home.path();
        if cfg!(target_os = "macos") {
            home.join("Library/Application Support/jamuru/usage")
        } else if cfg!(target_os = "windows") {
            home.join("AppData/Local/jamuru/data/usage")
        } else {
            home.join(".local/share/jamuru/usage")
        }
    }

    /// What the app has printed to its standard output and standard error so
    /// far, interleaved as written. This is the console a `journalctl` or a
    /// terminal would show; empty if it printed nothing.
    pub fn console_text(&self) -> String {
        std::fs::read_to_string(self._home.path().join(CONSOLE_FILE)).unwrap_or_default()
    }

    /// What the app has written to its log file so far; empty if there is none yet.
    pub fn log_text(&self) -> String {
        std::fs::read_to_string(self.log_file_path()).unwrap_or_default()
    }

    pub fn connection_screen(&self) -> ConnectionScreen<'_> {
        ConnectionScreen::new(&self.driver)
    }

    /// The in-session screen: room sidebar, mixer and chat.
    pub fn session_screen(&self) -> SessionScreen<'_> {
        SessionScreen::new(&self.driver)
    }

    pub fn settings_screen(&self) -> SettingsScreen<'_> {
        SettingsScreen::new(&self.driver)
    }

    /// The window someone helping works in, once it is open.
    /// `None` while no help is going on from this app.
    pub fn helper_screen(&self) -> DriverResult<Option<HelperScreen<'_>>> {
        Ok(self
            .open_windows()?
            .into_iter()
            .find(|label| label.starts_with(screens::HELP_WINDOW_PREFIX))
            .map(|label| HelperScreen::new(&self.driver, label)))
    }

    /// Calls one of the app's commands the way its own UI does:
    /// any command the app registers, with its arguments named as the webview
    /// names them (camelCase: `{"connId": 1}`). The outer error is the control
    /// channel failing; the inner `Result` is the command's own answer, so a
    /// scenario can assert on a refusal.
    ///
    /// For putting the app into a state quickly, or reaching a feature no
    /// page object covers yet. What a user does and sees still goes through
    /// the screens.
    pub fn invoke(
        &self,
        command: &str,
        args: serde_json::Value,
    ) -> DriverResult<Result<serde_json::Value, String>> {
        self.driver.invoke(command, &args)
    }

    /// The audio settings in effect (`settings_get`).
    pub fn audio_settings(&self) -> DriverResult<serde_json::Value> {
        self.invoke("settings_get", serde_json::json!({}))?
            .map_err(|e| format!("settings_get failed: {}", e))
    }

    /// Changes one audio setting (`settings_change`), for example
    /// `json!({"setting": "buffer_size", "samples": 128})`. Returns the
    /// settings now in effect, or the app's reason for refusing.
    pub fn change_audio_setting(
        &self,
        change: serde_json::Value,
    ) -> DriverResult<Result<serde_json::Value, String>> {
        self.invoke("settings_change", serde_json::json!({ "change": change }))
    }

    /// Labels of the windows the user currently has open.
    pub fn open_windows(&self) -> DriverResult<Vec<String>> {
        self.driver.open_windows()
    }

    /// Whole rendered document of the main window. For assertions phrased
    /// over the entire screen, such as "this string appears nowhere".
    pub fn main_window_html(&self) -> DriverResult<String> {
        self.driver.dom(None)
    }
}

impl Drop for App {
    fn drop(&mut self) {
        // Kill unconditionally: a scenario that panicked mid-test must not
        // leave a GUI process behind holding the audio device.
        let _ = self.process.kill();
        let _ = self.process.wait();
        // The throwaway $HOME is deleted right after this, and with it
        // everything the app said. A failure on a machine nobody can log in
        // to (CI) would otherwise leave only "timed out".
        if std::thread::panicking() {
            for (title, path) in [
                ("console", self._home.path().join(CONSOLE_FILE)),
                ("log file", self.log_file_path()),
            ] {
                match std::fs::read_to_string(&path) {
                    Ok(text) => {
                        eprintln!("---- app {title} ----\n{text}\n---- end of app {title} ----")
                    }
                    Err(e) => eprintln!("---- app {title} unreadable ({}): {e}", path.display()),
                }
            }
        }
    }
}

/// Two copies of the app started the way a person starts them: with no
/// control channel, which is also what switches the one-copy hand-over off
/// (`src-tauri/src/single_instance.rs`). The second gets `args`, an invite link
/// as the OS passes it.
pub struct TwoCopies {
    first: Child,
    second: Child,
    _home: tempfile::TempDir,
}

impl TwoCopies {
    /// Starts the first copy and, once its log says it is up, the second.
    pub fn launch(second_args: &[&str]) -> DriverResult<Self> {
        let binary = default_binary_path();
        if !binary.exists() {
            return Err(format!("app binary not found at {}", binary.display()));
        }
        let home =
            tempfile::tempdir().map_err(|e| format!("could not create a temp HOME: {}", e))?;
        seed_config(home.path(), None, None, "", Terms::Agreed)?;
        let start = |args: &[&str]| {
            Command::new(&binary)
                .args(args)
                .env("HOME", home.path())
                .env_remove("XDG_DATA_HOME")
                .env_remove("XDG_CONFIG_HOME")
                .env_remove("JAMJAM_E2E_CONTROL_PORT")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .map_err(|e| format!("could not start {}: {}", binary.display(), e))
        };
        let mut first = start(&[])?;
        let log = home.path().join(log_file_relative_path());
        let up = wait_for(LAUNCH_TIMEOUT, || {
            std::fs::read_to_string(&log).is_ok_and(|text| text.contains("config:"))
        });
        if up.is_err() {
            let _ = first.kill();
            let _ = first.wait();
            return Err("the first copy did not write its start-up log".to_string());
        }
        let second = start(second_args)?;
        Ok(Self {
            first,
            second,
            _home: home,
        })
    }

    /// Whether the second copy ended within `timeout`.
    pub fn second_ended_within(&mut self, timeout: Duration) -> bool {
        wait_for(timeout, || matches!(self.second.try_wait(), Ok(Some(_)))).is_ok()
    }

    /// Whether the first copy is still running.
    pub fn first_is_running(&mut self) -> bool {
        matches!(self.first.try_wait(), Ok(None))
    }
}

impl Drop for TwoCopies {
    fn drop(&mut self) {
        for process in [&mut self.first, &mut self.second] {
            let _ = process.kill();
            let _ = process.wait();
        }
    }
}

/// Whether the throwaway `$HOME` starts with the terms of use agreed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Terms {
    /// The config says so; the app starts as it does for someone who has
    /// already agreed.
    Agreed,
    /// A first launch: the app asks first and reaches no server until then.
    NotYet,
}

/// The `config.toml` line that pins the jamuru server.
fn server_url_setting(server_url: &str) -> String {
    format!("server_url = {:?}\n", server_url)
}

/// Writes a `config.toml` into the throwaway `$HOME` so the app starts with
/// the devices a scenario needs.
///
/// The path mirrors what `directories`' `ProjectDirs` derives for the app on
/// this platform. Only written when a scenario asks for specific devices -
/// otherwise the app should see a first-run state.
fn seed_config(
    home: &Path,
    input_device: Option<&str>,
    output_device: Option<&str>,
    settings: &str,
    terms: Terms,
) -> DriverResult<()> {
    let config_dir = config_dir(home)?;

    let mut toml = String::new();
    // The user has agreed to the terms of use, as every scenario but the
    // first-launch one assumes: until they have, the app shows the consent
    // screen and reaches no server.
    if terms == Terms::Agreed {
        toml.push_str(&format!(
            "terms_version = {}\n",
            jamjam::config::TERMS_VERSION
        ));
        // Nor does a scenario that creates or joins a room go through the
        // "which name to use" step the app asks before entering:
        // that is the person's first decision, not what the scenario is about.
        // A scenario that wants it asks for it in `settings`.
        if !settings.contains("ask_name_on_entry") {
            toml.push_str("ask_name_on_entry = false\n");
        }
    }
    if let Some(device) = input_device {
        // The app stores cpal's stable device id, not the display name a
        // scenario passes in here - resolve it the same way the app does
        // (see `loopback_audio::resolve_device_id`).
        let id = loopback_audio::resolve_device_id(device)?;
        toml.push_str(&format!("input_device_id = {:?}\n", id));
    }
    if let Some(device) = output_device {
        let id = loopback_audio::resolve_device_id(device)?;
        toml.push_str(&format!("output_device_id = {:?}\n", id));
    }
    toml.push_str(settings);

    if toml.is_empty() {
        return Ok(());
    }
    let path = config_dir.join("config.toml");
    std::fs::write(&path, toml).map_err(|e| format!("could not write {}: {}", path.display(), e))
}

/// Writes the device identity the app loads at start-up, in the file format
/// of `src-tauri/src/device_identity.rs`, next to `config.toml`.
fn seed_identity(home: &Path, secret: &[u8; 32]) -> DriverResult<()> {
    let stored = serde_json::json!({
        "version": 1,
        "secret_key": data_encoding::BASE64.encode(secret),
    });
    let path = config_dir(home)?.join("device_identity.json");
    std::fs::write(&path, stored.to_string())
        .map_err(|e| format!("could not write {}: {}", path.display(), e))
}

/// The app's config directory under the throwaway `$HOME`, created if missing.
fn config_dir(home: &Path) -> DriverResult<PathBuf> {
    let dir = if cfg!(target_os = "macos") {
        home.join("Library/Application Support/jamuru")
    } else if cfg!(target_os = "windows") {
        home.join("AppData/Roaming/jamuru/config")
    } else {
        home.join(".config/jamuru")
    };
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("could not create {}: {}", dir.display(), e))?;
    Ok(dir)
}

/// Where the app writes its log, relative to `$HOME`.
fn log_file_relative_path() -> &'static str {
    if cfg!(target_os = "macos") {
        "Library/Logs/me.koeda.jamuru/jamuru.log"
    } else if cfg!(target_os = "windows") {
        "AppData/Local/me.koeda.jamuru/logs/jamuru.log"
    } else {
        ".local/share/me.koeda.jamuru/logs/jamuru.log"
    }
}

/// Path the app binary lands at, relative to this crate.
fn default_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/target/debug")
        .join(if cfg!(windows) {
            "jamuru-app.exe"
        } else {
            "jamuru-app"
        })
}

/// Path the release build of the app lands at, relative to this crate.
fn release_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../src-tauri/target/release")
        .join(if cfg!(windows) {
            "jamuru-app.exe"
        } else {
            "jamuru-app"
        })
}

/// Asks the OS for an unused port. Bound and released immediately, so there
/// is a small race window before the app claims it - acceptable for a test
/// harness, and far simpler than a port file the app has to write.
fn free_port() -> DriverResult<u16> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|e| format!("could not reserve a port: {}", e))?;
    listener
        .local_addr()
        .map(|addr| addr.port())
        .map_err(|e| format!("could not read the reserved port: {}", e))
}

/// The condition never held before the deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimedOut;

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "timed out")
    }
}

impl std::error::Error for TimedOut {}

/// Polls `condition` until it holds or `timeout` elapses. Public so
/// scenarios can wait on a state no page object models directly.
pub fn wait_until(timeout: Duration, condition: impl FnMut() -> bool) -> Result<(), TimedOut> {
    wait_for(timeout, condition)
}

/// Polls `condition` until it holds or `timeout` elapses.
pub(crate) fn wait_for(
    timeout: Duration,
    mut condition: impl FnMut() -> bool,
) -> Result<(), TimedOut> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if condition() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if condition() {
        Ok(())
    } else {
        Err(TimedOut)
    }
}
