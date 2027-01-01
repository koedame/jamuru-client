//! Guards the app settings that break or cannot be changed once the app is
//! in users' hands.
//!
//! None of these show up while developing: `cargo tauri dev` runs with the
//! terminal's microphone permission, the identifier only matters once data
//! has been written under it, and a missing CSP changes nothing until
//! something hostile is rendered. So they are pinned here, on every
//! `cargo test`, by reading the files the bundler reads.

use std::path::{Path, PathBuf};

use jamjam::config::{DEFAULT_SERVER_URL, DEV_SERVER_URL, RELEASE_SERVER_URL};
use serde_json::Value;

/// The rule the app's build script enforces on the server a release is given.
#[path = "../src-tauri/release_server_url.rs"]
mod release_server_url;
use release_server_url::release_server_url_problem;

fn src_tauri(file: &str) -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("src-tauri")
        .join(file);
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("could not read {}: {}", path.display(), e))
}

fn tauri_conf() -> Value {
    serde_json::from_str(&src_tauri("tauri.conf.json")).expect("tauri.conf.json is not valid JSON")
}

/// Returns the `<string>` value paired with `key` in a flat plist `<dict>`.
fn plist_string(plist: &str, key: &str) -> Option<String> {
    let after_key = plist.split_once(&format!("<key>{}</key>", key))?.1;
    let value = after_key.trim_start().strip_prefix("<string>")?;
    value.split_once("</string>").map(|(v, _)| v.to_string())
}

/// Returns the sources listed for `directive`, whichever form the CSP takes.
fn csp_sources(csp: &Value, directive: &str) -> Vec<String> {
    let value = match csp {
        Value::Object(map) => map.get(directive).cloned(),
        Value::String(policy) => policy.split(';').map(str::trim).find_map(|d| {
            d.strip_prefix(directive)
                .map(|rest| Value::from(rest.trim()))
        }),
        _ => None,
    };
    match value {
        Some(Value::String(s)) => s.split_whitespace().map(str::to_string).collect(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| v.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    }
}

/// macOS terminates an app that touches the microphone without this
/// description. Tauri merges `src-tauri/Info.plist` into the bundle.
#[test]
fn macos_bundle_declares_why_it_uses_the_microphone() {
    let description = plist_string(&src_tauri("Info.plist"), "NSMicrophoneUsageDescription")
        .expect("src-tauri/Info.plist does not declare NSMicrophoneUsageDescription");

    assert!(
        !description.trim().is_empty(),
        "NSMicrophoneUsageDescription is empty; macOS shows it in the permission prompt"
    );
}

#[test]
fn identifier_is_the_one_released_under() {
    assert_eq!(
        tauri_conf()["identifier"],
        "me.koeda.jamuru",
        "the identifier decides where the webview keeps user data; changing it \
         after release loses that data"
    );
}

#[test]
fn csp_is_enabled() {
    let csp = &tauri_conf()["app"]["security"]["csp"];

    assert!(
        !csp.is_null(),
        "app.security.csp is null, so the webview runs without a CSP"
    );
    assert_eq!(csp_sources(csp, "default-src"), vec!["'self'"]);
}

/// Scripts are the part that matters: an injected script can call every
/// Tauri command. Only the bundled ones may run.
#[test]
fn csp_allows_only_bundled_scripts() {
    let csp = &tauri_conf()["app"]["security"]["csp"];

    assert_eq!(csp_sources(csp, "script-src"), vec!["'self'"]);
    assert_eq!(csp_sources(csp, "object-src"), vec!["'none'"]);
}

/// Nothing in the webview talks to the network - signalling and audio run
/// in the Rust side - so no directive may name a remote origin. The only
/// URL allowed is Tauri's IPC endpoint.
#[test]
fn csp_names_no_remote_origin() {
    let csp = &tauri_conf()["app"]["security"]["csp"];
    let directives = [
        "default-src",
        "script-src",
        "style-src",
        "font-src",
        "img-src",
        "connect-src",
    ];

    for directive in directives {
        for source in csp_sources(csp, directive) {
            let remote = source == "*"
                || source.starts_with("http:")
                || source.starts_with("https:")
                || source.starts_with("ws:")
                || source.starts_with("wss:")
                || source.contains("unsafe-");
            assert!(
                !remote || source == "http://ipc.localhost",
                "{} allows {:?}",
                directive,
                source
            );
        }
    }
    assert!(
        csp_sources(csp, "connect-src").contains(&"ipc:".to_string()),
        "connect-src must keep Tauri's IPC reachable, or every command fails"
    );
}

/// The UI imports `@tauri-apps/api` as modules; exposing the same API as a
/// global only widens what a stray script could reach.
#[test]
fn tauri_api_is_not_exposed_as_a_global() {
    assert_eq!(tauri_conf()["app"]["withGlobalTauri"], false);
}

/// Every capability file the bundler picks up from `src-tauri/capabilities/`.
fn capabilities() -> Vec<(String, Value)> {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src-tauri/capabilities");
    let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("could not read {}: {}", dir.display(), e))
        .map(|entry| entry.expect("could not list capabilities").path())
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("could not read {}: {}", path.display(), e));
            let value = serde_json::from_str(&text)
                .unwrap_or_else(|e| panic!("{name} is not valid JSON: {e}"));
            (name, value)
        })
        .collect()
}

/// A permission handed to the webview is something hostile markup could call
/// if it ever got past the CSP, so the list is pinned: granting another plugin
/// command means changing this test and saying why the UI needs it.
#[test]
fn the_webview_is_granted_only_the_plugin_commands_the_ui_calls() {
    let mut granted: Vec<String> = capabilities()
        .iter()
        .flat_map(|(name, capability)| {
            capability["permissions"]
                .as_array()
                .unwrap_or_else(|| panic!("{name} has no permissions list"))
                .iter()
                .map(|permission| match permission {
                    Value::String(id) => id.clone(),
                    other => other["identifier"].as_str().unwrap_or_default().to_string(),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    granted.sort();
    assert_eq!(
        granted,
        vec!["core:event:allow-listen", "core:event:allow-unlisten"]
    );
}

#[test]
fn no_remote_page_is_given_ipc_access() {
    for (name, capability) in capabilities() {
        assert!(
            capability.get("remote").is_none(),
            "{name} opens the Tauri IPC to remote URLs"
        );
    }
}

fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    match authority.find(']') {
        Some(end) if authority.starts_with('[') => &authority[..=end],
        _ => authority.split(':').next().unwrap_or(authority),
    }
}

/// Every source file under `dir` with one of `extensions`.
fn source_files(dir: &Path, extensions: &[&str], out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir)
        .unwrap_or_else(|e| panic!("could not read {}: {}", dir.display(), e));
    for entry in entries {
        let path = entry.expect("unreadable directory entry").path();
        if path.is_dir() {
            source_files(&path, extensions, out);
        } else if path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| extensions.contains(&e))
        {
            out.push(path);
        }
    }
}

/// A release build uses the server its builder passes in `JAMJAM_SERVER_URL`
/// and asks it where the signaling server is, so the core library - where the
/// default lives - carries no `https://` or `wss://` URL but example hosts.
#[test]
fn the_source_names_no_production_server() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    source_files(&root.join("src"), &["rs"], &mut files);
    assert!(
        files.iter().any(|f| f.ends_with("src/config.rs")),
        "the scan did not reach src/config.rs"
    );

    for file in files {
        let source = std::fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("could not read {}: {}", file.display(), e));
        for url in urls_in(&source, &["https://", "wss://"]) {
            let host = host_of(&url);
            // A bare scheme (validation, messages) names no server.
            assert!(
                host.is_empty() || is_example_host(host),
                "{} names the server {:?}; a release takes it from JAMJAM_SERVER_URL",
                file.display(),
                url
            );
        }
    }
}

/// `src-tauri/build.rs` refuses to make a release without a server, or with
/// one that is not `https://` or that reaches the user's own machine however
/// it is spelled - the app would ship unable to connect.
#[test]
fn a_release_is_only_given_a_remote_server_over_tls() {
    for url in [
        "https://jamuru.example.com",
        "https://jamuru.example.com:443/base",
        "https://[2001:db8::1]:8443",
    ] {
        assert_eq!(release_server_url_problem(url), None, "{} was refused", url);
    }
    for url in [
        "",
        "http://jamuru.example.com",
        "wss://jamuru.example.com",
        "https://",
        "https://localhost",
        "https://LOCALHOST:17890",
        "https://localhost./base",
        "https://app.localhost",
        "https://127.0.0.1",
        "https://127.0.0.2",
        "https://127.1",
        "https://0.0.0.0",
        "https://[::1]",
        "https://[0:0:0:0:0:0:0:1]:17890",
        "https://user@localhost",
    ] {
        assert!(
            release_server_url_problem(url).is_some(),
            "{:?} was accepted",
            url
        );
    }
}

/// `cargo tauri dev` and the GUI E2E suite build without optimisation and
/// must keep using a jamuru server on this machine, on the development port
/// 17890 that the GUI E2E suite's server occupies.
#[test]
fn development_builds_use_the_local_server() {
    assert_eq!(host_of(DEV_SERVER_URL), "localhost");
    assert!(
        DEV_SERVER_URL.starts_with("http://") && DEV_SERVER_URL.ends_with(":17890"),
        "{:?} is not http:// on the development port 17890",
        DEV_SERVER_URL
    );
}

/// The default follows the build profile this test was compiled with, so
/// `cargo test` checks the development side and `cargo test --release` the
/// release side.
#[test]
fn the_default_follows_the_build_profile() {
    let expected = if cfg!(debug_assertions) {
        DEV_SERVER_URL
    } else {
        RELEASE_SERVER_URL.unwrap_or("")
    };
    assert_eq!(DEFAULT_SERVER_URL, expected);
}

/// The pages of this repository's documents that the app opens in the browser
/// (the privacy page and the announcements, from the settings screen). They
/// are published documents, not a server the app connects to.
const PUBLISHED_DOCS_PREFIX: &str = "https://github.com/koedame/jamuru-client/blob/HEAD/docs/";

/// The server is decided in one place (`jamjam::config`), and the signaling
/// server by the server itself. A URL written into the UI or the Tauri
/// commands would be a second default that release builds could carry
/// unnoticed - which is how the UI once shipped a local signaling server.
#[test]
fn no_other_source_names_a_server() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let mut files = Vec::new();
    source_files(&root.join("ui/src"), &["ts", "tsx"], &mut files);
    source_files(&root.join("src-tauri/src"), &["rs"], &mut files);
    assert!(
        files.len() > 10,
        "found only {} source files - the scan is not reading the app",
        files.len()
    );

    for file in files {
        let source = std::fs::read_to_string(&file)
            .unwrap_or_else(|e| panic!("could not read {}: {}", file.display(), e));
        for needle in ["ws://", "wss://", "VITE_SIGNALING_SERVER"] {
            assert!(
                !source.contains(needle),
                "{} contains {:?}; take the server from jamjam::config instead",
                file.display(),
                needle
            );
        }
        for url in urls_in(&source, &["http://", "https://"]) {
            let host = host_of(&url);
            assert!(
                is_example_host(host)
                    || host == "www.w3.org"
                    || url.starts_with(PUBLISHED_DOCS_PREFIX),
                "{} names the server {:?}; take the server from jamjam::config instead",
                file.display(),
                url
            );
        }
    }
}

/// Every URL starting with one of `schemes` in `source`, up to the first
/// character that ends a URL in code or prose.
fn urls_in(source: &str, schemes: &[&str]) -> Vec<String> {
    let mut urls = Vec::new();
    for scheme in schemes {
        for (at, _) in source.match_indices(scheme) {
            urls.push(
                source[at..]
                    .chars()
                    .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '`' | '\'' | ')'))
                    .collect(),
            );
        }
    }
    urls
}

fn is_example_host(host: &str) -> bool {
    host == "example.com" || host.ends_with(".example.com")
}

#[test]
fn host_of_strips_scheme_port_and_path() {
    assert_eq!(
        host_of("wss://signaling.example.com"),
        "signaling.example.com"
    );
    assert_eq!(
        host_of("https://user@jamuru.example.com/base"),
        "jamuru.example.com"
    );
    assert_eq!(host_of("ws://localhost:17890/ws"), "localhost");
    assert_eq!(host_of("ws://[::1]:17890"), "[::1]");
}

/// Parser checks with hand-written input, so a change to the real files
/// cannot quietly make the assertions above vacuous.
#[test]
fn plist_string_reads_the_value_paired_with_the_key() {
    let plist = "<dict>\n\t<key>A</key>\n\t<string>first</string>\n\t<key>B</key>\n\t<string>second</string>\n</dict>";

    assert_eq!(plist_string(plist, "B").as_deref(), Some("second"));
    assert_eq!(plist_string(plist, "C"), None);
}

#[test]
fn csp_sources_reads_both_object_and_string_forms() {
    let object: Value = serde_json::json!({ "script-src": "'self' ipc:" });
    let string = Value::from("default-src 'self'; script-src 'self' ipc:");

    assert_eq!(csp_sources(&object, "script-src"), vec!["'self'", "ipc:"]);
    assert_eq!(csp_sources(&string, "script-src"), vec!["'self'", "ipc:"]);
    assert!(csp_sources(&object, "img-src").is_empty());
}

// -- self-update ---------------------------------------------------

/// The settings only the release build is given (`--config` of
/// `cargo tauri build` in release.yml).
fn updater_conf() -> Value {
    serde_json::from_str(&src_tauri("tauri.updater.conf.json"))
        .expect("tauri.updater.conf.json is not valid JSON")
}

/// A build made from source (README: `cargo tauri build`) must not be
/// replaced by an official release: it may dial a server of its own.
#[test]
fn a_build_from_source_is_given_no_updater() {
    let conf = tauri_conf();

    assert!(
        conf["plugins"].get("updater").is_none(),
        "tauri.conf.json carries updater settings, so every build would replace itself"
    );
    assert!(
        conf["bundle"].get("createUpdaterArtifacts").is_none(),
        "tauri.conf.json asks every build for signed update bundles, which fails without the key"
    );
}

#[test]
fn updates_are_checked_against_a_public_key_and_fetched_over_https() {
    let updater = &updater_conf()["plugins"]["updater"];

    let pubkey = updater["pubkey"].as_str().unwrap_or_default();
    assert!(!pubkey.trim().is_empty(), "the updater has no public key");
    let endpoints = updater["endpoints"].as_array().expect("no endpoints");
    assert!(!endpoints.is_empty());
    for endpoint in endpoints {
        assert!(
            endpoint.as_str().unwrap().starts_with("https://"),
            "update endpoint {endpoint} is not https"
        );
    }
    assert_ne!(updater["dangerousInsecureTransportProtocol"], true);
    assert_ne!(updater["dangerousAcceptInvalidCerts"], true);
    assert_ne!(updater["dangerousAcceptInvalidHostnames"], true);
    assert_eq!(
        updater["requireSignedVersion"], true,
        "without it a signed old release can be offered as a new one"
    );
    assert_ne!(updater["allowDowngrades"], true);
}

/// `releases/latest` is GitHub's latest non-pre-release, so the betas that
/// every push to main publishes reach nobody who has a release build.
#[test]
fn updates_come_from_the_latest_release_only() {
    let endpoints = &updater_conf()["plugins"]["updater"]["endpoints"];

    assert_eq!(
        endpoints,
        &serde_json::json!([
            "https://github.com/koedame/jamuru-client/releases/latest/download/latest.json"
        ])
    );
}

/// `releases/latest` answers 404 until there is a release that is not a
/// pre-release, so a beta that looked there never updated once.
#[test]
fn a_beta_looks_for_updates_in_the_beta_channel_and_changes_nothing_else() {
    let conf: Value = serde_json::from_str(&src_tauri("tauri.updater.beta.conf.json"))
        .expect("tauri.updater.beta.conf.json is not valid JSON");

    assert_eq!(
        conf["plugins"]["updater"],
        serde_json::json!({
            "endpoints": [
                "https://github.com/koedame/jamuru-client/releases/download/beta-channel/latest.json"
            ]
        }),
        "the beta settings must only say where to look; the key and the checks come from tauri.updater.conf.json"
    );
    assert!(conf.get("bundle").is_none());
}

#[test]
fn only_a_beta_build_is_given_the_beta_channel_and_its_version() {
    let workflow =
        std::fs::read_to_string(repo_file(".github/workflows/release.yml")).expect("release.yml");
    let build = workflow
        .lines()
        .find(|line| line.contains("cargo tauri build"))
        .expect("release.yml has no build");

    let (always, only_for_a_beta) = build
        .split_once("contains(needs.prepare.outputs.tag, '-') &&")
        .expect("the build does not tell a beta from a release");
    assert!(always.contains("--config src-tauri/tauri.updater.conf.json"));
    assert!(!always.contains("beta"));
    assert!(only_for_a_beta.contains("--config src-tauri/tauri.updater.beta.conf.json"));
    assert!(only_for_a_beta.contains("build-version.conf.json"));
}

#[test]
fn the_release_build_makes_signed_update_bundles() {
    assert_eq!(
        updater_conf()["bundle"]["createUpdaterArtifacts"],
        true,
        "the release would publish nothing the apps can install"
    );
    let workflow =
        std::fs::read_to_string(repo_file(".github/workflows/release.yml")).expect("release.yml");
    assert!(
        workflow
            .lines()
            .any(|line| line.contains("cargo tauri build")
                && line.contains("--config src-tauri/tauri.updater.conf.json")),
        "release.yml does not build with the updater settings"
    );
    assert!(
        workflow.contains("TAURI_SIGNING_PRIVATE_KEY:"),
        "release.yml does not give the build the key to sign the update bundles"
    );
}

/// The jobs of `release.yml` as (name, text), in file order.
fn release_jobs() -> Vec<(String, String)> {
    let workflow =
        std::fs::read_to_string(repo_file(".github/workflows/release.yml")).expect("release.yml");
    let mut jobs: Vec<(String, String)> = Vec::new();
    let mut in_jobs = false;
    for line in workflow.lines() {
        if line == "jobs:" {
            in_jobs = true;
        } else if in_jobs {
            if let Some(name) = line
                .strip_prefix("  ")
                .and_then(|l| l.strip_suffix(':'))
                .filter(|n| !n.is_empty() && !n.starts_with([' ', '#']))
            {
                jobs.push((name.to_string(), String::new()));
            } else if let Some((_, text)) = jobs.last_mut() {
                text.push_str(line);
                text.push('\n');
            }
        }
    }
    jobs
}

#[test]
fn a_job_that_reads_a_signing_or_publishing_credential_names_its_environment() {
    let credentials = [
        ("secrets.APPLE_CERTIFICATE", "desktop-signing"),
        ("secrets.APPLE_CERTIFICATE_PASSWORD", "desktop-signing"),
        ("secrets.TAURI_SIGNING_PRIVATE_KEY", "desktop-signing"),
        (
            "secrets.TAURI_SIGNING_PRIVATE_KEY_PASSWORD",
            "desktop-signing",
        ),
        ("secrets.TAP_GITHUB_TOKEN", "tap-publish"),
    ];
    let jobs = release_jobs();
    assert!(jobs.len() >= 5, "found no jobs in release.yml: {:?}", jobs);
    for (credential, environment) in credentials {
        let readers: Vec<_> = jobs
            .iter()
            .filter(|(_, text)| text.contains(&format!("{} }}}}", credential)))
            .collect();
        assert!(!readers.is_empty(), "no job reads {}", credential);
        for (name, text) in readers {
            let named: Vec<_> = text
                .lines()
                .filter_map(|l| l.strip_prefix("    environment:"))
                .map(str::trim)
                .collect();
            assert_eq!(
                named,
                [environment],
                "job `{}` reads {} but does not name exactly the `{}` environment",
                name,
                credential,
                environment
            );
        }
    }
}

/// A job that holds a signing or publishing credential builds and publishes
/// only from the commit and what it fetches itself, never from a cache.
#[test]
fn a_job_that_reads_a_signing_or_publishing_credential_restores_nothing_from_a_cache() {
    let jobs = release_jobs();
    let holders: Vec<_> = jobs
        .iter()
        .filter(|(_, text)| text.contains("    environment:"))
        .collect();
    assert!(
        holders.len() >= 2,
        "found no job that names an environment: {:?}",
        jobs.iter().map(|(name, _)| name).collect::<Vec<_>>()
    );
    for (name, text) in holders {
        for line in text.lines() {
            let line = line.trim();
            assert!(
                !line.contains("actions/cache")
                    && !line.contains("rust-cache")
                    && !line.starts_with("cache:"),
                "job `{}` restores a cache: {}",
                name,
                line
            );
        }
    }
}

/// Deleting a release cannot be undone, so it waits for the new release to
/// reach the people who install it, and never happens in a rehearsal.
#[test]
fn the_job_that_deletes_old_releases_waits_for_the_publishing_and_skips_a_rehearsal() {
    let jobs = release_jobs();
    let (_, text) = jobs
        .iter()
        .find(|(name, _)| name == "prune-old-releases")
        .expect("release.yml has no prune-old-releases job");

    let needs = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("needs:"))
        .expect("the job names no needs");
    for job in ["release", "update-beta-channel", "update-cask"] {
        assert!(
            needs.contains(job),
            "the job deletes before `{job}` is done: needs:{needs}"
        );
    }
    assert!(
        text.contains("if: needs.prepare.outputs.tag != ''"),
        "a rehearsal (no tag) must not delete releases"
    );
}

#[test]
fn a_release_superseded_by_a_newer_one_is_neither_published_nor_handed_out() {
    let jobs = release_jobs();
    let job = |wanted: &str| {
        &jobs
            .iter()
            .find(|(name, _)| name == wanted)
            .unwrap_or_else(|| panic!("release.yml has no {wanted} job"))
            .1
    };

    let release = job("release");
    assert!(release.contains("scripts/newer-release.sh"));
    for step in ["Attest build provenance", "Create Release"] {
        let after = release
            .split(&format!("- name: {step}\n"))
            .nth(1)
            .unwrap_or_else(|| panic!("the release job has no {step} step"));
        assert_eq!(
            after.lines().next().map(str::trim),
            Some("if: steps.newer.outputs.tag == ''"),
            "{step} runs even when a newer release is published"
        );
    }
    for name in ["update-beta-channel", "update-cask"] {
        assert!(
            job(name).contains("if: needs.release.outputs.superseded_by == ''"),
            "{name} runs for a superseded release"
        );
    }
    assert!(
        job("update-cask").contains("scripts/publish-cask.sh"),
        "update-cask writes the cask without looking for a newer release"
    );
}

/// Someone who downloads an installer by hand can only check it if the
/// release carries a SHA-256 list and a signed build record for it.
#[test]
fn the_release_job_publishes_sha256sums_and_attests_the_files_it_publishes() {
    let jobs = release_jobs();
    let (_, text) = jobs
        .iter()
        .find(|(name, _)| name == "release")
        .expect("release.yml has no release job");

    for permission in ["id-token: write", "attestations: write", "contents: write"] {
        assert!(
            text.contains(permission),
            "the release job lacks `{permission}`"
        );
    }
    assert!(
        text.contains("actions/attest-build-provenance@"),
        "the release job does not attest its files"
    );
    let files = text
        .split("files: |")
        .nth(1)
        .expect("the release step lists no files");
    assert!(
        files.lines().any(|l| l.trim() == "SHA256SUMS"),
        "SHA256SUMS is written but not uploaded"
    );
    let subjects = text
        .split("subject-path: |")
        .nth(1)
        .expect("the attest step names no subjects");
    for kind in [
        "*.AppImage",
        "*.deb",
        "*.dmg",
        "*.app.tar.gz",
        "*.msi",
        "*.exe",
        "*.zip",
        "SHA256SUMS",
    ] {
        assert!(
            subjects.contains(kind),
            "the attestation does not cover {kind}"
        );
    }
}

#[test]
fn the_update_drill_run_by_a_release_restores_nothing_from_a_cache() {
    let workflow = std::fs::read_to_string(repo_file(".github/workflows/update-drill.yml"))
        .expect("update-drill.yml");
    let lines: Vec<&str> = workflow.lines().collect();
    let restores: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter(|(_, l)| l.contains("uses: actions/cache") && !l.contains("actions/cache/save"))
        .map(|(i, _)| i)
        .collect();
    assert!(
        restores.len() >= 4,
        "found no cache restore in update-drill.yml"
    );
    for at in restores {
        let start = (0..=at)
            .rev()
            .find(|&i| lines[i].trim_start().starts_with("- "))
            .expect("a step around the cache restore");
        let condition = lines[start..=at]
            .iter()
            .map(|l| l.trim())
            .find_map(|l| l.strip_prefix("if:"))
            .map(str::trim);
        assert!(
            condition.is_some_and(|c| c.starts_with("github.ref_type != 'tag'")),
            "the step at line {} of update-drill.yml restores a cache in a run for a tag: {:?}",
            start + 1,
            condition
        );
    }
}

fn cache_steps(yaml: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = yaml.lines().map(str::trim).collect();
    let mut steps = Vec::new();
    for (at, line) in lines.iter().enumerate() {
        let Some(used) = line
            .trim_start_matches("- ")
            .strip_prefix("uses:")
            .map(|used| used.trim().trim_start_matches(['"', '\'']))
            .and_then(|used| used.strip_prefix("actions/cache"))
        else {
            continue;
        };
        let start = (0..=at)
            .rev()
            .find(|&i| lines[i].starts_with("- "))
            .expect("a step around the cache action");
        let kind = used.split('@').next().unwrap_or_default();
        let end = (at + 1..lines.len())
            .find(|&i| lines[i].starts_with("- "))
            .unwrap_or(lines.len());
        steps.push((kind.to_string(), lines[start..end].join("\n")));
    }
    steps
}

#[test]
fn only_a_run_on_develop_saves_the_shared_cargo_caches() {
    let action = std::fs::read_to_string(repo_file(".github/actions/cargo-cache/action.yml"))
        .expect("the cargo-cache action");
    let steps = cache_steps(&action);
    let [(saves, on_develop), (restores, elsewhere)] = steps.as_slice() else {
        panic!("expected one step that saves and one that only restores: {steps:?}");
    };
    assert_eq!((saves.as_str(), restores.as_str()), ("", "/restore"));
    let has = |step: &str, wanted: &str| step.lines().any(|line| line == wanted);
    assert!(has(on_develop, "if: github.ref == 'refs/heads/develop'"));
    assert!(has(elsewhere, "if: github.ref != 'refs/heads/develop'"));
    for field in ["path: ", "key: "] {
        let value = |step: &str| {
            step.lines()
                .find_map(|line| line.strip_prefix(field))
                .map(str::to_string)
        };
        assert!(value(on_develop).is_some(), "no {field}in {on_develop}");
        assert_eq!(value(on_develop), value(elsewhere), "{field}differs");
    }
}

#[test]
fn no_workflow_a_pull_request_starts_saves_a_cache_of_its_own() {
    let mut started_by_a_pull_request = 0;
    for entry in std::fs::read_dir(repo_file(".github/workflows")).expect("the workflows") {
        let path = entry.expect("a workflow").path();
        let workflow = std::fs::read_to_string(&path).expect("a workflow");
        let triggers: String = workflow
            .lines()
            .skip_while(|line| !line.starts_with("on:"))
            .enumerate()
            .take_while(|(at, line)| *at == 0 || line.is_empty() || line.starts_with([' ', '#']))
            .map(|(_, line)| line.split('#').next().unwrap_or_default())
            .collect();
        if !triggers.contains("pull_request") {
            continue;
        }
        started_by_a_pull_request += 1;
        for (kind, step) in cache_steps(&workflow) {
            assert!(
                kind == "/restore"
                    || (kind == "/save" && step.contains("github.ref == 'refs/heads/develop'")),
                "{} saves a cache in a pull request; use ./.github/actions/cargo-cache:\n{step}",
                path.display()
            );
        }
    }
    assert!(
        started_by_a_pull_request >= 7,
        "found too few workflows started by a pull request"
    );
}

fn repo_file(path: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path)
}
