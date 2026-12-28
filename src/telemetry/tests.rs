use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::*;
use crate::config::{config_dir, AppConfig};
use crate::network::{AddressCandidate, CandidateOrigin, LinkFacts, LinkSnapshot, UpnpResult};
use std::net::SocketAddr;

// -- helpers ------------------------------------------------------------

/// Takes every batch and says whether the "server" accepted it.
struct RecordingTransport {
    sent: Mutex<Vec<String>>,
    accept: AtomicBool,
}

impl RecordingTransport {
    fn new(accept: bool) -> Arc<Self> {
        Arc::new(Self {
            sent: Mutex::new(Vec::new()),
            accept: AtomicBool::new(accept),
        })
    }

    fn batches(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
}

impl Transport for RecordingTransport {
    fn send(&self, body: Vec<u8>) -> Delivery<'_> {
        Box::pin(async move {
            self.sent
                .lock()
                .unwrap()
                .push(String::from_utf8(body).unwrap());
            self.accept.load(Ordering::SeqCst)
        })
    }
}

fn reporter(dir: &Path, enabled: bool) -> (UsageReporter, Arc<RecordingTransport>) {
    let transport = RecordingTransport::new(true);
    let reporter = UsageReporter::new(Some(dir.to_path_buf()), "0.1.2", transport.clone(), enabled);
    (reporter, transport)
}

fn lines(ndjson: &str) -> Vec<Value> {
    ndjson
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

fn schema() -> jsonschema::Validator {
    jsonschema::validator_for(&serde_json::from_str(SCHEMA_JSON).unwrap()).unwrap()
}

fn assert_valid(line: &Value) {
    if let Err(e) = schema().validate(line) {
        panic!("{line} does not satisfy schema.json: {e}");
    }
}

fn is_valid(line: &Value) -> bool {
    schema().is_valid(line)
}

fn device(name: &str) -> Device {
    Device {
        name: name.to_string(),
        kind: DeviceKind::Usb,
        channels: 2,
        sample_rates: vec![44100, 48000, 96000],
        min_buffer_frames: Some(32),
        is_default: true,
    }
}

fn app_start() -> EventBody {
    EventBody::AppStart(AppStart {
        os_version: Some("14.6".into()),
        cpu_cores: Some(8),
        ram_gb: Some(16),
        webview_version: Some("128".into()),
        language: Some("ja".into()),
        audio_host: Some(AudioHost::Coreaudio),
        server_is_default: Some(true),
        settings: settings::settings_for_report(&AppConfig::default()),
    })
}

/// A session end whose link came up on `route` and that offered two of its own
/// addresses and a public one.
fn session_end_with_link_and_addresses() -> SessionEnd {
    let facts = LinkFacts::new();
    facts.link_up(
        "203.0.113.7:5000".parse().unwrap(),
        true,
        Instant::now() - Duration::from_millis(120),
    );
    facts.audio_received();
    let mut tally = SessionTally::new();
    tally.set_link(facts.snapshot());
    tally.set_local_candidates(&[
        AddressCandidate::host("192.168.1.20:41000".parse().unwrap()),
        AddressCandidate::host("10.0.0.5:41000".parse().unwrap()),
        AddressCandidate::server_reflexive("198.51.100.9:52000".parse().unwrap()),
    ]);
    tally.finish(EndReason::Left)
}

fn audio_env() -> EventBody {
    EventBody::AudioEnv(AudioEnv {
        input: Some(device("Scarlett 2i2 USB")),
        output: None,
        input_id: None,
        output_id: None,
    })
}

#[tokio::test]
async fn when_usage_reporting_is_off_nothing_is_collected_or_sent() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), false);

    reporter.record(app_start());
    reporter.record_error(Component::Signaling, ErrorCode::Timeout);
    reporter.begin_session(SessionMode::Create);
    reporter.end_session(EndReason::Left);
    reporter.flush().await;

    assert!(!reporter.is_enabled());
    assert_eq!(reporter.pending_count(), 0);
    assert_eq!(reporter.preview_ndjson(), "");
    assert!(transport.batches().is_empty(), "something was sent");
}

#[test]
fn when_usage_reporting_is_off_no_install_id_is_made() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), false);
    reporter.record(app_start());

    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn when_the_user_config_defaults_are_used_usage_reporting_follows_the_build() {
    // A beta build starts with it on, a release build with it off.
    let on_in_this_build = cfg!(feature = "usage-reporting-default-on");
    assert_eq!(AppConfig::default().usage_reporting_on(), on_in_this_build);

    // A settings file from before the setting existed.
    let config: AppConfig = toml::from_str("buffer_size = 128").unwrap();
    assert_eq!(config.usage_reporting_on(), on_in_this_build);
}

#[test]
fn when_the_user_chose_usage_reporting_the_saved_choice_wins_in_every_build() {
    let off: AppConfig = toml::from_str("usage_reporting = false").unwrap();
    assert!(!off.usage_reporting_on());

    let on: AppConfig = toml::from_str("usage_reporting = true").unwrap();
    assert!(on.usage_reporting_on());
}

#[test]
fn when_the_user_never_chose_usage_reporting_saving_the_settings_does_not_write_it() {
    let config = AppConfig {
        terms_version: Some(1),
        ..AppConfig::default()
    };

    let saved = toml::to_string(&config).unwrap();

    assert!(!saved.contains("usage_reporting"), "{saved}");
}

#[test]
fn when_the_user_never_chose_usage_reporting_what_is_read_out_carries_the_value_in_effect() {
    let config = AppConfig::default();

    let resolved = config.clone().with_usage_reporting_resolved();

    assert_eq!(resolved.usage_reporting, Some(config.usage_reporting_on()));
}

#[test]
fn when_the_settings_file_is_damaged_usage_reporting_stays_off() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, "usage_reporting = false\npreset = [").unwrap();

    let loaded = crate::config::load_config_or_set_aside_from(&path).unwrap();

    assert!(!loaded.config.usage_reporting_on());
}

#[test]
fn when_there_is_no_place_to_keep_the_install_id_reporting_stays_off() {
    let reporter = UsageReporter::new(None, "0.1.2", RecordingTransport::new(true), true);

    assert!(!reporter.is_enabled());
}

// -- install ID ---------------------------------------------------------

fn install_id_of(reporter: &UsageReporter) -> String {
    reporter.record(app_start());
    let body = reporter.preview_ndjson();
    lines(&body)[0]["install_id"].as_str().unwrap().to_string()
}

#[test]
fn when_reporting_is_turned_on_a_random_16_byte_install_id_is_stored() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), false);

    reporter.set_enabled(true);

    let id = install_id_of(&reporter);
    assert_eq!(id.len(), 32);
    assert!(id.bytes().all(|b| b.is_ascii_hexdigit()));
    let stored = std::fs::read_to_string(dir.path().join("install_id")).unwrap();
    assert_eq!(stored.trim(), id);
}

#[test]
fn when_the_app_starts_with_reporting_still_on_the_same_install_id_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    let (first, _) = reporter(dir.path(), true);
    let (second, _) = reporter(dir.path(), true);

    assert_eq!(install_id_of(&first), install_id_of(&second));
}

#[test]
fn when_the_install_id_is_kept_it_is_not_in_the_settings_file_directory() {
    let usage_dir = state_dir().expect("a data directory");

    assert_ne!(Some(usage_dir.clone()), config_dir());
    assert!(
        usage_dir.file_name().is_some_and(|name| name == "usage"),
        "{usage_dir:?}"
    );
}

#[test]
fn when_reporting_is_turned_off_the_unsent_events_and_the_install_id_are_thrown_away() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    let before = install_id_of(&reporter);
    reporter.record_error(Component::Ice, ErrorCode::Timeout);
    assert!(reporter.pending_count() > 0);

    reporter.set_enabled(false);

    assert_eq!(reporter.pending_count(), 0);
    assert_eq!(reporter.preview_ndjson(), "");
    assert!(!dir.path().join("install_id").exists());

    // Turned on again, it is somebody new: the ID is not the old one.
    reporter.set_enabled(true);
    assert_ne!(install_id_of(&reporter), before);
}

#[test]
fn when_the_app_starts_with_reporting_off_a_leftover_install_id_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let (on, _) = reporter(dir.path(), true);
    on.record(app_start());
    assert!(dir.path().join("install_id").exists());

    let (_off, _) = reporter(dir.path(), false);

    assert!(!dir.path().join("install_id").exists());
}

// -- schema -------------------------------------------------------------

fn every_event() -> Vec<EventBody> {
    vec![
        app_start(),
        EventBody::AppStart(AppStart::default()),
        audio_env(),
        EventBody::AudioEnv(AudioEnv {
            input: None,
            output: Some(Device {
                min_buffer_frames: None,
                kind: DeviceKind::Bluetooth,
                ..device("太郎の AirPods")
            }),
            input_id: None,
            output_id: None,
        }),
        EventBody::SessionStart(SessionStart {
            mode: SessionMode::Join,
        }),
        EventBody::SessionEnd({
            let mut tally = SessionTally::new();
            tally.sample(Some(30.5), 0.004);
            tally.set_participants(3);
            tally.add_xruns(2);
            tally.finish(EndReason::Left)
        }),
        EventBody::SessionEnd(SessionTally::new().finish(EndReason::AppQuit)),
        EventBody::SessionEnd(session_end_with_link_and_addresses()),
        EventBody::Error(ErrorEvent {
            component: Component::AudioInput,
            code: ErrorCode::DeviceOpenFailed,
            count: 3,
        }),
        EventBody::Error(ErrorEvent {
            component: Component::Ice,
            code: ErrorCode::NoPackets,
            count: 1,
        }),
        EventBody::Error(ErrorEvent {
            component: Component::Signaling,
            code: ErrorCode::Http5xx,
            count: 2,
        }),
        EventBody::Crash(Crash {
            file: "src/network/connection.rs".into(),
            line: 42,
            function: Some("jamjam::network::connection::poll".into()),
        }),
        EventBody::Crash(Crash {
            file: "lib.rs".into(),
            line: 1,
            function: None,
        }),
    ]
}

#[test]
fn when_any_event_is_recorded_its_line_satisfies_schema_json() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    let events = every_event();
    for event in &events {
        reporter.record(event.clone());
    }

    let parsed = lines(&reporter.preview_ndjson());

    assert_eq!(parsed.len(), events.len());
    for line in &parsed {
        assert_valid(line);
    }
}

#[test]
fn when_a_line_is_written_it_carries_the_whole_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(audio_env());

    let line = &lines(&reporter.preview_ndjson())[0];

    for key in [
        "v",
        "ts",
        "seq",
        "event",
        "install_id",
        "launch_id",
        "session_id",
        "app_version",
        "os",
        "arch",
    ] {
        assert!(line.get(key).is_some(), "missing {key}: {line}");
    }
    assert_eq!(line["v"], 1);
    assert_eq!(line["event"], "audio_env");
    assert_eq!(line["session_id"], Value::Null);
    assert_eq!(line["app_version"], "0.1.2");
    assert_eq!(line["os"], std::env::consts::OS);
    assert_eq!(line["arch"], std::env::consts::ARCH);
}

#[test]
fn when_events_are_recorded_seq_counts_up_within_the_launch() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(app_start());
    reporter.record(audio_env());
    reporter.record(audio_env());

    let seqs: Vec<u64> = lines(&reporter.preview_ndjson())
        .iter()
        .map(|line| line["seq"].as_u64().unwrap())
        .collect();

    assert_eq!(seqs, [0, 1, 2]);
}

#[test]
fn when_a_line_has_a_value_outside_the_schema_it_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(EventBody::Error(ErrorEvent {
        component: Component::Signaling,
        code: ErrorCode::Timeout,
        count: 1,
    }));
    let good = lines(&reporter.preview_ndjson()).remove(0);
    assert_valid(&good);

    let with = |key: &str, value: Value| {
        let mut line = good.clone();
        line[key] = value;
        line
    };
    // Names and codes are closed lists.
    assert!(
        !is_valid(&with("event", "made_up".into())),
        "the schema accepted a line it must refuse"
    );
    assert!(
        !is_valid(&with("code", "connection to 10.0.0.5 refused".into())),
        "the schema accepted a line it must refuse"
    );
    assert!(
        !is_valid(&with("component", "chat".into())),
        "the schema accepted a line it must refuse"
    );
    // Nothing that is not in the schema may ride along.
    assert!(
        !is_valid(&with("message", "room ABC123".into())),
        "the schema accepted a line it must refuse"
    );
    assert!(
        !is_valid(&with("install_id", "not-hex".into())),
        "the schema accepted a line it must refuse"
    );
    assert!(
        !is_valid(&with("ts", "yesterday".into())),
        "the schema accepted a line it must refuse"
    );
    assert!(
        !is_valid(&with("v", 2.into())),
        "the schema accepted a line it must refuse"
    );
    assert!(
        !is_valid(&with("count", 0.into())),
        "the schema accepted a line it must refuse"
    );
}

#[test]
fn when_a_device_or_a_session_end_has_a_value_outside_the_schema_it_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(audio_env());
    reporter.record(EventBody::SessionEnd(
        SessionTally::new().finish(EndReason::Left),
    ));
    let mut parsed = lines(&reporter.preview_ndjson());
    let session_end = parsed.pop().unwrap();
    let audio_env = parsed.pop().unwrap();
    assert_valid(&audio_env);
    assert_valid(&session_end);

    let mut bad = audio_env.clone();
    bad["input"]["kind"] = "wireless".into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
    let mut bad = audio_env.clone();
    bad["input"]["device_id"] = "hw:0,0".into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
    let mut bad = audio_env.clone();
    bad["input"]["name"] = "x".repeat(129).into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");

    let mut bad = session_end.clone();
    bad["end_reason"] = "crashed".into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
    let mut bad = session_end.clone();
    bad["duration_s"] = "long".into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
}

#[test]
fn when_a_line_of_another_event_is_mixed_in_the_fields_of_one_event_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(EventBody::SessionStart(SessionStart {
        mode: SessionMode::Create,
    }));
    let mut line = lines(&reporter.preview_ndjson()).remove(0);
    assert_valid(&line);

    line["duration_s"] = 10.into();

    assert!(
        !is_valid(&line),
        "the schema accepted a line it must refuse"
    );
}

#[test]
fn when_the_real_machine_is_described_the_lines_satisfy_schema_json() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(EventBody::AppStart(snapshot::app_start(
        &AppConfig::default(),
    )));
    reporter.record(EventBody::AudioEnv(snapshot::audio_env(None, None)));

    let parsed = lines(&reporter.preview_ndjson());

    assert_eq!(parsed.len(), 2);
    for line in &parsed {
        assert_valid(line);
    }
}

// -- settings -----------------------------------------------------------

fn settings_line_for(config: &AppConfig) -> (String, Value) {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(EventBody::AppStart(snapshot::app_start(config)));
    let body = reporter.preview_ndjson();
    let line = lines(&body).remove(0);
    (body, line)
}

#[test]
fn when_settings_are_sent_the_name_is_not_in_the_line() {
    let config = AppConfig {
        peer_name: "Alice Anderson".into(),
        ..AppConfig::default()
    };

    let (body, line) = settings_line_for(&config);

    for name in settings::LEFT_OUT {
        assert!(
            line["settings"].get(name).is_none(),
            "{name} is in the settings: {body}"
        );
    }
    assert!(
        !body.contains("Alice Anderson"),
        "the name reached the line: {body}"
    );
    assert_valid(&line);
}

#[test]
fn when_the_terms_were_agreed_to_neither_the_version_nor_the_time_is_in_the_line() {
    // The agreement is kept on the device only and never sent anywhere.
    let config = AppConfig {
        terms_version: Some(1),
        terms_accepted_at: Some(1_790_000_000),
        ..AppConfig::default()
    };

    let (body, line) = settings_line_for(&config);

    for name in ["terms_version", "terms_accepted_at"] {
        assert!(
            line["settings"].get(name).is_none(),
            "{name} is in the settings: {body}"
        );
    }
    assert!(
        !body.contains("1790000000"),
        "the time of the agreement reached the line: {body}"
    );
    assert_valid(&line);
}

#[test]
fn when_the_left_out_list_is_read_it_is_exactly_the_five_named_items() {
    let mut names = settings::LEFT_OUT.to_vec();
    names.sort_unstable();

    assert_eq!(
        names,
        [
            "input_device_id",
            "output_device_id",
            "peer_name",
            "terms_accepted_at",
            "terms_version"
        ]
    );
}

#[test]
fn when_the_server_url_is_set_only_its_scheme_host_and_port_are_sent() {
    // Built from parts: the distribution test flags any literal server URL.
    let url = concat!(
        "https",
        "://user:hunter2@my-own-server.example:8443/rooms/x?token=abc#frag"
    );
    let config = AppConfig {
        server_url: Some(url.into()),
        ..AppConfig::default()
    };

    let (body, line) = settings_line_for(&config);

    assert_eq!(
        line["settings"]["server_url"],
        concat!("https", "://my-own-server.example:8443")
    );
    for part in ["user", "hunter2", "rooms", "token", "frag"] {
        assert!(!body.contains(part), "{part} reached the line: {body}");
    }
    assert_valid(&line);
}

#[test]
fn when_the_server_url_has_no_host_nothing_of_it_is_sent() {
    for url in ["not a url", concat!("https", "://user:pw@"), "://host"] {
        let config = AppConfig {
            server_url: Some(url.into()),
            ..AppConfig::default()
        };

        let sent = settings::settings_for_report(&config);

        assert!(!sent.contains_key("server_url"), "{url}: {sent:?}");
    }
}

#[test]
fn when_audio_devices_are_chosen_their_ids_are_sent_in_audio_env_and_not_in_the_settings() {
    let config = AppConfig {
        input_device_id: Some("alsa:hw:CARD=Alice,DEV=0".into()),
        output_device_id: Some("alsa:hw:CARD=Bob,DEV=1".into()),
        ..AppConfig::default()
    };
    let (body, settings_line) = settings_line_for(&config);
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    // Names no device this machine has: the IDs go out with `null` devices.
    reporter.record(EventBody::AudioEnv(snapshot::audio_env(
        config.input_device_id.as_deref(),
        config.output_device_id.as_deref(),
    )));
    let env_line = lines(&reporter.preview_ndjson()).remove(0);

    assert!(!body.contains("CARD=Alice"), "{body}");
    assert!(!body.contains("CARD=Bob"), "{body}");
    assert_eq!(env_line["input_id"], "alsa:hw:CARD=Alice,DEV=0");
    assert_eq!(env_line["output_id"], "alsa:hw:CARD=Bob,DEV=1");
    assert_valid(&settings_line);
    assert_valid(&env_line);
}

#[test]
fn when_a_device_is_left_on_the_os_default_no_id_is_in_audio_env() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    reporter.record(EventBody::AudioEnv(snapshot::audio_env(None, None)));

    let line = lines(&reporter.preview_ndjson()).remove(0);
    assert!(line.get("input_id").is_none(), "{line}");
    assert!(line.get("output_id").is_none(), "{line}");
    assert_valid(&line);
}

#[test]
fn when_the_server_is_the_one_the_app_was_built_for_the_start_says_so() {
    let (_, default_line) = settings_line_for(&AppConfig::default());
    let (_, own_line) = settings_line_for(&AppConfig {
        server_url: Some(concat!("https", "://my-own-server.example").into()),
        ..AppConfig::default()
    });

    assert_eq!(default_line["server_is_default"], true);
    assert_eq!(own_line["server_is_default"], false);
    assert_valid(&default_line);
    assert_valid(&own_line);
}

#[test]
fn when_a_setting_is_added_it_is_sent_unless_it_is_left_out() {
    // Whatever the settings file can hold (every item, set or not) is what is
    // sent, minus the two. A setting added to `AppConfig` tomorrow appears
    // here without this test or the reporter being touched.
    let everything =
        serde_json::to_value(AppConfig::default().with_usage_reporting_resolved()).unwrap();
    let mut expected: Vec<&String> = everything
        .as_object()
        .unwrap()
        .keys()
        .filter(|name| !settings::LEFT_OUT.contains(&name.as_str()))
        .collect();
    expected.sort();

    let sent = settings::settings_for_report(&AppConfig::default());
    let mut sent_names: Vec<&String> = sent.keys().collect();
    sent_names.sort();

    assert_eq!(sent_names, expected);
    for name in [
        "buffer_size",
        "sample_rate",
        "preset",
        "transmit_channels",
        "usage_reporting",
    ] {
        assert!(sent.contains_key(name), "{name} is not sent");
    }
}

#[test]
fn when_a_setting_is_a_string_the_value_is_sent_as_it_is() {
    let config = AppConfig {
        language: Some("ja".into()),
        ..AppConfig::default()
    };

    let sent = settings::settings_for_report(&config);

    assert_eq!(sent["language"], "ja");
    assert_eq!(sent["buffer_size"], 64);
}

#[test]
fn when_a_setting_is_a_string_over_128_characters_it_is_not_sent() {
    let at_the_limit = AppConfig {
        language: Some("あ".repeat(128)),
        ..AppConfig::default()
    };
    let over_the_limit = AppConfig {
        language: Some("あ".repeat(129)),
        ..AppConfig::default()
    };

    let sent_at_the_limit = settings::settings_for_report(&at_the_limit);
    let sent_over_the_limit = settings::settings_for_report(&over_the_limit);

    assert_eq!(sent_at_the_limit["language"], "あ".repeat(128));
    assert!(!sent_over_the_limit.contains_key("language"));
    assert_eq!(sent_over_the_limit["buffer_size"], 64);
}

#[test]
fn when_a_setting_is_a_table_it_is_not_sent() {
    let config = AppConfig {
        device_delay: Some(crate::config::DeviceDelay {
            delay_ms: 12.5,
            spread_ms: 0.5,
            input_device_id: None,
            output_device_id: None,
            buffer_size: 64,
            sample_rate: 48_000,
            measured_at: 1,
        }),
        ..AppConfig::default()
    };

    let sent = settings::settings_for_report(&config);

    assert!(!sent.contains_key("device_delay"));
    assert_eq!(sent["buffer_size"], 64);
}

#[test]
fn when_a_setting_is_a_list_or_a_table_it_is_not_sent_and_the_scalars_are() {
    let items = serde_json::json!({
        "buffer_size": 64,
        "preset": "low_latency",
        "usage_reporting": true,
        "devices": ["a", "b"],
        "nothing": [],
        "delay": { "ms": 1 },
    });

    let sent = settings::reportable(items.as_object().unwrap().clone());

    let mut names: Vec<&str> = sent.keys().map(String::as_str).collect();
    names.sort_unstable();
    assert_eq!(names, ["buffer_size", "preset", "usage_reporting"]);
}

// -- device names -------------------------------------------------------

#[test]
fn when_a_device_is_reported_its_name_is_sent_exactly_as_the_os_gave_it() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    for name in ["Scarlett 2i2 USB", "太郎の AirPods", "Built-in Output (2)"] {
        reporter.record(EventBody::AudioEnv(AudioEnv {
            input: Some(device(name)),
            output: Some(device(name)),
            input_id: None,
            output_id: None,
        }));
    }

    let parsed = lines(&reporter.preview_ndjson());

    assert_eq!(parsed[0]["input"]["name"], "Scarlett 2i2 USB");
    assert_eq!(parsed[1]["output"]["name"], "太郎の AirPods");
    assert_eq!(parsed[2]["input"]["name"], "Built-in Output (2)");
    for line in &parsed {
        assert_valid(line);
        assert!(line["input"].get("device_id").is_none());
    }
}

// -- batches ------------------------------------------------------------

#[tokio::test]
async fn when_more_events_wait_than_fit_in_one_send_only_200_lines_go_out() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);
    for _ in 0..250 {
        reporter.record(EventBody::SessionStart(SessionStart {
            mode: SessionMode::Join,
        }));
    }

    reporter.flush().await;

    let batches = transport.batches();
    assert_eq!(batches.len(), 1);
    assert_eq!(batches[0].lines().count(), MAX_BATCH_LINES);
    // What did not fit is gone, not kept for the next send.
    assert_eq!(reporter.pending_count(), 0);
}

#[tokio::test]
async fn when_the_lines_are_long_one_send_stays_within_64_kilobytes() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);
    for _ in 0..200 {
        reporter.record(EventBody::AudioEnv(AudioEnv {
            input: Some(device(&"あ".repeat(128))),
            output: Some(device(&"い".repeat(128))),
            input_id: None,
            output_id: None,
        }));
    }

    reporter.flush().await;

    let body = &transport.batches()[0];
    assert!(body.len() <= MAX_BATCH_BYTES, "{} bytes", body.len());
    assert!(body.lines().count() < MAX_BATCH_LINES);
    assert!(body.ends_with('\n'));
    for line in lines(body) {
        assert_valid(&line);
    }
}

#[tokio::test]
async fn when_the_server_does_not_take_a_batch_it_is_dropped_and_not_sent_again() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);
    transport.accept.store(false, Ordering::SeqCst);
    reporter.record(app_start());

    reporter.flush().await;
    reporter.flush().await;

    assert_eq!(
        transport.batches().len(),
        1,
        "a failed batch was sent again"
    );
    assert_eq!(reporter.pending_count(), 0);
}

#[tokio::test]
async fn when_nothing_is_waiting_nothing_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);

    reporter.flush().await;

    assert!(transport.batches().is_empty());
}

#[tokio::test]
async fn when_an_error_happens_it_waits_for_the_next_send_and_goes_with_it() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);

    reporter.record_error(Component::Signaling, ErrorCode::ConnectFailed);
    assert!(transport.batches().is_empty(), "an error sent by itself");

    reporter.record(app_start());
    reporter.flush().await;

    let events: Vec<String> = lines(&transport.batches()[0])
        .iter()
        .map(|line| line["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(events, ["error", "app_start"]);
}

#[test]
fn when_the_same_error_repeats_before_the_next_send_it_is_counted_once() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    for _ in 0..3 {
        reporter.record_error(Component::AudioOutput, ErrorCode::StreamFailed);
    }
    reporter.record_error(Component::AudioOutput, ErrorCode::DeviceNotFound);
    reporter.record_error(Component::Codec, ErrorCode::StreamFailed);

    let parsed = lines(&reporter.preview_ndjson());
    assert_eq!(parsed.len(), 3);
    assert_eq!(parsed[0]["count"], 3);
    assert_eq!(parsed[1]["count"], 1);
    assert_eq!(parsed[2]["count"], 1);
    for line in &parsed {
        assert_valid(line);
    }
}

#[test]
fn when_the_same_error_happens_in_another_session_it_is_counted_apart() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    reporter.record_error(Component::Ice, ErrorCode::Timeout);
    reporter.begin_session(SessionMode::Create);
    reporter.record_error(Component::Ice, ErrorCode::Timeout);

    let errors: Vec<Value> = lines(&reporter.preview_ndjson())
        .into_iter()
        .filter(|line| line["event"] == "error")
        .collect();
    assert_eq!(errors.len(), 2);
    assert_eq!(errors[0]["session_id"], Value::Null);
    assert!(errors[1]["session_id"].is_string());
}

// -- preview ------------------------------------------------------------

#[tokio::test]
async fn when_the_preview_is_read_it_is_the_body_the_next_send_will_carry() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);
    reporter.record(app_start());
    reporter.record(audio_env());
    reporter.record_error(Component::Config, ErrorCode::InvalidValue);

    let preview = reporter.preview_ndjson();
    reporter.flush().await;

    assert_eq!(transport.batches().len(), 1);
    assert_eq!(transport.batches()[0], preview);
    // With nothing waiting it still shows what went out last.
    assert_eq!(reporter.preview_ndjson(), preview);
    assert!(preview.contains("\"install_id\""));
}

// -- sessions -----------------------------------------------------------

#[test]
fn when_a_session_runs_its_events_carry_its_id_and_the_end_carries_the_totals() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    reporter.begin_session(SessionMode::Create);
    reporter.with_session(|tally| {
        tally.set_participants(2);
        tally.participant_joined();
        tally.participant_left();
        tally.add_reconnects(1);
        tally.add_xruns(3);
        tally.add_xruns(1);
        tally.sample(Some(20.0), 0.0);
        tally.sample(Some(40.0), 0.02);
    });
    reporter.end_session(EndReason::Left);
    reporter.record(audio_env());

    let parsed = lines(&reporter.preview_ndjson());
    assert_eq!(parsed[0]["event"], "session_start");
    assert_eq!(parsed[0]["mode"], "create");
    let session_id = parsed[0]["session_id"].as_str().unwrap();
    assert_eq!(parsed[1]["event"], "session_end");
    assert_eq!(parsed[1]["session_id"], session_id);
    assert_eq!(parsed[1]["end_reason"], "left");
    assert_eq!(parsed[1]["peers_max"], 3);
    assert_eq!(parsed[1]["reconnect_count"], 1);
    assert_eq!(parsed[1]["xrun_count"], 4);
    assert_eq!(parsed[1]["rtt_ms_p50"], 20.0);
    assert_eq!(parsed[1]["rtt_ms_p95"], 40.0);
    assert_eq!(parsed[1]["loss_pct_mean"], 1.0);
    assert_eq!(parsed[1]["loss_pct_max"], 2.0);
    // Outside a session again.
    assert_eq!(parsed[2]["session_id"], Value::Null);
    for line in &parsed {
        assert_valid(line);
    }
}

#[test]
fn when_a_figure_was_never_measured_it_is_left_out_of_session_end() {
    let end = SessionTally::new().finish(EndReason::Disconnected);
    let json = serde_json::to_value(&end).unwrap();

    for key in [
        "rtt_ms_p50",
        "rtt_ms_p95",
        "loss_pct_mean",
        "loss_pct_max",
        "fec_active_pct",
    ] {
        assert!(json.get(key).is_none(), "{key} was written as {json}");
    }
}

#[test]
fn when_readings_arrive_the_percentiles_are_nearest_rank_and_the_duration_is_the_elapsed_time() {
    let mut tally = SessionTally::started_at(Instant::now());
    for rtt in 1..=100 {
        tally.sample(Some(rtt as f32), 0.0);
    }
    // No round-trip time yet: it counts for loss, not for the round trip.
    tally.sample(None, 0.5);

    let end = tally.finish_after(Duration::from_secs(1832), EndReason::Left);

    assert_eq!(end.duration_s, 1832);
    assert_eq!(end.rtt_ms_p50, Some(50.0));
    assert_eq!(end.rtt_ms_p95, Some(95.0));
    assert_eq!(end.loss_pct_max, Some(50.0));
}

#[test]
fn when_fec_rebuilt_packets_in_some_readings_the_share_of_those_readings_is_reported() {
    let mut tally = SessionTally::new();
    // Totals as the connection shows them: nothing, 2 rebuilt, still 2, 5.
    for total in [0, 2, 2, 5] {
        tally.sample_fec_total(total);
    }

    let end = tally.finish(EndReason::Left);

    assert_eq!(end.fec_active_pct, Some(50.0));
}

#[test]
fn when_fec_never_rebuilt_a_packet_the_share_is_zero_not_absent() {
    let mut tally = SessionTally::new();
    tally.sample_fec_total(0);
    tally.sample_fec_total(0);

    assert_eq!(tally.finish(EndReason::Left).fec_active_pct, Some(0.0));
}

#[test]
fn when_the_connection_restarts_its_fec_count_the_new_count_is_new_recoveries() {
    let mut tally = SessionTally::new();
    tally.sample_fec_total(7);
    // A new connection counts from zero again: 1 is a recovery, 0 is none.
    tally.sample_fec_total(1);
    tally.sample_fec_total(0);

    assert_eq!(tally.finish(EndReason::Left).fec_active_pct, Some(66.7));
}

#[test]
fn when_a_session_end_carries_the_fec_share_the_line_satisfies_schema_json() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    reporter.begin_session(SessionMode::Join);
    reporter.with_session(|tally| {
        tally.sample(Some(20.0), 0.01);
        tally.sample_fec_total(1);
        tally.sample_fec_total(1);
    });
    reporter.end_session(EndReason::Left);

    let parsed = lines(&reporter.preview_ndjson());
    assert_eq!(parsed[1]["fec_active_pct"], 50.0);
    for line in &parsed {
        assert_valid(line);
    }
}

#[test]
fn when_the_link_came_up_the_session_end_says_which_kind_of_route_and_how_long_it_took() {
    let end = session_end_with_link_and_addresses();
    let json = serde_json::to_value(&end).unwrap();

    assert_eq!(json["route"], "public");
    assert_eq!(json["route_confirmed"], true);
    assert!(json["connect_ms"].as_u64().unwrap() >= 120);
    assert!(json["first_audio_ms"].is_u64());
}

#[test]
fn when_no_link_came_up_the_route_and_the_times_are_left_out_of_session_end() {
    let json = serde_json::to_value(SessionTally::new().finish(EndReason::Disconnected)).unwrap();

    for key in [
        "route",
        "route_confirmed",
        "route_origin",
        "upnp",
        "connect_ms",
        "first_audio_ms",
    ] {
        assert!(json.get(key).is_none(), "{key} was written as {json}");
    }
}

/// A line of `end`, checked against the schema, as the reporter would send it.
fn sent_as_line(end: SessionEnd) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(EventBody::SessionEnd(end));
    let line = lines(&reporter.preview_ndjson()).remove(0);
    assert_valid(&line);
    line
}

#[test]
fn when_the_router_was_asked_the_session_end_says_how_it_went_in_the_words_the_schema_lists() {
    let words = [
        (UpnpResult::Opened, "opened"),
        (UpnpResult::Off, "off"),
        (UpnpResult::NoRouter, "no_router"),
        (UpnpResult::NotPublic, "not_public"),
        (UpnpResult::Refused, "refused"),
        (UpnpResult::TimedOut, "timed_out"),
    ];
    for (result, word) in words {
        let mut tally = SessionTally::new();
        tally.set_upnp(Some(result));

        let line = sent_as_line(tally.finish(EndReason::Left));

        assert_eq!(line["upnp"], word);
    }
}

#[test]
fn when_no_address_was_told_with_the_router_asked_the_upnp_is_left_out() {
    let mut tally = SessionTally::new();
    tally.set_upnp(Some(UpnpResult::Opened));
    tally.set_upnp(None);

    let json = serde_json::to_value(tally.finish(EndReason::Left)).unwrap();

    assert!(json.get("upnp").is_none(), "{json}");
}

#[test]
fn when_the_link_is_on_an_address_the_peer_published_the_session_end_says_how_it_came_to_be() {
    let peer: SocketAddr = "203.0.113.7:5000".parse().unwrap();
    let lan: SocketAddr = "192.168.1.20:5000".parse().unwrap();
    let words = [
        (CandidateOrigin::RouterMapped, "router_mapped"),
        (CandidateOrigin::Stun, "stun"),
        (CandidateOrigin::Host, "host"),
    ];
    for (origin, word) in words {
        let facts = LinkFacts::new();
        facts.set_candidate_origins(vec![(lan, CandidateOrigin::Host), (peer, origin)]);
        facts.link_up(peer, true, Instant::now());
        let mut tally = SessionTally::new();
        tally.set_link(facts.snapshot());

        let line = sent_as_line(tally.finish(EndReason::Left));

        assert_eq!(line["route_origin"], word);
    }
}

#[test]
fn when_the_link_is_on_an_address_the_peer_did_not_publish_the_origin_is_left_out() {
    let facts = LinkFacts::new();
    facts.set_candidate_origins(vec![(
        "192.168.1.20:5000".parse().unwrap(),
        CandidateOrigin::Host,
    )]);
    facts.link_up("203.0.113.7:5000".parse().unwrap(), false, Instant::now());
    let mut tally = SessionTally::new();
    tally.set_link(facts.snapshot());

    let json = serde_json::to_value(tally.finish(EndReason::Left)).unwrap();

    assert_eq!(json["route"], "public");
    assert!(json.get("route_origin").is_none(), "{json}");
}

#[test]
fn when_the_link_moves_to_another_address_the_origin_follows_it() {
    let first: SocketAddr = "203.0.113.7:5000".parse().unwrap();
    let second: SocketAddr = "203.0.113.7:5001".parse().unwrap();
    let facts = LinkFacts::new();
    facts.set_candidate_origins(vec![
        (first, CandidateOrigin::Stun),
        (second, CandidateOrigin::RouterMapped),
    ]);
    facts.link_up(first, true, Instant::now());
    assert_eq!(facts.snapshot().route_origin, Some(CandidateOrigin::Stun));

    facts.route_moved(second);

    assert_eq!(
        facts.snapshot().route_origin,
        Some(CandidateOrigin::RouterMapped)
    );
}

#[test]
fn when_links_never_came_up_the_session_end_counts_them_even_with_no_link_at_all() {
    let mut tally = SessionTally::new();
    assert_eq!(
        serde_json::to_value(tally.finish(EndReason::Left)).unwrap()["link_failures"],
        0
    );

    tally.add_link_failures_total(1);
    tally.add_link_failures_total(1);
    tally.add_link_failures_total(2);
    // The audio session started over: its counter restarted from zero
    tally.add_link_failures_total(1);

    let line = sent_as_line(tally.finish(EndReason::Disconnected));

    assert_eq!(line["link_failures"], 3);
    assert!(line.get("route").is_none(), "{line}");
}

#[test]
fn when_no_audio_ever_arrived_the_first_audio_time_is_left_out() {
    let facts = LinkFacts::new();
    facts.link_up("192.168.1.20:5000".parse().unwrap(), false, Instant::now());
    let mut tally = SessionTally::new();
    tally.set_link(facts.snapshot());

    let json = serde_json::to_value(tally.finish(EndReason::Disconnected)).unwrap();

    assert_eq!(json["route"], "lan");
    assert_eq!(json["route_confirmed"], false);
    assert!(json.get("first_audio_ms").is_none(), "{json}");
}

#[test]
fn when_a_reading_has_no_link_the_last_real_one_is_kept() {
    let facts = LinkFacts::new();
    facts.link_up("192.168.1.20:5000".parse().unwrap(), true, Instant::now());
    let mut tally = SessionTally::new();
    tally.set_link(facts.snapshot());

    tally.set_link(LinkSnapshot::default());

    let json = serde_json::to_value(tally.finish(EndReason::Left)).unwrap();
    assert_eq!(json["route"], "lan");
}

#[test]
fn when_the_user_offered_addresses_their_ips_are_in_the_session_end_without_the_ports() {
    let json = serde_json::to_value(session_end_with_link_and_addresses()).unwrap();

    assert_eq!(
        json["local_ips"],
        serde_json::json!(["192.168.1.20", "10.0.0.5"])
    );
    assert_eq!(json["public_ip"], "198.51.100.9");
    let text = json.to_string();
    for port in ["41000", "52000"] {
        assert!(!text.contains(port), "{port} reached the line: {text}");
    }
}

#[tokio::test]
async fn when_a_session_ends_the_peers_address_is_nowhere_in_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    let mut ours = crate::network::Connection::new("127.0.0.1:0")
        .await
        .unwrap();
    let theirs = crate::network::Connection::new("127.0.0.1:0")
        .await
        .unwrap();
    ours.verify_peer(
        &crate::network::LinkIdentity::generate(),
        &crate::network::LinkIdentity::generate().public_key(),
    )
    .unwrap();
    ours.connect(theirs.local_addr()).await.unwrap();
    let peer = theirs.local_addr();

    reporter.begin_session(SessionMode::Join);
    reporter.with_session(|tally| tally.set_link(ours.link_facts().snapshot()));
    reporter.end_session(EndReason::Left);

    let body = reporter.preview_ndjson();
    assert!(body.contains("\"route\":\"loopback\""), "{body}");
    assert!(!body.contains(&peer.ip().to_string()), "{body}");
    assert!(!body.contains(&peer.port().to_string()), "{body}");
    for line in lines(&body) {
        assert_valid(&line);
    }
}

#[test]
fn when_more_addresses_are_offered_than_a_line_may_carry_only_the_first_sixteen_are_kept() {
    let candidates: Vec<AddressCandidate> = (1..=20)
        .map(|n| AddressCandidate::host(format!("10.0.0.{n}:41000").parse().unwrap()))
        .collect();
    let mut tally = SessionTally::new();

    tally.set_local_candidates(&candidates);

    let json = serde_json::to_value(tally.finish(EndReason::Left)).unwrap();
    assert_eq!(json["local_ips"].as_array().unwrap().len(), 16);
    assert!(json.get("public_ip").is_none(), "{json}");
}

#[test]
fn when_the_same_address_is_offered_on_two_ports_it_is_listed_once() {
    let mut tally = SessionTally::new();

    tally.set_local_candidates(&[
        AddressCandidate::host("192.168.1.20:41000".parse().unwrap()),
        AddressCandidate::host("192.168.1.20:41001".parse().unwrap()),
    ]);

    let json = serde_json::to_value(tally.finish(EndReason::Left)).unwrap();
    assert_eq!(json["local_ips"], serde_json::json!(["192.168.1.20"]));
}

#[test]
fn when_the_addresses_are_not_addresses_the_schema_refuses_the_line() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    reporter.record(EventBody::SessionEnd(session_end_with_link_and_addresses()));
    let line = lines(&reporter.preview_ndjson()).remove(0);
    assert_valid(&line);

    let mut bad = line.clone();
    bad["public_ip"] = "my-house.example.com".into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
    let mut bad = line.clone();
    bad["local_ips"] = Value::Array(vec!["192.168.1.20".into(); 17]);
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
    let mut bad = line.clone();
    bad["route"] = "192.168.1.20".into();
    assert!(!is_valid(&bad), "the schema accepted a line it must refuse");
}

#[test]
fn when_a_new_kind_of_failure_is_recorded_its_word_is_the_one_the_schema_lists() {
    let words = [
        (ErrorCode::NoPackets, "no_packets"),
        (ErrorCode::Http4xx, "http_4xx"),
        (ErrorCode::Http5xx, "http_5xx"),
        (ErrorCode::Tls, "tls"),
        (ErrorCode::Dns, "dns"),
        (ErrorCode::WsClosed, "ws_closed"),
    ];
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    for (code, word) in words {
        reporter.record_error(Component::Signaling, code);
        assert_eq!(serde_json::to_value(code).unwrap(), word);
    }
    reporter.begin_session(SessionMode::Create);
    reporter.end_session(EndReason::Left);

    let parsed = lines(&reporter.preview_ndjson());
    let recorded: Vec<&str> = parsed
        .iter()
        .filter(|line| line["event"] == "error")
        .map(|line| line["code"].as_str().unwrap())
        .collect();
    for (_, word) in words {
        assert!(recorded.contains(&word), "{word} missing in {recorded:?}");
    }
    for line in &parsed {
        assert_valid(line);
    }
}

#[test]
fn when_a_session_is_still_open_a_new_one_closes_it_first() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    reporter.begin_session(SessionMode::Create);
    reporter.begin_session(SessionMode::Join);

    let events: Vec<String> = lines(&reporter.preview_ndjson())
        .iter()
        .map(|line| line["event"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(events, ["session_start", "session_end", "session_start"]);
}

#[test]
fn when_no_session_is_open_ending_one_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    reporter.end_session(EndReason::Left);

    assert_eq!(reporter.pending_count(), 0);
}

#[test]
fn when_two_threads_end_the_same_session_it_is_closed_once() {
    // The race is a narrow window, so repeat it until it would show up.
    for _ in 0..300 {
        let dir = tempfile::tempdir().unwrap();
        let (reporter, _) = reporter(dir.path(), true);
        reporter.begin_session(SessionMode::Create);
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(8));

        let handles: Vec<_> = (0..8)
            .map(|_| {
                let reporter = reporter.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    reporter.end_session(EndReason::Left);
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }

        let ends = lines(&reporter.preview_ndjson())
            .iter()
            .filter(|line| line["event"] == "session_end")
            .count();
        assert_eq!(ends, 1, "session_end must be recorded exactly once");
        assert_eq!(reporter.session_id(), None);
    }
}

// -- crash --------------------------------------------------------------

fn saved_crash(dir: &Path, launch_id: &str, file: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("crash.json"),
        serde_json::json!({
            "ts": "2026-09-23T10:00:00Z",
            "launch_id": launch_id,
            "app_version": "0.1.1",
            "file": file,
            "line": 77,
            "function": "jamjam::audio::engine::run",
        })
        .to_string(),
    )
    .unwrap();
}

#[test]
fn when_the_last_launch_crashed_the_next_one_records_where_with_the_old_launch_id() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    let crashed_launch = "0123456789abcdef0123456789abcdef";
    saved_crash(dir.path(), crashed_launch, "src/audio/engine.rs");

    reporter.report_previous_crash();

    let parsed = lines(&reporter.preview_ndjson());
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["event"], "crash");
    assert_eq!(parsed[0]["file"], "src/audio/engine.rs");
    assert_eq!(parsed[0]["line"], 77);
    assert_eq!(parsed[0]["function"], "jamjam::audio::engine::run");
    assert_eq!(parsed[0]["launch_id"], crashed_launch);
    assert_eq!(parsed[0]["app_version"], "0.1.1");
    assert_valid(&parsed[0]);
    // Sent once.
    assert!(!dir.path().join("crash.json").exists());
    reporter.report_previous_crash();
    assert_eq!(reporter.pending_count(), 1);
}

#[test]
fn when_a_crash_record_names_something_that_is_not_a_source_location_nothing_is_sent() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    saved_crash(
        dir.path(),
        "0123456789abcdef0123456789abcdef",
        "panicked: room ABC123 refused 10.0.0.5",
    );

    reporter.report_previous_crash();

    assert_eq!(reporter.pending_count(), 0);
    assert!(!dir.path().join("crash.json").exists());
}

#[test]
fn when_reporting_is_off_a_crash_record_is_removed_and_not_sent() {
    let dir = tempfile::tempdir().unwrap();
    saved_crash(dir.path(), "0123456789abcdef0123456789abcdef", "src/lib.rs");

    let (reporter, transport) = reporter(dir.path(), false);
    reporter.report_previous_crash();

    assert!(!dir.path().join("crash.json").exists());
    assert_eq!(reporter.pending_count(), 0);
    assert!(transport.batches().is_empty());
}

// -- hang -----------------------------------------------------------------

fn saved_hang(dir: &Path, launch_id: &str, stage: &str, stalled_ms: Option<u32>) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(
        dir.join("hang.json"),
        serde_json::json!({
            "ts": "2026-09-27T12:00:00Z",
            "launch_id": launch_id,
            "app_version": "0.1.1",
            "stage": stage,
            "stalled_ms": stalled_ms,
        })
        .to_string(),
    )
    .unwrap();
}

/// A watchdog's `write_hang` and the next launch's `previous_hang` agree on
/// the file: what one writes, the other reads back and then finds gone.
#[test]
fn a_hang_written_by_the_watchdog_is_read_back_once_by_the_next_launch() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), false);

    reporter.write_hang(HangStage::AppExit, Some(5000));

    let (hang, launch_id, app_version) = reporter.previous_hang().unwrap();
    assert_eq!(hang.stage, HangStage::AppExit);
    assert_eq!(hang.stalled_ms, Some(5000));
    assert_eq!(launch_id, reporter.launch_id());
    assert_eq!(app_version, "0.1.2");
    assert!(reporter.previous_hang().is_none(), "read once, then gone");
}

#[test]
fn when_the_last_launch_left_a_stalled_stage_the_next_one_records_it_with_the_old_launch_id() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    let stalled_launch = "0123456789abcdef0123456789abcdef";
    saved_hang(dir.path(), stalled_launch, "app_exit", Some(6000));

    let (hang, launch_id, app_version) = reporter.previous_hang().unwrap();
    reporter.record_previous_hang(hang, &launch_id, &app_version);

    let parsed = lines(&reporter.preview_ndjson());
    assert_eq!(parsed.len(), 1);
    assert_eq!(parsed[0]["event"], "hang");
    assert_eq!(parsed[0]["stage"], "app_exit");
    assert_eq!(parsed[0]["stalled_ms"], 6000);
    assert_eq!(parsed[0]["launch_id"], stalled_launch);
    assert_eq!(parsed[0]["app_version"], "0.1.1");
    assert_valid(&parsed[0]);
}

/// A launch left with no stage being watched (killed while idle) is told
/// apart from a stalled one by the absence of `stalled_ms`.
#[test]
fn a_hang_with_no_known_stage_has_no_stalled_time() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);
    saved_hang(
        dir.path(),
        "0123456789abcdef0123456789abcdef",
        "unknown",
        None,
    );

    let (hang, launch_id, app_version) = reporter.previous_hang().unwrap();
    reporter.record_previous_hang(hang, &launch_id, &app_version);

    let parsed = lines(&reporter.preview_ndjson());
    assert_eq!(parsed[0]["stage"], "unknown");
    assert!(parsed[0].get("stalled_ms").is_none());
    assert_valid(&parsed[0]);
}

#[test]
fn previous_hang_reads_and_removes_the_record_even_while_reporting_is_off() {
    let dir = tempfile::tempdir().unwrap();
    saved_hang(
        dir.path(),
        "0123456789abcdef0123456789abcdef",
        "restart",
        Some(10000),
    );
    let (reporter, _) = reporter(dir.path(), false);

    let (hang, _, _) = reporter.previous_hang().unwrap();

    assert_eq!(hang.stage, HangStage::Restart);
    assert!(!dir.path().join("hang.json").exists());
}

#[test]
fn when_there_is_no_saved_hang_previous_hang_is_none() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, _) = reporter(dir.path(), true);

    assert!(reporter.previous_hang().is_none());
}

#[tokio::test]
async fn a_one_off_hang_is_sent_while_reporting_stays_off() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), false);

    reporter
        .send_one_off_hang(
            Hang {
                stage: HangStage::AppExit,
                stalled_ms: Some(5000),
            },
            "0123456789abcdef0123456789abcdef",
            "0.1.1",
        )
        .await;

    let sent = transport.batches();
    assert_eq!(sent.len(), 1, "{sent:?}");
    let line = lines(&sent[0]).into_iter().next().unwrap();
    assert_eq!(line["event"], "hang");
    assert_eq!(line["app_version"], "0.1.1");
    assert_valid(&line);
    assert!(!reporter.is_enabled(), "the toggle is not left on");
    assert!(
        !dir.path().join("install_id").exists(),
        "no install ID is left behind"
    );
}

/// A one-off report sent while reporting was already fully on must not turn
/// it off afterwards - that would silently disable an unrelated, standing
/// choice the user made.
#[tokio::test]
async fn a_one_off_hang_does_not_disable_reporting_that_was_already_on() {
    let dir = tempfile::tempdir().unwrap();
    let (reporter, transport) = reporter(dir.path(), true);

    reporter
        .send_one_off_hang(
            Hang {
                stage: HangStage::Restart,
                stalled_ms: None,
            },
            "0123456789abcdef0123456789abcdef",
            "0.1.1",
        )
        .await;

    assert_eq!(transport.batches().len(), 1);
    assert!(reporter.is_enabled(), "still on");
    assert!(dir.path().join("install_id").exists());
}

#[derive(Default)]
struct HeldTransport {
    started: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Transport for HeldTransport {
    fn send(&self, _body: Vec<u8>) -> Delivery<'_> {
        Box::pin(async {
            self.started.notify_one();
            self.release.notified().await;
            true
        })
    }
}

fn send_one_off_in_background(reporter: &UsageReporter) -> tokio::task::JoinHandle<()> {
    let reporter = reporter.clone();
    tokio::spawn(async move {
        reporter
            .send_one_off_hang(
                Hang {
                    stage: HangStage::AppExit,
                    stalled_ms: Some(5000),
                },
                "0123456789abcdef0123456789abcdef",
                "0.1.1",
            )
            .await;
    })
}

#[tokio::test]
async fn while_a_one_off_hang_is_being_sent_reporting_stays_off() {
    let dir = tempfile::tempdir().unwrap();
    let transport = Arc::new(HeldTransport::default());
    let reporter = UsageReporter::new(
        Some(dir.path().to_path_buf()),
        "test",
        transport.clone(),
        false,
    );

    let sending = send_one_off_in_background(&reporter);
    transport.started.notified().await;

    assert!(!reporter.is_enabled());
    assert!(!dir.path().join("install_id").exists());
    transport.release.notify_one();
    sending.await.unwrap();
}

#[tokio::test]
async fn when_reporting_is_turned_on_while_a_one_off_hang_is_being_sent_it_stays_on() {
    let dir = tempfile::tempdir().unwrap();
    let transport = Arc::new(HeldTransport::default());
    let reporter = UsageReporter::new(
        Some(dir.path().to_path_buf()),
        "test",
        transport.clone(),
        false,
    );

    let sending = send_one_off_in_background(&reporter);
    transport.started.notified().await;
    reporter.set_enabled(true);
    transport.release.notify_one();
    sending.await.unwrap();

    assert!(reporter.is_enabled());
    assert!(dir.path().join("install_id").exists());
}

// -- transport ----------------------------------------------------------

struct Captured {
    request_line: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

/// A server on this machine that answers every request with `status` and
/// records what it was sent.
async fn capturing_server(status: &'static str) -> (String, Arc<Mutex<Vec<Captured>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let captured = Arc::new(Mutex::new(Vec::new()));
    let store = captured.clone();
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            let header_end = loop {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break None;
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(at) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    break Some(at + 4);
                }
            };
            let Some(header_end) = header_end else {
                continue;
            };
            let head = String::from_utf8_lossy(&raw[..header_end]).to_string();
            let mut head_lines = head.split("\r\n");
            let request_line = head_lines.next().unwrap().to_string();
            let headers: Vec<(String, String)> = head_lines
                .filter_map(|line| line.split_once(": "))
                .map(|(k, v)| (k.to_ascii_lowercase(), v.to_string()))
                .collect();
            let length: usize = headers
                .iter()
                .find(|(k, _)| k == "content-length")
                .and_then(|(_, v)| v.parse().ok())
                .unwrap_or(0);
            while raw.len() < header_end + length {
                let n = stream.read(&mut chunk).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
            }
            store.lock().unwrap().push(Captured {
                request_line,
                headers,
                body: raw[header_end..].to_vec(),
            });
            let response = format!(
                "HTTP/1.1 {status}\r\nLocation: /elsewhere\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = stream.write_all(response.as_bytes()).await;
        }
    });
    (url, captured)
}

#[tokio::test]
async fn when_a_batch_is_sent_it_is_one_anonymous_ndjson_post_to_the_usage_logs_path() {
    let (server, captured) = capturing_server("204 No Content").await;
    let dir = tempfile::tempdir().unwrap();
    let reporter = UsageReporter::new(
        Some(dir.path().to_path_buf()),
        "0.1.2",
        Arc::new(HttpTransport::new(&format!("{server}/")).unwrap()),
        true,
    );
    reporter.record(app_start());
    reporter.record(audio_env());
    let preview = reporter.preview_ndjson();

    reporter.flush().await;

    let requests = captured.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.request_line, "POST /api/v1/usage-logs HTTP/1.1");
    let header = |name: &str| {
        request
            .headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    assert_eq!(header("content-type"), Some("application/x-ndjson"));
    assert_eq!(String::from_utf8(request.body.clone()).unwrap(), preview);
    // Anonymous: nothing that identifies the device beyond the lines.
    for (name, _) in &request.headers {
        assert!(
            !name.starts_with("x-device") && name != "authorization" && name != "cookie",
            "{name} was sent"
        );
    }
}

#[tokio::test]
async fn when_the_server_answers_204_the_batch_counts_as_delivered() {
    let (server, _) = capturing_server("204 No Content").await;

    let delivered = HttpTransport::new(&server)
        .unwrap()
        .send(b"{}\n".to_vec())
        .await;

    assert!(delivered);
}

#[tokio::test]
async fn when_the_server_answers_anything_but_204_the_batch_does_not_count_as_delivered() {
    for status in ["200 OK", "400 Bad Request", "503 Service Unavailable"] {
        let (server, _) = capturing_server(status).await;

        let delivered = HttpTransport::new(&server)
            .unwrap()
            .send(b"{}\n".to_vec())
            .await;

        assert!(!delivered, "{status} counted as delivered");
    }
}

#[tokio::test]
async fn when_the_server_redirects_the_batch_is_not_sent_on() {
    let (server, captured) = capturing_server("307 Temporary Redirect").await;

    let delivered = HttpTransport::new(&server)
        .unwrap()
        .send(b"{}\n".to_vec())
        .await;

    assert!(!delivered);
    assert_eq!(captured.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn when_nobody_answers_the_batch_does_not_count_as_delivered() {
    // Bound and dropped, so the port is closed.
    let closed = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        format!("http://{}", listener.local_addr().unwrap())
    };

    let delivered = HttpTransport::new(&closed)
        .unwrap()
        .send(b"{}\n".to_vec())
        .await;

    assert!(!delivered);
}

#[test]
fn when_the_server_url_is_not_http_there_is_no_transport() {
    assert!(HttpTransport::new("").is_none());
    assert!(HttpTransport::new("ws://server.example.com").is_none());
    assert!(HttpTransport::new("https://server.example.com").is_some());
}
