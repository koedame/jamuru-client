//! GUI E2E scenarios: everything the user can operate, and the states they
//! can observe.
//!
//! These drive the real Tauri app - Rust backend, webview, React, IPC - via
//! the `e2e-control` channel. That is what separates them from the UI unit
//! tests and Storybook, which only exercise Pure components.
//!
//! Run with:
//! ```text
//! cargo build --manifest-path ../../src-tauri/Cargo.toml --features e2e-control
//! cargo test --features gui --test gui -- --test-threads=1
//! ```
//!
//! Serialized on [`APP_LOCK`]: each scenario launches a real desktop app that
//! opens audio devices, and two of those competing produces failures that
//! have nothing to do with the code under test.
#![cfg(feature = "gui")]

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use common::fake_signaling::FakeSignaling;
use jamjam_e2e_tests::pom::fake_relay::{FakeRelay, Target};
use jamjam_e2e_tests::pom::loopback_audio;
use jamjam_e2e_tests::pom::screens::{ConnectionState, SettingsTab};
use jamjam_e2e_tests::pom::{App, TwoCopies, UncontrolledApp, UI_TIMEOUT};

#[path = "../../common/mod.rs"]
mod common;

static APP_LOCK: Mutex<()> = Mutex::new(());

fn exclusive() -> MutexGuard<'static, ()> {
    APP_LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Launches the app and waits for the connection screen to settle, which is
/// the entry point of every user journey below.
///
/// Settling matters: the app auto-connects on start-up, and while that is in
/// flight the panel shows a loading variant with no form. Acting before it
/// resolves races the start-up sequence.
fn launch() -> (MutexGuard<'static, ()>, App) {
    let guard = exclusive();
    let app = App::launch().expect("app should launch with the e2e-control feature");
    app.connection_screen()
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("connection screen should settle into an operable state");
    (guard, app)
}

/// [`launch`] as someone whose saved settings keep usage reporting off, the way
/// a release build starts. The app under test is the beta build (`debug-remote`),
/// which starts with it on, so the scenarios that turn it on begin from here.
fn launch_with_usage_reporting_off() -> (MutexGuard<'static, ()>, App) {
    let guard = exclusive();
    let app = App::launch_with_devices_and_settings(None, None, "usage_reporting = false")
        .expect("app should launch with the e2e-control feature");
    app.connection_screen()
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("connection screen should settle into an operable state");
    (guard, app)
}

/// The start-up auto-connect has to time out against a signaling server that
/// is not there, which takes longer than an ordinary UI transition.
const LAUNCH_SETTLE: Duration = Duration::from_secs(30);

// ---------------------------------------------------------------------------
// Launch and the states the connection screen can be in
// ---------------------------------------------------------------------------

/// The user reaches the connection screen with no account step in between.
#[test]
fn launching_the_app_shows_the_connection_screen() {
    let (_guard, app) = launch();
    let screen = app.connection_screen();

    assert!(screen.is_displayed().unwrap());
    assert!(
        screen.create_room_button().is_visible().unwrap(),
        "the user should be able to start a room straight away"
    );
}

/// There is no account registration: a device is identified by its own key.
/// No email or verification-code UI
/// may appear anywhere on the first screen.
#[test]
fn the_first_screen_asks_for_no_account() {
    let (_guard, app) = launch();
    let html = app.main_window_html().unwrap().to_lowercase();

    for forbidden in [
        "メールアドレス",
        "認証コード",
        "サインイン",
        "verification code",
        "sign in",
        "email",
        "会員登録",
        "アカウント登録",
        "新規登録",
        "アカウントを作成",
        "sign up",
        "signup",
        "create account",
        "register",
    ] {
        assert!(
            !html.contains(&forbidden.to_lowercase()),
            "sign-in UI leaked back in: found {:?}",
            forbidden
        );
    }
    assert!(
        !html.contains("type=\"email\"") && !html.contains("type='email'"),
        "an email input is present"
    );
}

fn looks_like_a_device_identifier(word: &str) -> bool {
    word.len() == 26
        && word
            .chars()
            .all(|c| c.is_ascii_uppercase() || ('2'..='7').contains(&c))
}

/// The device identifier is internal. It must not be
/// rendered anywhere the user can see it.
#[test]
fn the_device_identifier_is_never_shown_to_the_user() {
    let (_guard, app) = launch();
    let screen = app.connection_screen();

    // A device id is 26 base32 characters. Nothing on screen should look
    // like one.
    let text = screen.visible_text().unwrap();
    let suspicious: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| looks_like_a_device_identifier(word))
        .collect();

    assert!(
        suspicious.is_empty(),
        "something that looks like a device identifier is on screen: {:?}",
        suspicious
    );

    // The settings window has its own scenario below; this one is only
    // about the screen the user lands on.
}

/// The screen always reports one of its defined states, so later assertions
/// can rely on `state()` rather than guessing from which elements exist.
#[test]
fn the_connection_screen_reports_a_defined_state() {
    let (_guard, app) = launch();
    let state = app.connection_screen().state().unwrap();

    // Without a signaling server on localhost the auto-connect fails, so
    // idle and error are both legitimate here; connecting is transient.
    assert!(
        matches!(
            state,
            ConnectionState::Idle | ConnectionState::Error | ConnectionState::Connecting
        ),
        "unexpected state {:?}",
        state
    );
}

// ---------------------------------------------------------------------------
// Operating the invite-code form
// ---------------------------------------------------------------------------

/// Typing a code updates the field the user sees.
#[test]
fn typing_an_invite_code_updates_the_field() {
    let (_guard, app) = launch();
    let screen = app.connection_screen();

    screen.invite_code_input().type_text("ABC234XYZ").unwrap();

    assert_eq!(screen.invite_code_input().value().unwrap(), "ABC234XYZ");
}

// ---------------------------------------------------------------------------
// The terms of use on a first launch
// ---------------------------------------------------------------------------

/// A first launch opens on the terms of use and reaches no server - not to
/// connect, not to ask whether it is enrolled - until the user has agreed.
/// Once they have, the app goes on as it always does.
#[test]
fn a_first_launch_shows_the_terms_and_reaches_no_server_until_they_are_agreed_to() {
    let _guard = exclusive();
    let relay = FakeRelay::start(true).expect("the fake relay should start");
    let app = App::launch_first_run_with_server_url(&relay.server_url())
        .expect("app should launch with the e2e-control feature");
    let consent = app.consent_screen();

    consent
        .wait_until_displayed(LAUNCH_SETTLE)
        .expect("a first launch should open on the consent screen");
    assert!(
        consent.ip_notice().text().unwrap().contains("IP"),
        "the screen should say that others in the room can see the IP address"
    );
    assert!(
        !consent.start_button().is_enabled().unwrap(),
        "the button should not be operable before the boxes are checked"
    );
    assert!(
        !app.connection_screen().is_displayed().unwrap(),
        "the connection screen should not be behind the consent screen"
    );

    // Both the connection and the question about enrollment start as soon as
    // the app does when the user has agreed, so a few quiet seconds mean
    // they were held back.
    std::thread::sleep(Duration::from_secs(5));
    assert_eq!(
        relay.requests(),
        0,
        "the app reached the server before the terms were agreed to"
    );

    consent.agree().expect("the user should be able to agree");

    jamjam_e2e_tests::pom::wait_until(LAUNCH_SETTLE, || relay.requests() >= 1)
        .expect("the app should reach the server once the terms are agreed to");
    app.connection_screen()
        .wait_until_displayed(UI_TIMEOUT)
        .expect("the connection screen should follow the agreement");
}

// ---------------------------------------------------------------------------
// Reaching (or failing to reach) the signaling server
// ---------------------------------------------------------------------------

/// A server the app cannot reach - a leftover dev/test URL in `config.toml`,
/// for example - names the URL and the actual error, and does not leave
/// Create/Join looking clickable while they cannot do anything.
#[test]
fn an_unreachable_server_names_the_url_and_disables_the_buttons() {
    let _guard = exclusive();
    let app = App::launch_with_server_url("https://127.0.0.1:1")
        .expect("app should launch with the e2e-control feature");
    let screen = app.connection_screen();

    screen
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("connection screen should settle into an operable state");
    assert_eq!(
        screen.state().unwrap(),
        ConnectionState::Error,
        "an unreachable server should settle into the error state, not idle"
    );

    screen
        .server_error()
        .wait_until_visible(UI_TIMEOUT)
        .expect("the server error banner should be shown");
    assert!(
        screen
            .server_error_url()
            .text()
            .unwrap()
            .contains("127.0.0.1:1"),
        "the banner should name the URL the app tried to dial"
    );
    assert!(
        !screen
            .server_error_detail()
            .text()
            .unwrap()
            .trim()
            .is_empty(),
        "the banner should show the underlying error, not just a friendly summary"
    );

    assert!(
        !screen.create_room_button().is_enabled().unwrap(),
        "Create Room should be disabled while there is no signaling connection"
    );
    assert!(
        !screen.join_button().is_enabled().unwrap(),
        "Join should be disabled while there is no signaling connection, even with a complete code"
    );

    screen
        .retry_button()
        .click()
        .expect("retry should be clickable");
    // The same unreachable URL is still configured, so this settles back
    // into the error state rather than connecting - it should not hang or
    // crash.
    screen
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("retrying against the same URL should still settle, not hang");
}

// ---------------------------------------------------------------------------
// The settings window
// ---------------------------------------------------------------------------

/// The settings button opens a real second window.
#[test]
fn the_settings_button_opens_the_settings_window() {
    let (_guard, app) = launch();

    assert!(
        !app.settings_screen().is_open().unwrap(),
        "settings should not be open before it is asked for"
    );

    app.connection_screen().settings_button().click().unwrap();
    app.settings_screen()
        .wait_until_open(UI_TIMEOUT)
        .expect("settings window should open");

    assert!(app
        .open_windows()
        .unwrap()
        .contains(&"settings".to_string()));
    assert!(app.settings_screen().is_displayed().unwrap());
}

/// Every tab the user can select actually selects, and the screen shows
/// which one is active.
#[test]
fn every_settings_tab_can_be_selected() {
    let (_guard, app) = launch();

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();

    for tab in SettingsTab::all() {
        assert!(
            settings.tab(tab).is_enabled().unwrap(),
            "{:?} tab should be operable",
            tab
        );
        settings.select_tab(tab).unwrap();

        jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
            settings.selected_tab().unwrap_or(None) == Some(tab)
        })
        .unwrap_or_else(|_| panic!("{:?} tab did not become the selected tab", tab));

        assert!(
            !settings.visible_text().unwrap().trim().is_empty(),
            "{:?} tab should render content",
            tab
        );
    }
}

/// The About tab shows the running version. The E2E build is a development
/// build, which never looks for a release, so the section says so and offers
/// no check.
#[test]
fn the_about_tab_shows_the_version_and_says_a_development_build_does_not_check() {
    let (_guard, app) = launch();

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::About).unwrap();

    let update = settings.update_section();
    update.version().wait_until_visible(UI_TIMEOUT).unwrap();
    assert!(
        update
            .version()
            .text()
            .unwrap()
            .chars()
            .any(|c| c.is_ascii_digit()),
        "the running version should be shown"
    );
    assert!(
        update.message().exists().unwrap(),
        "the section should say the build does not check"
    );
    assert!(
        !update.check_button().exists().unwrap(),
        "a development build should not offer the check"
    );
}

/// The settings window must not expose the device identifier either.
#[test]
fn the_settings_window_does_not_show_the_device_identifier() {
    let (_guard, app) = launch();

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();

    for tab in SettingsTab::all() {
        settings.select_tab(tab).unwrap();
        let text = settings.visible_text().unwrap();
        let suspicious: Vec<&str> = text
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter(|word| looks_like_a_device_identifier(word))
            .collect();
        assert!(
            suspicious.is_empty(),
            "{:?} tab shows something identifier-shaped: {:?}",
            tab,
            suspicious
        );
    }
}

#[test]
fn the_language_chosen_in_settings_is_saved_and_shown_after_a_restart() {
    let (_guard, mut app) = launch();
    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::General).unwrap();
    settings
        .general_tab()
        .language_select()
        .select_value("ja")
        .unwrap();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        app.config_text().contains("language = \"ja\"")
    })
    .unwrap_or_else(|_| panic!("config.toml holds:\n{}", app.config_text()));

    app.restart().expect("the app should start again");

    jamjam_e2e_tests::pom::wait_until(LAUNCH_SETTLE, || {
        app.connection_screen()
            .create_room_button()
            .text()
            .map(|text| text == "ルームを作成")
            .unwrap_or(false)
    })
    .expect("the restarted app should be in Japanese");
}

/// Changing the language in the settings window updates the main window too.
///
/// Before this was fixed, the settings and main windows each ran their own
/// i18next instance, so only the settings window's own text changed - the
/// main window kept showing whatever it detected at launch until restarted.
#[test]
fn changing_the_language_in_settings_updates_the_main_window_immediately() {
    let (_guard, app) = launch();
    let connection = app.connection_screen();

    connection.settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::General).unwrap();

    settings
        .general_tab()
        .language_select()
        .select_value("ja")
        .unwrap();

    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        connection
            .create_room_button()
            .text()
            .map(|text| text == "ルームを作成")
            .unwrap_or(false)
    })
    .unwrap_or_else(|_| {
        panic!(
            "main window should have switched to Japanese without being told \
             to itself; it still shows {:?}",
            connection.create_room_button().text()
        )
    });

    settings
        .general_tab()
        .language_select()
        .select_value("en")
        .unwrap();

    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        connection
            .create_room_button()
            .text()
            .map(|text| text == "Create Room")
            .unwrap_or(false)
    })
    .unwrap_or_else(|_| {
        panic!(
            "main window should have switched back to English; it still shows {:?}",
            connection.create_room_button().text()
        )
    });
}

// ---------------------------------------------------------------------------
// The diagnostic log file
// ---------------------------------------------------------------------------
//
// A release build has no console and no developer tools, so `jamuru.log` is
// the only record of what a session did. These scenarios read that file from
// the throwaway `$HOME` the app was started with.

/// Waits until the log satisfies `ready`, then returns it. The Rust side
/// writes as it goes, but the webview's lines arrive after the screen loads.
fn wait_for_log(app: &App, ready: impl Fn(&str) -> bool) -> String {
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || ready(&app.log_text())).unwrap_or_else(|_| {
        panic!(
            "the log file never showed what the scenario expects. It holds:\n{}",
            app.log_text()
        )
    });
    app.log_text()
}

/// The first lines say which build ran on which system with which settings,
/// which is what a bug report needs before anything else.
#[test]
fn launching_the_app_writes_a_log_file_that_names_the_build_and_the_settings() {
    let (_guard, app) = launch();

    let log = wait_for_log(&app, |log| log.contains("config: server="));

    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../src-tauri/tauri.conf.json"))
            .expect("the app's configuration");
    assert!(
        log.contains(&format!(
            "jamuru {} starting (os={} arch={})",
            config["version"].as_str().expect("a version"),
            std::env::consts::OS,
            std::env::consts::ARCH
        )),
        "the build and system are missing:\n{}",
        log
    );
    assert!(
        log.contains("log file: ") && log.contains("jamuru.log"),
        "the log does not say where it is:\n{}",
        log
    );
    assert!(
        log.contains("config: server=http://localhost:17890"),
        "the settings in effect are missing:\n{}",
        log
    );
}

/// By default the app's own code and the webview log at debug, so a report
/// carries the detail of what the app did.
#[test]
fn by_default_the_apps_own_code_and_the_webview_log_at_debug() {
    let (_guard, app) = launch();

    let log = wait_for_log(&app, |log| log.contains(" DEBUG [webview] "));

    assert!(
        log.contains(" DEBUG [jamjam_app_lib"),
        "the app's own debug lines are missing:\n{}",
        log
    );
}

/// `JAMURU_LOG` overrides the levels: with `error`, the lines the app writes
/// at info and debug on every start-up are gone and the failed connection's
/// error remains.
#[test]
fn jamuru_log_overrides_the_levels_the_file_is_written_at() {
    let _guard = exclusive();
    let app = App::launch_with_env(&[("JAMURU_LOG", "error")])
        .expect("app should launch with the e2e-control feature");
    app.connection_screen()
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("connection screen should settle into an operable state");

    let log = wait_for_log(&app, |log| {
        log.contains(" ERROR [jamjam_app_lib::signaling] ")
    });

    for level in [" INFO ", " DEBUG ", " WARN "] {
        assert!(
            !log.contains(level),
            "JAMURU_LOG=error still wrote{}lines:\n{}",
            level,
            log
        );
    }
}

fn screen_wrote_the_failure(log: &str) -> bool {
    log.lines()
        .any(|line| line.contains("[main] [session] ") && line.contains("-> error"))
}

/// The state the connection screen is in decides which buttons do anything,
/// so its transitions and the failure that caused them are in the file: the
/// backend's own account (the step it was at and the connection attempt with
/// its URL, error and duration), the screen's line for what it saw, and the
/// failed command when the person tries again.
///
/// The start-up auto-connect fails here because no signaling server is
/// listening (see [`launch`]).
#[test]
fn a_failed_start_up_connection_is_written_to_the_log_file_from_both_sides() {
    let (_guard, app) = launch();

    // The backend writes its line as it happens; the screen's comes once it
    // has loaded and read the session.
    let log = wait_for_log(&app, |log| {
        log.contains("[session] connecting_server -> error") && screen_wrote_the_failure(log)
    });

    assert!(
        log.contains("Signaling connect to http://localhost:17890 failed after"),
        "the Rust side's account of the failed connection is missing:\n{}",
        log
    );
    assert!(
        screen_wrote_the_failure(&log),
        "the screen's line for the failed connection is missing:\n{}",
        log
    );

    app.connection_screen().retry_button().click().unwrap();
    let log = wait_for_log(&app, |log| log.contains("invoke session_connect failed"));
    assert!(
        log.contains("invoke session_connect failed"),
        "the failed command is missing:\n{}",
        log
    );
}

const LOGGED_ADDRESS: &str = "203.0.113.67:61711";

fn log_an_address_from_the_screen(app: &App) -> String {
    app.invoke(
        "log_frontend",
        serde_json::json!({ "level": "info", "message": format!("reached {LOGGED_ADDRESS}") }),
    )
    .expect("the control channel should answer")
    .expect("the line should be written");
    wait_for_log(app, |log| log.contains("reached 203.0.113."))
}

#[test]
fn by_default_an_address_is_masked_in_the_log_file() {
    let (_guard, app) = launch();

    let log = log_an_address_from_the_screen(&app);

    assert!(log.contains("reached 203.0.113.x:61711"), "{}", log);
    assert!(!log.contains(LOGGED_ADDRESS), "{}", log);
}

#[test]
fn with_redaction_turned_off_an_address_reaches_the_log_file_whole() {
    let _guard = exclusive();
    let app = App::launch_with_env(&[("JAMURU_LOG_REDACT", "off")])
        .expect("app should launch with the e2e-control feature");
    app.connection_screen()
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("connection screen should settle into an operable state");

    let log = log_an_address_from_the_screen(&app);

    assert!(log.contains("reached 203.0.113.67:61711"), "{}", log);
}

#[test]
fn the_log_shown_for_a_problem_report_is_masked_and_cut_to_512_kib() {
    use std::io::Write;

    let (_guard, app) = launch();
    let mut file = std::fs::OpenOptions::new()
        .append(true)
        .open(app.log_file_path())
        .expect("the log file");
    let filler = format!("{}\n", "x".repeat(99));
    file.write_all(filler.repeat(6000).as_bytes()).unwrap();
    file.write_all(b"password=sesame-4431\n").unwrap();
    drop(file);

    let shown = app
        .invoke("report_problem_preview", serde_json::json!({}))
        .expect("the control channel should answer")
        .expect("the log should be readable");
    let shown = shown.as_str().expect("text");

    let (marker, kept) = shown.split_once('\n').expect("a marker line");
    assert!(marker.contains("start omitted"), "{}", marker);
    assert!(kept.len() <= 524_288, "{} bytes are shown", kept.len());
    assert!(kept.len() > 524_000, "only {} bytes are shown", kept.len());
    assert!(kept.contains("password="), "the last lines are missing");
    assert!(!kept.contains("sesame-4431"), "the password is shown");
}

#[cfg(target_os = "linux")]
fn listening_tcp_sockets(pid: u32) -> usize {
    let inodes: std::collections::HashSet<String> = std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("the process's descriptors")
        .filter_map(|entry| std::fs::read_link(entry.ok()?.path()).ok())
        .filter_map(|link| {
            let link = link.to_str()?;
            Some(
                link.strip_prefix("socket:[")?
                    .strip_suffix(']')?
                    .to_string(),
            )
        })
        .collect();
    ["tcp", "tcp6"]
        .iter()
        .filter_map(|table| std::fs::read_to_string(format!("/proc/{pid}/net/{table}")).ok())
        .flat_map(|table| {
            table
                .lines()
                .skip(1)
                .map(|line| {
                    line.split_whitespace()
                        .map(str::to_string)
                        .collect::<Vec<_>>()
                })
                .collect::<Vec<_>>()
        })
        .filter(|field| field[3] == "0A" && inodes.contains(&field[9]))
        .count()
}

#[cfg(target_os = "linux")]
#[test]
fn without_a_usable_control_port_the_app_listens_on_nothing() {
    let (_guard, controlled) = launch();
    assert_eq!(listening_tcp_sockets(controlled.process_id()), 1);
    drop(controlled);

    for value in [None, Some(""), Some("not-a-port"), Some("70000")] {
        let app = UncontrolledApp::launch(value).expect("the app should start");
        jamjam_e2e_tests::pom::wait_until(LAUNCH_SETTLE, || {
            app.log_text().contains(" DEBUG [webview] ")
        })
        .unwrap_or_else(|_| panic!("the screen never loaded:\n{}", app.log_text()));

        assert_eq!(listening_tcp_sockets(app.process_id()), 0, "{value:?}");
    }
}

#[test]
fn a_room_and_a_participants_detail_do_not_show_a_device_identifier() {
    let _guard = exclusive();
    let peer = common::Peer::bind();
    let server = FakeSignaling::start_with_residents_at(&[peer.resident("friend")]);
    let _peer = AnsweringPeer::start(peer);

    let app = App::launch_with_server_url(server.url()).expect("the app should launch");
    app.connection_screen()
        .wait_until_interactive(UI_TIMEOUT)
        .unwrap_or_else(|e| panic!("{}\nThe log holds:\n{}", e, app.log_text()));
    app.invoke("session_join", serde_json::json!({ "code": "echo" }))
        .expect("the control channel should answer")
        .expect("joining the room should succeed");
    let session = app.session_screen();
    session.wait_until_displayed(UI_TIMEOUT).unwrap();
    session
        .wait_for_participants(2, UI_TIMEOUT)
        .unwrap_or_else(|e| panic!("{}", e));

    session.participant_detail_toggle().click().unwrap();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        session.participant_detail().is_visible().unwrap_or(false)
    })
    .expect("the participant's detail should open");

    let text = session.visible_text().unwrap();
    assert!(text.contains("friend"), "the room is not shown: {}", text);
    let suspicious: Vec<&str> = text
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| looks_like_a_device_identifier(word))
        .collect();
    assert!(suspicious.is_empty(), "{:?}", suspicious);
}

/// A peer for a room to hold: it answers the key exchange and says nothing
/// else, which is all the app needs to call the link up. It sends no audio
/// back, so a machine's speakers stay quiet while the scenario runs.
struct AnsweringPeer {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl AnsweringPeer {
    fn start(peer: common::Peer) -> Self {
        use std::sync::atomic::Ordering;

        peer.socket
            .set_read_timeout(Some(Duration::from_millis(20)))
            .expect("set a read timeout");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            while !stopping.load(Ordering::SeqCst) {
                let _ = peer.recv();
            }
        });
        Self {
            stop,
            thread: Some(thread),
        }
    }
}

impl Drop for AnsweringPeer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A peer for a room to hold that plays: it answers the key exchange, sends
/// the app a steady tone of `hz` at `amplitude` once the keys are agreed, and
/// counts the audio packets the app sends it.
struct PlayingPeer {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    heard: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl PlayingPeer {
    /// Frames in each packet the peer sends: one 64-frame buffer at 48 kHz
    const FRAMES: usize = 64;

    /// `hz` has to fit a whole number of periods in a packet (750 Hz and its
    /// multiples do): the meters read one buffer at a time, and only then is
    /// what they read the same for every buffer, wherever the tone started.
    fn start(peer: common::Peer, hz: f32, amplitude: f32) -> Self {
        use jamjam::network::LinkSecurity;
        use jamjam::protocol::{Packet, PacketType};
        use std::sync::atomic::Ordering;

        peer.socket
            .set_read_timeout(Some(Duration::from_millis(1)))
            .expect("set a read timeout");
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let heard = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (stopping, counting) = (stop.clone(), heard.clone());
        let thread = std::thread::spawn(move || {
            let frame = Duration::from_micros(Self::FRAMES as u64 * 1_000_000 / 48_000);
            let mut app = None;
            let mut sequence = 0u32;
            let mut next_frame_at = std::time::Instant::now();
            while !stopping.load(Ordering::SeqCst) {
                if let Ok(Some((packet, from))) = peer.recv() {
                    app = Some(from);
                    if packet.packet_type == PacketType::Audio {
                        counting.fetch_add(1, Ordering::SeqCst);
                    }
                }
                let Some(app) = app else { continue };
                if peer.link.security() != LinkSecurity::Encrypted {
                    continue;
                }
                // The frames that have come due, and no more than a few at
                // once: a thread that was away does not send a burst
                let now = std::time::Instant::now();
                if now.duration_since(next_frame_at) > frame * 8 {
                    next_frame_at = now;
                }
                while next_frame_at <= now {
                    let tone: Vec<f32> = (0..Self::FRAMES)
                        .flat_map(|i| {
                            let at = (sequence as usize * Self::FRAMES + i) as f32 / 48_000.0;
                            let sample = amplitude * (at * hz * std::f32::consts::TAU).sin();
                            [sample, sample]
                        })
                        .collect();
                    let mut samples = Vec::new();
                    jamjam::audio::encode_packed(&tone, 2, &mut samples);
                    let timestamp = sequence.wrapping_mul(Self::FRAMES as u32);
                    peer.send(Packet::audio(sequence, timestamp, samples), app);
                    sequence = sequence.wrapping_add(1);
                    next_frame_at += frame;
                }
            }
        });
        Self {
            stop,
            heard,
            thread: Some(thread),
        }
    }

    /// How many audio packets the app has sent this peer
    fn heard(&self) -> usize {
        self.heard.load(std::sync::atomic::Ordering::SeqCst)
    }
}

impl Drop for PlayingPeer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The bug this guards: with three in a room the app kept an audio link to
/// one of the others only. The third heard no one and was heard by no one,
/// while the screen listed everybody.
///
/// The app is put in a room with two peers on loopback, each playing a tone
/// of its own pitch and loudness. It has to hear both, each on the link to
/// that peer, and send its own audio to both.
#[test]
fn in_a_room_with_two_peers_the_app_hears_both_and_sends_its_audio_to_both() {
    let _guard = exclusive();
    let (quiet, loud) = (common::Peer::bind(), common::Peer::bind());
    let server =
        FakeSignaling::start_with_residents_at(&[quiet.resident("quiet"), loud.resident("loud")]);
    // A sine at 0.2 reads 14 on the meters (RMS) and one at 0.6 reads 42.
    // Played together they read 45: the two pitches do not cancel each other,
    // whatever the moment each started.
    let quiet = PlayingPeer::start(quiet, 750.0, 0.2);
    let loud = PlayingPeer::start(loud, 1500.0, 0.6);

    let app = App::launch_with_server_url(server.url()).expect("the app should launch");
    app.connection_screen()
        .wait_until_interactive(UI_TIMEOUT)
        .unwrap_or_else(|e| panic!("{}\nThe log holds:\n{}", e, app.log_text()));
    let session = app
        .invoke("session_join", serde_json::json!({ "code": "echo" }))
        .expect("the control channel should answer")
        .expect("joining the room should succeed");
    let id_of = |name: &str| -> String {
        session["room"]["participants"]
            .as_array()
            .expect("the participants")
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not in the room: {session}"))["id"]
            .as_str()
            .expect("an id")
            .to_string()
    };
    let (quiet_id, loud_id) = (id_of("quiet"), id_of("loud"));

    let status = || {
        app.invoke("streaming_status", serde_json::json!({}))
            .expect("the control channel should answer")
            .expect("the status should be read")
    };
    let link_to = |status: &serde_json::Value, id: &str| -> serde_json::Value {
        status["peers"]
            .as_array()
            .and_then(|peers| peers.iter().find(|p| p["peer_id"] == id).cloned())
            .unwrap_or(serde_json::Value::Null)
    };
    // The link to `id` is up, has counted packets of its peer (the statistics
    // follow the link by a moment) and plays them at about `level`
    let plays = |id: &str, level: u64| {
        let link = link_to(&status(), id);
        link["connection_state"] == "connected"
            && link["network"]["packets_received"].as_u64() > Some(0)
            && link["level"].as_u64().unwrap_or(0).abs_diff(level) <= 4
    };

    // Both links are up and each plays its own peer - the quiet one is not
    // played at the loud one's level, nor the other way round - and what is
    // played is the two of them together.
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        plays(&quiet_id, 14)
            && plays(&loud_id, 42)
            && status()["output_level"].as_u64().unwrap_or(0).abs_diff(45) <= 4
    })
    .unwrap_or_else(|_| {
        panic!(
            "the app does not play each peer at its own level and both together. The status is:\n{:#}\nThe log holds:\n{}",
            status(),
            app.log_text()
        )
    });

    // The session says whom the audio is linked to, and the screen says the
    // same of each participant.
    let session = app
        .invoke("session_get", serde_json::json!({}))
        .expect("the control channel should answer")
        .expect("the session should be read");
    let mut linked: Vec<&str> = session["streaming_peer_ids"]
        .as_array()
        .expect("the linked participants")
        .iter()
        .filter_map(|id| id.as_str())
        .collect();
    linked.sort_unstable();
    let mut both = [quiet_id.as_str(), loud_id.as_str()];
    both.sort_unstable();
    assert_eq!(linked, both);
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        let html = app.main_window_html().unwrap_or_default();
        html.matches("data-link=\"connected\"").count() == 2
    })
    .unwrap_or_else(|_| {
        panic!(
            "the screen does not show both participants connected:\n{}",
            app.main_window_html().unwrap_or_default()
        )
    });

    // The app sends its own audio to each of them.
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || quiet.heard() > 100 && loud.heard() > 100)
        .unwrap_or_else(|_| {
            panic!(
                "the app sent {} audio packets to one peer and {} to the other",
                quiet.heard(),
                loud.heard()
            )
        });
}

/// The bug this guards: a link opened from another app entered the room with
/// the microphone open, and the person, who was not looking at this app, was
/// heard by the room at once.
///
/// The app joins a room the way a link does (muted) with a peer in it. It
/// must send that peer no audio - at most the one silent frame the sender
/// starts with - while the link is up, and send it as soon as the person
/// unmutes.
#[test]
fn a_room_entered_by_a_link_is_entered_muted_and_sends_no_audio_until_unmuted() {
    let _guard = exclusive();
    let peer = common::Peer::bind();
    let server = FakeSignaling::start_with_residents_at(&[peer.resident("friend")]);
    let peer = PlayingPeer::start(peer, 750.0, 0.2);

    let app = App::launch_with_server_url(server.url()).expect("the app should launch");
    app.connection_screen()
        .wait_until_interactive(UI_TIMEOUT)
        .unwrap_or_else(|e| panic!("{}\nThe log holds:\n{}", e, app.log_text()));
    app.invoke(
        "session_join",
        serde_json::json!({ "code": "echo", "muted": true }),
    )
    .expect("the control channel should answer")
    .expect("joining the room should succeed");

    let status = || {
        app.invoke("streaming_status", serde_json::json!({}))
            .expect("the control channel should answer")
            .expect("the status should be read")
    };
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        let status = status();
        status["is_active"] == true && status["peers"][0]["connection_state"] == "connected"
    })
    .unwrap_or_else(|_| {
        panic!(
            "the link to the peer does not come up. The status is:\n{:#}\nThe log holds:\n{}",
            status(),
            app.log_text()
        )
    });

    assert_eq!(status()["is_muted"], true, "the session starts muted");
    std::thread::sleep(Duration::from_secs(2));
    assert!(
        peer.heard() <= 2,
        "the app sent {} audio packets while muted",
        peer.heard()
    );

    app.invoke("streaming_set_mute", serde_json::json!({ "muted": false }))
        .expect("the control channel should answer")
        .expect("unmuting should succeed");
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || peer.heard() > 100).unwrap_or_else(|_| {
        panic!(
            "the app sent {} audio packets after the person unmuted",
            peer.heard()
        )
    });
}

#[test]
fn deciding_the_buffer_for_one_peer_changes_the_delay_to_that_peer_alone_and_deciding_it_back_restores_it(
) {
    /// How far the peer that was not chosen may move on its own, in tenths of a
    /// ms: well under the 60 ms that was chosen for the other
    const OTHER_PEER_MAY_DRIFT_MS10: u64 = 250;
    let _guard = exclusive();
    let (chosen, other) = (common::Peer::bind(), common::Peer::bind());
    let server = FakeSignaling::start_with_residents_at(&[
        chosen.resident("chosen"),
        other.resident("other"),
    ]);
    let _chosen = PlayingPeer::start(chosen, 750.0, 0.2);
    let _other = PlayingPeer::start(other, 1500.0, 0.2);

    let app = App::launch_with_server_url(server.url()).expect("the app should launch");
    app.connection_screen()
        .wait_until_interactive(UI_TIMEOUT)
        .unwrap_or_else(|e| panic!("{}\nThe log holds:\n{}", e, app.log_text()));
    let session = app
        .invoke("session_join", serde_json::json!({ "code": "echo" }))
        .expect("the control channel should answer")
        .expect("joining the room should succeed");
    let id_of = |name: &str| -> String {
        session["room"]["participants"]
            .as_array()
            .expect("the participants")
            .iter()
            .find(|p| p["name"] == name)
            .unwrap_or_else(|| panic!("{name} is not in the room: {session}"))["id"]
            .as_str()
            .expect("an id")
            .to_string()
    };
    let (chosen_id, other_id) = (id_of("chosen"), id_of("other"));
    let status = || {
        app.invoke("streaming_status", serde_json::json!({}))
            .expect("the control channel should answer")
            .expect("the status should be read")
    };
    let link_to = |id: &str| -> serde_json::Value {
        status()["peers"]
            .as_array()
            .and_then(|peers| peers.iter().find(|p| p["peer_id"] == id).cloned())
            .unwrap_or(serde_json::Value::Null)
    };
    // (round trip ms, delay of the receive buffer in tenths of a ms)
    let reading = |id: &str| -> (f64, u64) {
        let link = link_to(id);
        (
            link["latency"]["roundtrip_total_ms"]
                .as_f64()
                .unwrap_or(f64::NAN),
            link["buffer"]["delay_ms10"].as_u64().unwrap_or(u64::MAX),
        )
    };
    let up = |id: &str| {
        let link = link_to(id);
        link["connection_state"] == "connected"
            && link["network"]["packets_received"].as_u64() > Some(0)
            && link["latency"]["roundtrip_total_ms"].is_number()
    };
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || up(&chosen_id) && up(&other_id))
        .unwrap_or_else(|_| panic!("the links do not come up. The status is:\n{:#}", status()));
    // The presets' own adaptation settles in the first seconds; what is measured
    // is what the chosen buffer does on top of a link at rest.
    std::thread::sleep(Duration::from_secs(12));

    // What the sound did: reads of an empty buffer and concealed frames, per peer
    let damage = || -> (u64, u64) {
        let timing = app
            .invoke("debug.audio_timing", serde_json::json!({}))
            .expect("the control channel should answer")
            .expect("the timing should be read");
        let sum = |kind: &str| -> u64 {
            timing["peers"]
                .as_array()
                .map(|peers| {
                    peers
                        .iter()
                        .map(|p| p["counts"][kind].as_u64().unwrap_or(0))
                        .sum()
                })
                .unwrap_or(0)
        };
        (sum("starved"), sum("concealed"))
    };
    let (chosen_before, other_before) = (reading(&chosen_id), reading(&other_id));
    let damage_before = damage();
    eprintln!("BUFFER before: chosen {chosen_before:?} other {other_before:?} starved/concealed {damage_before:?}");

    // 60 ms is far above what either preset holds at rest, so the change cannot
    // be mistaken for the round trip wobbling. A busy machine may have grown the
    // buffer already, so the round trip is held to the change actually made.
    let grows_by = (600.0 - chosen_before.1 as f64) / 10.0;
    app.invoke(
        "streaming_set_peer_buffer",
        serde_json::json!({ "peerId": chosen_id, "ms10": 600 }),
    )
    .expect("the control channel should answer")
    .expect("the buffer should be set");
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        let (rtt, delay) = reading(&chosen_id);
        delay.abs_diff(600) <= 30 && rtt > chosen_before.0 + grows_by - 10.0
    })
    .unwrap_or_else(|_| {
        panic!(
            "the chosen buffer does not show in the delay to that peer. The status is:\n{:#}",
            status()
        )
    });
    std::thread::sleep(Duration::from_secs(3));
    let (chosen_during, other_during) = (reading(&chosen_id), reading(&other_id));
    eprintln!(
        "BUFFER during: chosen {chosen_during:?} other {other_during:?} starved/concealed {:?}",
        damage()
    );
    // The preset's own adaptation of the peer that was not chosen may move it on
    // its own: its delay can grow up to about 107 ms when the frames arrive late,
    // as they do on a machine that is busy with other work. What it must not do
    // is follow what was chosen (60 ms), so the limit is well under that.
    assert!(
        other_during.1.abs_diff(other_before.1) <= OTHER_PEER_MAY_DRIFT_MS10,
        "the buffer of the peer that was not chosen moved from {} to {}",
        other_before.1,
        other_during.1
    );
    assert!(
        (other_during.0 - other_before.0).abs() <= 8.0,
        "the round trip to the peer that was not chosen moved from {} to {}",
        other_before.0,
        other_during.0
    );
    assert_eq!(
        link_to(&chosen_id)["buffer"]["own"]["mode"],
        "fixed",
        "the chosen buffer shows as chosen"
    );

    app.invoke(
        "streaming_set_peer_buffer",
        serde_json::json!({ "peerId": chosen_id, "ms10": null }),
    )
    .expect("the control channel should answer")
    .expect("the buffer should be given back to the preset");
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        let (rtt, delay) = reading(&chosen_id);
        delay <= chosen_before.1 + 40 && rtt < chosen_before.0 + 15.0
    })
    .unwrap_or_else(|_| {
        panic!(
            "the delay does not come back after the buffer is given back to the preset. The status is:\n{:#}",
            status()
        )
    });
    let (chosen_after, other_after) = (reading(&chosen_id), reading(&other_id));
    eprintln!(
        "BUFFER after: chosen {chosen_after:?} other {other_after:?} starved/concealed {:?}",
        damage()
    );
    assert!(
        other_after.1.abs_diff(other_before.1) <= OTHER_PEER_MAY_DRIFT_MS10,
        "the other peer's buffer is as it was"
    );
}

/// Reads how many peers the app takes in a room before it falls behind, on
/// the build and the machine the test runs on. It measures; it asserts
/// nothing, so it is ignored by default and run by hand:
///
/// ```text
/// JAMJAM_CAPACITY_PEERS=2,3,4,5,6,7,8,9 cargo test --features gui --test gui \
///     -- --ignored --nocapture --test-threads=1 how_many_peers_the_app_takes
/// ```
///
/// Each count is a fresh app with that many peers, each sending 750 packets a
/// second. After a warm-up, 10 seconds are read: the packets each link received
/// against those sent, the reads of an empty buffer (`starved`), the round trip
/// and the app's CPU time. A count is held when every link received all it was
/// sent and nothing was starved.
#[test]
#[ignore = "a measurement, run by hand"]
fn how_many_peers_the_app_takes() {
    let _guard = exclusive();
    let counts: Vec<usize> = std::env::var("JAMJAM_CAPACITY_PEERS")
        .unwrap_or_else(|_| "2,9".to_string())
        .split(',')
        .map(|n| n.trim().parse().expect("a peer count"))
        .collect();
    let warm_up: u64 = std::env::var("JAMJAM_CAPACITY_WARMUP_S")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(45);
    let read_cpu_ticks = |pid: u32| -> u64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // utime and stime are the 14th and 15th fields, counted after the `)` that closes the name
        let after_name = stat.rsplit_once(')').map(|(_, rest)| rest).unwrap_or("");
        let fields: Vec<&str> = after_name.split_whitespace().collect();
        let field = |i: usize| -> u64 { fields.get(i).and_then(|f| f.parse().ok()).unwrap_or(0) };
        field(11) + field(12)
    };
    let cpus = std::thread::available_parallelism().map_or(0, |n| n.get());
    eprintln!(
        "CAPACITY machine: {cpus} threads, build: {}",
        if cfg!(debug_assertions) {
            "debug test harness"
        } else {
            "release test harness"
        }
    );
    eprintln!("CAPACITY peers | received per link (min..max) of sent | starved | concealed | round trip ms (max) | app cpu % of one thread | load1");
    for count in counts {
        let names: Vec<String> = (1..=count).map(|i| format!("p{i}")).collect();
        let sockets: Vec<common::Peer> = names.iter().map(|_| common::Peer::bind()).collect();
        let residents: Vec<(&str, std::net::SocketAddr, String)> = names
            .iter()
            .zip(&sockets)
            .map(|(name, peer)| peer.resident(name))
            .collect();
        let server = FakeSignaling::start_with_residents_at(&residents);
        let _peers: Vec<PlayingPeer> = sockets
            .into_iter()
            .enumerate()
            .map(|(i, peer)| PlayingPeer::start(peer, 750.0 * (1 + i % 4) as f32, 0.1))
            .collect();
        let app = App::launch_with_server_url(server.url()).expect("the app should launch");
        app.connection_screen()
            .wait_until_interactive(UI_TIMEOUT)
            .unwrap_or_else(|e| panic!("{}\nThe log holds:\n{}", e, app.log_text()));
        app.invoke("session_join", serde_json::json!({ "code": "echo" }))
            .expect("the control channel should answer")
            .expect("joining the room should succeed");
        std::thread::sleep(Duration::from_secs(warm_up));

        let read = || {
            let status = app
                .invoke("streaming_status", serde_json::json!({}))
                .expect("the control channel should answer")
                .expect("the status should be read");
            let timing = app
                .invoke("debug.audio_timing", serde_json::json!({}))
                .expect("the control channel should answer")
                .expect("the timing should be read");
            (
                status,
                timing,
                read_cpu_ticks(app.process_id()),
                std::time::Instant::now(),
            )
        };
        let (status_a, timing_a, cpu_a, at_a) = read();
        std::thread::sleep(Duration::from_secs(10));
        let (status_b, timing_b, cpu_b, at_b) = read();

        let received = |status: &serde_json::Value| -> Vec<u64> {
            status["peers"]
                .as_array()
                .map(|peers| {
                    peers
                        .iter()
                        .map(|p| p["network"]["packets_received"].as_u64().unwrap_or(0))
                        .collect()
                })
                .unwrap_or_default()
        };
        let counted = |timing: &serde_json::Value, kind: &str| -> u64 {
            timing["peers"]
                .as_array()
                .map(|peers| {
                    peers
                        .iter()
                        .map(|p| p["counts"][kind].as_u64().unwrap_or(0))
                        .sum()
                })
                .unwrap_or(0)
        };
        let (before, after) = (received(&status_a), received(&status_b));
        let gained: Vec<u64> = after
            .iter()
            .zip(&before)
            .map(|(b, a)| b.saturating_sub(*a))
            .collect();
        let seconds = at_b.duration_since(at_a).as_secs_f64();
        let sent = (750.0 * seconds) as u64;
        let round_trip = status_b["peers"]
            .as_array()
            .map(|peers| {
                peers
                    .iter()
                    .filter_map(|p| p["latency"]["roundtrip_total_ms"].as_f64())
                    .fold(0.0, f64::max)
            })
            .unwrap_or(0.0);
        let load1 = std::fs::read_to_string("/proc/loadavg")
            .ok()
            .and_then(|s| s.split_whitespace().next().map(str::to_string))
            .unwrap_or_default();
        eprintln!(
            "CAPACITY {count} | {}..{} of {sent} ({} links) | {} | {} | {round_trip:.1} | {:.0} | {load1}",
            gained.iter().min().copied().unwrap_or(0),
            gained.iter().max().copied().unwrap_or(0),
            gained.len(),
            counted(&timing_b, "starved") - counted(&timing_a, "starved"),
            counted(&timing_b, "concealed") - counted(&timing_a, "concealed"),
            (cpu_b - cpu_a) as f64 / 100.0 / seconds * 100.0,
        );
    }
}

/// Every run of `a.b.c.d` digits in `text`.
fn ipv4_addresses(text: &str) -> Vec<String> {
    let bytes = text.as_bytes();
    let mut found = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_digit()
            || (i > 0 && (bytes[i - 1] == b'.' || bytes[i - 1].is_ascii_alphanumeric()))
        {
            i += 1;
            continue;
        }
        let mut j = i;
        let mut groups = 0;
        loop {
            let start = j;
            while j < bytes.len() && bytes[j].is_ascii_digit() && j - start < 3 {
                j += 1;
            }
            if j == start {
                break;
            }
            groups += 1;
            if groups == 4 || j >= bytes.len() || bytes[j] != b'.' {
                break;
            }
            j += 1;
        }
        if groups == 4 {
            found.push(text[i..j].to_string());
        }
        i = j.max(i + 1);
    }
    found
}

#[test]
fn text_with_ipv4_addresses_the_unmasked_ones_are_found() {
    assert_eq!(
        ipv4_addresses("Connected to 203.0.113.67:61711 and [192.168.1.x]:5 v0.1.0.2 1.2.3"),
        vec!["203.0.113.67".to_string()]
    );
}

/// A user who starts the app from a desktop launcher on Linux has its
/// standard output and standard error in the system journal. The diagnostic
/// log masks addresses; what the app prints to the console must not carry the
/// other end's address either. The app is put in a room with a peer on
/// loopback and everything it printed is searched.
#[test]
fn in_a_room_with_a_peer_the_apps_console_output_holds_no_ip_address() {
    let _guard = exclusive();
    let peer = common::Peer::bind();
    let peer_addr = peer.local_addr();
    let server = FakeSignaling::start_with_resident_at("echo", peer_addr, peer.link_key());
    let _peer = AnsweringPeer::start(peer);

    let app = App::launch_with_server_url(server.url()).expect("the app should launch");
    app.connection_screen()
        .wait_until_interactive(UI_TIMEOUT)
        .unwrap_or_else(|e| panic!("{}\nThe log holds:\n{}", e, app.log_text()));
    app.invoke("session_join", serde_json::json!({ "code": "echo" }))
        .expect("the control channel should answer")
        .expect("joining the room should succeed");

    // The app says how the link to the peer is doing once it is up, on the
    // console and not only in the file, so the search below has something to
    // look through.
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        app.console_text().contains("state: Connected")
    })
    .unwrap_or_else(|_| {
        panic!(
            "the app never reported streaming with the peer. The console holds:\n{}\nThe log holds:\n{}",
            app.console_text(),
            app.log_text()
        )
    });
    let console = app.console_text();
    let found = ipv4_addresses(&console);
    assert!(
        found.is_empty(),
        "the console holds IP addresses {:?}:\n{}",
        found,
        console
    );
}

/// The user finds the file from the settings window instead of hunting for the
/// OS-specific folder. The button is not clicked: that would open a real file
/// manager on the machine running the scenarios.
#[test]
fn the_diagnostics_tab_offers_to_open_the_log_folder() {
    let (_guard, app) = launch();

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Diagnostics).unwrap();

    let button = settings.diagnostics_tab().open_log_folder_button();
    button
        .wait_until_visible(UI_TIMEOUT)
        .expect("the diagnostics tab should offer the log folder");
    assert!(button.is_enabled().unwrap());
}

/// Nobody is asked about usage reporting: nothing pops up on the first launch,
/// and the setting is what the build starts with. This build is the beta
/// (`debug-remote`), which starts with it on.
#[test]
fn on_the_first_launch_usage_reporting_starts_on_in_the_beta_and_nothing_asks_about_it() {
    let (_guard, app) = launch();

    let main = app.main_window_html().unwrap();
    assert!(
        !main.contains("role=\"dialog\"") && !main.contains("role=\"alertdialog\""),
        "the first launch should not show a dialog:\n{}",
        main
    );

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Privacy).unwrap();
    let privacy = settings.privacy_tab();
    privacy
        .usage_reporting_switch()
        .wait_until_visible(UI_TIMEOUT)
        .expect("the privacy tab should offer the usage reporting switch");

    assert!(privacy.is_usage_reporting_on().unwrap());
    assert!(!settings.window_html().unwrap().contains("role=\"dialog\""));
}

/// A user whose saved settings keep it off stays off: nothing is collected and
/// the install ID does not exist until they turn it on.
#[test]
fn when_the_saved_setting_is_off_usage_reporting_stays_off_and_no_install_id_exists() {
    let (_guard, app) = launch_with_usage_reporting_off();

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Privacy).unwrap();
    let privacy = settings.privacy_tab();
    privacy
        .usage_reporting_switch()
        .wait_until_visible(UI_TIMEOUT)
        .expect("the privacy tab should offer the usage reporting switch");

    assert!(!privacy.is_usage_reporting_on().unwrap());
    assert!(
        !app.usage_state_dir().join("install_id").exists(),
        "no install ID should exist while usage reporting is off"
    );
}

/// The user turns it on, reads exactly what would be sent (with the install ID),
/// and turns it off again: the lines are gone, so is the ID.
#[test]
fn turning_usage_reporting_on_shows_what_is_sent_and_turning_it_off_discards_it() {
    let (_guard, app) = launch_with_usage_reporting_off();

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Privacy).unwrap();
    let privacy = settings.privacy_tab();
    privacy
        .usage_reporting_switch()
        .wait_until_visible(UI_TIMEOUT)
        .unwrap();

    privacy.usage_reporting_switch().click().unwrap();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        privacy.is_usage_reporting_on().unwrap_or(false)
    })
    .expect("the switch should turn on");
    let install_id_file = app.usage_state_dir().join("install_id");
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || install_id_file.exists())
        .expect("turning it on should create the install ID");
    let install_id = std::fs::read_to_string(&install_id_file).unwrap();

    // The launch report is recorded in the background, so read until it is there.
    let mut shown = String::new();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        privacy.show_usage_button().click().unwrap();
        shown = privacy.usage_preview().text().unwrap_or_default();
        shown.contains("\"event\":\"app_start\"")
    })
    .unwrap_or_else(|_| {
        panic!(
            "what is sent never showed the launch report. It shows: {}",
            shown
        )
    });
    assert!(
        shown.contains(install_id.trim()),
        "the lines should carry the install ID:\n{}",
        shown
    );
    assert!(
        !shown.contains("peer_name"),
        "peer_name must not be in what is sent:\n{}",
        shown
    );
    assert!(
        shown.contains("\"server_is_default\":true"),
        "the launch report should say the server is the built-in one:\n{}",
        shown
    );

    privacy.usage_reporting_switch().click().unwrap();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        !privacy.is_usage_reporting_on().unwrap_or(true)
    })
    .expect("the switch should turn off");
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        privacy.show_usage_button().click().unwrap();
        let text = privacy.usage_preview().text().unwrap_or_default();
        !text.contains("install_id") && !text.trim().is_empty()
    })
    .expect("after turning it off, nothing is left to show");
    assert!(
        !install_id_file.exists(),
        "turning it off should discard the install ID"
    );
}

/// Opens the settings window, turns usage reporting on and waits until the
/// launch report is what would be sent.
fn with_usage_reporting_on(app: &App) {
    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Privacy).unwrap();
    let privacy = settings.privacy_tab();
    privacy
        .usage_reporting_switch()
        .wait_until_visible(UI_TIMEOUT)
        .unwrap();
    privacy.usage_reporting_switch().click().unwrap();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        last_usage_line(app, "audio_env").is_some() && last_usage_line(app, "app_start").is_some()
    })
    .expect("turning reporting on should record the launch report");
}

/// The last line of one kind in what would be sent, read from the Privacy
/// tab (which it opens). What would be sent is the batch waiting, or the last
/// batch that went out, so a line that was sent earlier is no longer in it.
fn last_usage_line(app: &App, event: &str) -> Option<String> {
    let settings = app.settings_screen();
    settings.select_tab(SettingsTab::Privacy).unwrap();
    let privacy = settings.privacy_tab();
    privacy.show_usage_button().click().unwrap();
    let shown = privacy.usage_preview().text().unwrap_or_default();
    shown
        .lines()
        .rfind(|line| line.contains(&format!("\"event\":\"{event}\"")))
        .map(str::to_string)
}

/// The line's `seq`, which is new for every line the app records.
fn seq_of(line: &str) -> u64 {
    let json: serde_json::Value = serde_json::from_str(line).unwrap();
    json["seq"].as_u64().unwrap()
}

/// Changing a setting while reporting is on sends the settings again, once,
/// not once per save the app made.
#[test]
fn changing_a_setting_while_usage_reporting_is_on_reports_the_new_settings_once() {
    let (_guard, app) = launch_with_usage_reporting_off();
    with_usage_reporting_on(&app);

    let settings = app.settings_screen();
    settings.select_tab(SettingsTab::General).unwrap();
    settings
        .general_tab()
        .language_select()
        .select_value("ja")
        .unwrap();

    let mut reported = None;
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        reported = last_usage_line(&app, "app_start");
        reported
            .as_deref()
            .is_some_and(|line| line.contains("\"language\":\"ja\""))
    })
    .unwrap_or_else(|_| panic!("the new language never showed in what is sent: {reported:?}"));
    let reported = reported.unwrap();

    // Anything else the app saved after the change would have been sent by
    // now, as a newer line.
    std::thread::sleep(Duration::from_secs(4));
    let later = last_usage_line(&app, "app_start").unwrap();
    assert_eq!(
        seq_of(&later),
        seq_of(&reported),
        "the change should have been reported once: {reported}\nthen {later}"
    );
}

/// Choosing another audio device while reporting is on sends the devices
/// again, once. Needs two input devices, like the scenario that switches them.
#[test]
fn choosing_another_input_device_while_usage_reporting_is_on_reports_the_devices() {
    let (_guard, app) = launch_with_usage_reporting_off();
    with_usage_reporting_on(&app);

    let settings = app.settings_screen();
    settings.select_tab(SettingsTab::Devices).unwrap();
    let devices = settings.devices_tab();
    let values = devices.input_device_select().option_values().unwrap();
    let initial = devices.input_device_select().value().unwrap();
    let other = values
        .iter()
        .find(|v| !v.is_empty() && **v != initial)
        .unwrap_or_else(|| {
            panic!(
                "this scenario needs two input devices; the machine offers {:?}",
                devices.input_device_select().option_labels().unwrap()
            )
        });
    // Sending the device the panel picked on its own may still be under way.
    std::thread::sleep(Duration::from_secs(4));
    let before = last_usage_line(&app, "audio_env").map(|line| seq_of(&line));
    settings.select_tab(SettingsTab::Devices).unwrap();
    devices.input_device_select().select_value(other).unwrap();

    let mut reported = None;
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        reported = last_usage_line(&app, "audio_env");
        reported
            .as_deref()
            .is_some_and(|line| Some(seq_of(line)) != before && line.contains("\"input\":{"))
    })
    .unwrap_or_else(|_| {
        panic!("choosing {other:?} never reported the devices: {reported:?} (before: {before:?})")
    });
    let reported = reported.unwrap();

    std::thread::sleep(Duration::from_secs(4));
    let later = last_usage_line(&app, "audio_env").unwrap();
    assert_eq!(
        seq_of(&later),
        seq_of(&reported),
        "the change should have been reported once: {reported}\nthen {later}"
    );
}

/// The settings window is a second webview of the same app. It once mounted
/// the connection screen for a frame before switching to the settings, and
/// that screen connects to the signaling server as soon as it mounts, so every
/// opening of the settings opened a second connection. The log showed it: a
/// `[settings] [session]` line and a second `Signaling connect`.
#[test]
fn opening_the_settings_window_does_not_connect_to_the_signaling_server_again() {
    let (_guard, app) = launch();
    let connects = |log: &str| log.matches("Signaling connect: ").count();
    assert_eq!(connects(&app.log_text()), 1, "the start-up connection");

    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Devices).unwrap();
    // The settings window has started up once it has listed the devices.
    let log = wait_for_log(&app, |log| log.contains("[settings] invoke settings_get"));

    assert!(
        !log.contains("[settings] [session]"),
        "the settings window showed the connection screen:\n{}",
        log
    );
    assert_eq!(connects(&log), 1, "the settings window connected:\n{}", log);
}

// ---------------------------------------------------------------------------
// Audio device selection
// ---------------------------------------------------------------------------
//
// These need real audio devices but no loopback driver: the machine's own
// input/output devices are enough to prove that the app enumerates them and
// that choosing one takes effect. What they cannot prove is that the chosen
// device's *signal* reaches the meter - that is what a loopback driver would
// add.

/// Opens settings on the Devices tab, once its dropdowns have their devices.
///
/// The tab lists the devices after it opens and selects the default one when
/// none is saved, so reading a dropdown straight away sees it empty or
/// disabled. On a machine with no input device the value stays empty, so the
/// wait is bounded and the scenario carries on.
fn devices_tab(app: &App) -> jamjam_e2e_tests::pom::screens::DevicesTab<'_> {
    app.connection_screen().settings_button().click().unwrap();
    let settings = app.settings_screen();
    settings.wait_until_open(UI_TIMEOUT).unwrap();
    settings.select_tab(SettingsTab::Devices).unwrap();
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        settings.selected_tab().unwrap_or(None) == Some(SettingsTab::Devices)
    })
    .expect("the Devices tab should become selected");
    let devices = app.settings_screen().devices_tab();
    let _ = jamjam_e2e_tests::pom::wait_until(DEVICE_LIST_SETTLE, || {
        devices
            .input_device_select()
            .value()
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    });
    devices
}

/// How long the Devices tab may take to list the devices and pick the default.
const DEVICE_LIST_SETTLE: Duration = Duration::from_secs(3);

/// The app offers the machine's real devices, not an empty list.
#[test]
fn the_devices_tab_lists_the_machines_audio_devices() {
    let (_guard, app) = launch();
    let devices = devices_tab(&app);

    let inputs = devices.input_device_select().option_labels().unwrap();
    let outputs = devices.output_device_select().option_labels().unwrap();

    assert!(
        !inputs.is_empty(),
        "the input device list should not be empty on a machine with a microphone"
    );
    assert!(
        !outputs.is_empty(),
        "the output device list should not be empty on a machine with speakers"
    );
    assert!(
        inputs.iter().all(|label| !label.trim().is_empty()),
        "every device should be named for the user, got {:?}",
        inputs
    );
}

/// Choosing a different input device takes effect, which is the part of
/// device switching that lives in our code rather than the OS's.
#[test]
fn choosing_a_different_input_device_takes_effect() {
    let (_guard, app) = launch();
    let devices = devices_tab(&app);

    let values = devices.input_device_select().option_values().unwrap();
    if values.len() < 2 {
        // Reported rather than silently skipped: on a one-microphone machine
        // this scenario cannot distinguish "switching works" from "switching
        // is a no-op", and pretending otherwise would be a hollow pass.
        panic!(
            "this scenario needs at least two input devices; the machine offers {:?}. \
             Attach or enable a second input (any USB mic or loopback driver will do).",
            devices.input_device_select().option_labels().unwrap()
        );
    }

    let initial = devices.input_device_select().value().unwrap();
    let other = values
        .iter()
        .find(|v| **v != initial)
        .expect("a value other than the current one");

    devices.input_device_select().select_value(other).unwrap();

    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        devices.input_device_select().value().as_deref() == Ok(other.as_str())
    })
    .unwrap_or_else(|_| {
        panic!(
            "the dropdown should hold {:?} after choosing it, still shows {:?}",
            other,
            devices.input_device_select().value()
        )
    });

    assert_eq!(
        devices.input_device_select().value().unwrap(),
        *other,
        "the chosen input device should be the selected one"
    );
}

/// A device the app does not offer must be refused rather than silently
/// leaving the old selection - otherwise a test could "switch" to a device
/// that does not exist and still pass.
#[test]
fn choosing_a_device_that_is_not_offered_fails() {
    let (_guard, app) = launch();
    let devices = devices_tab(&app);

    let before = devices.input_device_select().value().unwrap();
    let result = devices.input_device_select().select_value("no-such-device");

    assert!(
        result.is_err(),
        "choosing an unavailable device should fail, not silently no-op"
    );
    assert_eq!(
        devices.input_device_select().value().unwrap(),
        before,
        "a refused choice must leave the selection untouched"
    );
}

/// The "Select device" placeholder is shown but is not a device. It once
/// counted as a second choice, so on a machine with one microphone
/// `choosing_a_different_input_device_takes_effect` "switched" to it and
/// passed without switching anything.
#[test]
fn the_select_device_placeholder_cannot_be_chosen() {
    let (_guard, app) = launch();
    let devices = devices_tab(&app);
    let before = devices.input_device_select().value().unwrap();

    assert!(
        !devices
            .input_device_select()
            .option_values()
            .unwrap()
            .contains(&String::new()),
        "the placeholder should not be offered as a choice"
    );
    assert!(
        devices.input_device_select().select_value("").is_err(),
        "choosing the placeholder should fail like any value that is not a device"
    );
    assert_eq!(devices.input_device_select().value().unwrap(), before);
}

// ---------------------------------------------------------------------------
// Calling the app's commands
// ---------------------------------------------------------------------------
//
// Every feature is reachable as a command, the same way the UI reaches it.
// A scenario uses that to set the app up quickly or to reach what no page
// object covers; a peer helping with the settings uses a few of the same
// commands.

/// A change made without touching the settings window - here through the
/// control channel, as a helping peer's would arrive - shows in the window
/// while it stays open.
#[test]
fn a_setting_changed_by_command_shows_in_the_open_settings_window() {
    let (_guard, app) = launch();
    let devices = devices_tab(&app);
    let before = devices.buffer_size_select().value().unwrap();
    let wanted = if before == "128" { "64" } else { "128" };

    let settings = app
        .change_audio_setting(serde_json::json!({
            "setting": "buffer_size",
            "samples": wanted.parse::<u32>().unwrap(),
        }))
        .unwrap()
        .expect("an offered buffer size should be accepted");

    assert_eq!(settings["buffer_size"].to_string(), wanted);
    jamjam_e2e_tests::pom::wait_until(UI_TIMEOUT, || {
        devices.buffer_size_select().value().as_deref() == Ok(wanted)
    })
    .unwrap_or_else(|_| {
        panic!(
            "the open settings window should show {} samples, still shows {:?}",
            wanted,
            devices.buffer_size_select().value()
        )
    });
    assert_eq!(
        app.audio_settings().unwrap()["buffer_size"].to_string(),
        wanted
    );
}

/// A change the app refuses comes back as the app's answer and leaves the
/// settings as they were.
#[test]
fn a_refused_setting_change_comes_back_as_the_apps_answer_and_changes_nothing() {
    let (_guard, app) = launch();
    let before = app.audio_settings().unwrap()["buffer_size"].clone();

    let answer = app
        .change_audio_setting(serde_json::json!({ "setting": "buffer_size", "samples": 8 }))
        .unwrap();

    let error = answer.expect_err("8 samples is not a size the app offers");
    assert!(error.contains("Invalid buffer size"), "{}", error);
    assert_eq!(app.audio_settings().unwrap()["buffer_size"], before);
}

/// PipeWire's period is at least 64 frames, so a buffer of 32 only reaches the
/// receiver in lumps of 64. The running app does not offer it on Linux, and
/// refuses it from a command too.
#[cfg(target_os = "linux")]
#[test]
fn on_linux_the_running_app_offers_no_buffer_size_under_64() {
    let (_guard, app) = launch();

    assert_eq!(
        app.audio_settings().unwrap()["buffer_sizes"],
        serde_json::json!([64, 128, 256])
    );
    let error = app
        .change_audio_setting(serde_json::json!({ "setting": "buffer_size", "samples": 32 }))
        .unwrap()
        .expect_err("32 samples is not offered on Linux");
    assert!(error.contains("Invalid buffer size"), "{}", error);
}

/// Any command the app registers is callable, not only those a page object
/// wraps; a name the app does not have is an error, not a silent nothing. The
/// permission table that decides this is the one every other portal uses,
/// so an unlisted command is refused before anything runs.
#[test]
fn any_command_the_app_registers_can_be_called_and_an_unknown_one_is_refused() {
    let (_guard, app) = launch();

    let name = app
        .invoke("config_get_peer_name", serde_json::json!({}))
        .unwrap()
        .expect("config_get_peer_name should answer");
    assert!(
        name.as_str().is_some_and(|n| !n.is_empty()),
        "the display name should come back as text, got {}",
        name
    );

    let unknown = app
        .invoke("no_such_command", serde_json::json!({}))
        .unwrap();
    assert!(
        unknown.is_err(),
        "an unknown command should be refused, got {:?}",
        unknown
    );
}

/// A driver that has stopped answering (macOS's `coreaudiod`, an interface's
/// driver) hangs every call that lists or opens a device. The settings must not
/// wait for it: each read and change answers within the limit on a listing,
/// not once per listing that hangs.
#[test]
fn when_the_audio_driver_hangs_the_settings_still_answer_within_seconds() {
    let (_guard, app) = launch();
    let devices_before = app.audio_settings().unwrap()["input_devices"].clone();
    for call in ["list_inputs", "list_outputs", "open_input", "open_output"] {
        app.invoke(
            "debug.device_hang",
            serde_json::json!({ "call": call, "seconds": 60 }),
        )
        .unwrap()
        .unwrap_or_else(|e| panic!("debug.device_hang {} should answer: {}", call, e));
    }
    let started = std::time::Instant::now();

    let read = app.audio_settings().unwrap();
    let changed = app
        .change_audio_setting(serde_json::json!({ "setting": "buffer_size", "samples": 128 }))
        .unwrap();
    let read_again = app.audio_settings().unwrap();

    for call in ["list_inputs", "list_outputs", "open_input", "open_output"] {
        let _ = app.invoke(
            "debug.device_hang",
            serde_json::json!({ "call": call, "seconds": 0 }),
        );
    }
    assert_eq!(
        read["input_devices"], devices_before,
        "the devices shown while the driver hangs are the ones last listed"
    );
    assert_eq!(changed.unwrap()["buffer_size"], 128);
    assert_eq!(read_again["buffer_size"], 128);
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "three settings calls took {:?} against a driver that hangs for 60 s",
        started.elapsed()
    );
}

// ---------------------------------------------------------------------------
// Remote debugging through the relay
// ---------------------------------------------------------------------------
//
// The app is built with `debug-remote` as well as `e2e-control`. The relay is
// a stand-in on loopback that plays the operator; how the real server pairs and
// authenticates is that server's own tests.

/// How long the app may take to ask about enrollment and connect. It asks as
/// soon as it starts, so this is process start-up, not a timer.
const RELAY_CONNECT: Duration = Duration::from_secs(30);

/// Launches an app whose server says it is enrolled, and returns the
/// operator's end of the relay connection it opens.
fn launch_enrolled() -> (MutexGuard<'static, ()>, FakeRelay, App, Target) {
    let guard = exclusive();
    let relay = FakeRelay::start(true).expect("the fake relay should start");
    let app = App::launch_with_server_url(&relay.server_url())
        .expect("app should launch with the e2e-control feature");
    // The screen has to be up before a call reaches it; the relay connection
    // is independent of it.
    app.connection_screen()
        .wait_until_interactive(LAUNCH_SETTLE)
        .expect("connection screen should settle into an operable state");
    let target = relay
        .wait_for_target(RELAY_CONNECT)
        .expect("an enrolled app should open the relay connection");
    (guard, relay, app, target)
}

/// An enrolled app connects by itself, proves which device it is, and speaks
/// first: what it is and which methods this portal may call.
#[test]
fn an_enrolled_app_opens_the_relay_and_says_who_it_is() {
    let (_guard, relay, _app, target) = launch_enrolled();

    let hello = target.recv(Duration::from_secs(10)).unwrap();

    assert_eq!(hello["hello"]["protocol"], "jamjam-rpc/1");
    assert_eq!(hello["hello"]["portal"], "debug");
    assert_eq!(hello["hello"]["build"], "beta");
    let methods: Vec<&str> = hello["hello"]["methods"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.as_str())
        .collect();
    for expected in ["debug.info", "debug.logs", "ui.query", "settings_change"] {
        assert!(
            methods.contains(&expected),
            "{} is not offered: {:?}",
            expected,
            methods
        );
    }
    assert_eq!(
        relay.device_ids().first().map(String::len),
        Some(26),
        "the app should present its 26-character device id on the handshake"
    );
}

/// An installation the server does not know opens nothing: enrolling is the
/// server's decision, and the app only asks.
#[test]
fn an_app_that_is_not_enrolled_never_opens_the_relay() {
    let _guard = exclusive();
    let relay = FakeRelay::start(false).expect("the fake relay should start");
    let _app = App::launch_with_server_url(&relay.server_url())
        .expect("app should launch with the e2e-control feature");

    jamjam_e2e_tests::pom::wait_until(RELAY_CONNECT, || relay.enrollment_requests() >= 1)
        .expect("the app should ask whether it is enrolled");
    std::thread::sleep(Duration::from_secs(3));

    assert_eq!(relay.connections(), 0, "a relay connection was opened");
}

/// After the relay drops the connection the app opens a new one by itself.
#[test]
fn an_app_reopens_the_relay_connection_after_it_drops() {
    let (_guard, relay, _app, target) = launch_enrolled();

    target.hang_up();

    relay
        .wait_for_target(RELAY_CONNECT)
        .expect("the app should reconnect after the relay hung up");
    assert!(relay.connections() >= 2);
}

/// The operator learns what the app is: version, build, OS, devices and the
/// audio settings in effect, and where it logs.
#[test]
fn the_operator_reads_what_the_app_is() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    let info = target
        .call(1, "debug.info", serde_json::json!({}))
        .unwrap()
        .expect("debug.info should answer");

    assert!(info["app_version"].as_str().is_some_and(|v| !v.is_empty()));
    assert_eq!(info["build"], "e2e");
    assert!(info["os"].as_str().is_some_and(|v| !v.is_empty()));
    assert!(info["audio"]["buffer_size"].is_number(), "{}", info);
    assert!(info["log_file"]
        .as_str()
        .is_some_and(|p| p.ends_with("jamuru.log")));
    assert_eq!(info["device_id"].as_str().map(str::len), Some(26));
}

/// The operator measures what the app costs the machine over a stretch of
/// time: the process's CPU and memory, and how long the audio callbacks and
/// the streaming loop took. With no call running the audio counts are zero,
/// but the process is measured.
#[test]
fn the_operator_measures_what_the_app_costs_the_machine() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    let info = target
        .call(1, "debug.info", serde_json::json!({}))
        .unwrap()
        .expect("debug.info should answer");
    let perf = target
        .call(2, "debug.perf", serde_json::json!({ "seconds": 1 }))
        .unwrap()
        .expect("debug.perf should answer");

    assert!(
        info["cpu_threads"].as_u64().is_some_and(|n| n >= 1),
        "{}",
        info
    );
    assert_eq!(perf["seconds"], 1.0);
    assert!(
        perf["process"]["memory_mb"]
            .as_f64()
            .is_some_and(|m| m > 1.0),
        "{}",
        perf
    );
    assert!(
        perf["process"]["cpu_cores"]
            .as_u64()
            .is_some_and(|n| n >= 1),
        "{}",
        perf
    );
    for pass in ["input_callback", "output_callback", "receive_loop"] {
        assert!(
            perf["audio"][pass]["count"].is_number(),
            "{}: {}",
            pass,
            perf
        );
        assert!(
            perf["audio"][pass]["max_us"].is_number(),
            "{}: {}",
            pass,
            perf
        );
    }
    assert_eq!(perf["audio"]["input_xruns"], 0);
    assert_eq!(perf["audio"]["output_xruns"], 0);
}

/// A window shorter than a second, or longer than a minute, is refused.
#[test]
fn the_operator_is_refused_a_perf_window_that_is_too_short_or_too_long() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    for (id, seconds) in [(1, 0.2), (2, 61.0)] {
        let answer = target
            .call(id, "debug.perf", serde_json::json!({ "seconds": seconds }))
            .unwrap();
        assert!(
            answer.is_err(),
            "{} seconds was accepted: {:?}",
            seconds,
            answer
        );
    }
}

/// The operator reads the app's log, and can follow it from where the last
/// read ended.
#[test]
fn the_operator_reads_the_log_and_follows_it() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    let tail = target
        .call(1, "debug.logs", serde_json::json!({}))
        .unwrap()
        .expect("debug.logs should answer");
    assert!(
        tail["text"]
            .as_str()
            .unwrap()
            .contains("Remote debugging: connected to the relay"),
        "the log should say the relay connected: {}",
        tail["text"]
    );

    let next = tail["next_offset"].as_u64().unwrap();
    let more = target
        .call(2, "debug.logs", serde_json::json!({ "offset": next }))
        .unwrap()
        .unwrap();
    assert_eq!(more["offset"].as_u64(), Some(next));
    assert!(more["next_offset"].as_u64().unwrap() >= next);

    let few = target
        .call(
            3,
            "debug.logs",
            serde_json::json!({ "offset": 0, "bytes": 10 }),
        )
        .unwrap()
        .unwrap();
    assert!(few["text"].as_str().unwrap().len() <= 10);
}

/// The crash record and the panics the log holds come back in a fixed shape,
/// empty when nothing crashed.
#[test]
fn the_operator_asks_for_crashes_and_gets_none_from_a_healthy_app() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    let crashes = target
        .call(1, "debug.crashes", serde_json::json!({}))
        .unwrap()
        .expect("debug.crashes should answer");

    assert!(crashes["record"].is_null());
    assert_eq!(crashes["panics_in_log"], serde_json::json!([]));
}

/// The operator sees and drives the screen the way the E2E channel does.
#[test]
fn the_operator_looks_at_the_screen_through_ui_methods() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    let windows = target
        .call(1, "ui.windows", serde_json::json!({}))
        .unwrap()
        .unwrap();
    assert_eq!(windows, serde_json::json!(["main"]));

    let body = target
        .call(2, "ui.query", serde_json::json!({ "selector": "body" }))
        .unwrap()
        .unwrap();
    assert_eq!(body["exists"], true);
    assert_eq!(body["visible"], true);

    let missing = target
        .call(
            3,
            "ui.click",
            serde_json::json!({ "selector": "#nothing-here" }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(missing["performed"], false);

    let scrolled = target
        .call(4, "ui.scroll", serde_json::json!({ "selector": "body" }))
        .unwrap()
        .unwrap();
    assert_eq!(scrolled["performed"], true);
    assert!(scrolled["in_view"].is_boolean());

    let nothing_to_scroll_to = target
        .call(
            5,
            "ui.scroll",
            serde_json::json!({ "selector": "#nothing-here" }),
        )
        .unwrap()
        .unwrap();
    assert_eq!(nothing_to_scroll_to["performed"], false);
    assert_eq!(nothing_to_scroll_to["in_view"], false);
}

/// An app command called over the relay does what the same call from the screen
/// does: the change is saved and the settings in effect are the new ones.
#[test]
fn the_operator_changes_a_setting_the_way_the_screen_does() {
    let (_guard, _relay, app, target) = launch_enrolled();
    let before = app.audio_settings().unwrap()["buffer_size"]
        .as_u64()
        .unwrap();
    let wanted = if before == 128 { 64 } else { 128 };

    let answer = target
        .call(
            1,
            "settings_change",
            serde_json::json!({ "change": { "setting": "buffer_size", "samples": wanted } }),
        )
        .unwrap()
        .expect("settings_change should be accepted");

    assert_eq!(answer["buffer_size"], wanted);
    assert_eq!(app.audio_settings().unwrap()["buffer_size"], wanted);
}

/// A method the table does not list is refused over the relay, with a
/// code the operator can act on, and nothing runs.
#[test]
fn a_method_that_is_not_listed_is_refused_over_the_relay() {
    let (_guard, _relay, _app, target) = launch_enrolled();

    let refused = target
        .call(1, "no_such_command", serde_json::json!({}))
        .unwrap()
        .expect_err("an unlisted method should be refused");

    assert!(refused.contains("unknown_method"), "{}", refused);
}

// ---------------------------------------------------------------------------
// Real audio through the loopback device
// ---------------------------------------------------------------------------
//
// These need a loopback audio driver (macOS: BlackHole, Windows: VB-Cable,
// Linux: a PipeWire null sink). Without it they fail with the install command
// rather than passing vacuously - a meter test that cannot control the input
// would assert nothing.
//
// They are audible: the app plays received audio through the real output
// device, so a tone sounds briefly while they run. Amplitude is kept low.

/// Amplitude of every tone. Well below full scale because the app plays
/// received audio through the real output device, so this is audible.
const TONE_AMPLITUDE: f32 = 0.3;

/// One frequency per scenario, spaced far enough apart to beat rather than
/// cancel: the loopback device keeps what earlier scenarios played into it and
/// mixes the new tone with it, and two sines at the same frequency can sum to
/// nothing (see `pom::loopback_audio`).
const FIXTURE_HZ: f32 = 440.0;

/// How long to watch the loopback input for. Long enough to span several beat
/// periods against leftover audio, so a constructive moment is always caught.
const MEASURE: Duration = Duration::from_millis(500);

/// Establishes that the fixture works before any assertion about the app.
/// If a tone played into the loopback device does not come back on its input,
/// nothing downstream would mean anything.
///
/// Phrased as a rise over whatever the device already holds, because it cannot
/// be returned to silence - the module doc records the measurements.
#[test]
fn the_loopback_device_returns_what_is_played_into_it() {
    let _guard = exclusive();
    loopback_audio::require_device().expect("loopback device");

    let floor = loopback_audio::measure_input_peak(MEASURE).unwrap();

    let _tone = loopback_audio::play_tone(FIXTURE_HZ, TONE_AMPLITUDE).unwrap();
    let observed = loopback_audio::measure_input_peak(MEASURE).unwrap();

    assert!(
        observed >= floor + TONE_AMPLITUDE * 0.5,
        "a tone at {:.2} should raise the input level well above the {:.3} \
         already in the device, saw {:.3}",
        TONE_AMPLITUDE,
        floor,
        observed
    );
}

/// The 8-channel fixture keeps channels apart: a tone put on one channel comes
/// back on that channel and on no other. This is what lets a scenario ask
/// "which channel did the app read or write?" and trust the answer. Checked
/// before any assertion about the app, like [`the_loopback_device_returns_what_is_played_into_it`].
///
/// The Linux devices hold no history (BlackHole on macOS does, see the module
/// doc of `loopback_audio`), so this asserts levels rather than a rise.
#[test]
fn the_8ch_loopback_device_returns_each_channel_where_it_was_played() {
    let _guard = exclusive();
    loopback_audio::require_device_8ch().expect("8ch loopback device");

    for channel in [1u16, 2, 5, 6, 8] {
        let peaks = loopback_audio::measure_tone_on_channel_8ch(
            channel,
            FIXTURE_HZ,
            TONE_AMPLITUDE,
            MEASURE,
        )
        .unwrap();

        for (index, peak) in peaks.iter().enumerate() {
            if index + 1 == channel as usize {
                assert!(
                    *peak >= TONE_AMPLITUDE * 0.5,
                    "a tone on channel {} should come back on channel {}, but the peaks are {:?}",
                    channel,
                    channel,
                    peaks
                );
            } else {
                assert!(
                    *peak <= TONE_AMPLITUDE * 0.1,
                    "a tone on channel {} leaked into channel {}: peaks are {:?}",
                    channel,
                    index + 1,
                    peaks
                );
            }
        }
    }
}

/// An invite link opened while the app runs starts the program again. The
/// second copy has to hand the link to the first and end, or the two share one
/// config file and each joins rooms with its own idea of the settings.
#[test]
fn a_second_copy_started_while_the_app_runs_ends_and_leaves_the_first_running() {
    let _guard = exclusive();
    let mut copies =
        TwoCopies::launch(&["jamuru://join/ABCDEFGHJ"]).expect("the two copies should start");

    assert!(
        copies.second_ended_within(Duration::from_secs(15)),
        "the second copy should have ended"
    );
    assert!(
        copies.first_is_running(),
        "the first copy should still be running"
    );
}
