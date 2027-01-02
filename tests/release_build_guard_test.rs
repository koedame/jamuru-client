//! Guards that the GUI E2E control channel cannot ship.
//!
//! The channel can read whatever the app is displaying and can click and
//! type on the user's behalf. It is confined by a cargo feature that must
//! stay out of the default set - if it ever lands there, every release build
//! would carry it. This test runs on every `cargo test`, with no feature
//! flags, precisely so nobody has to remember to check.
//!
//! Reading the manifest rather than scanning a built artifact is deliberate:
//! this must be cheap enough to run always, and the manifest is what decides
//! the outcome.

use std::path::PathBuf;

fn tauri_manifest() -> String {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("src-tauri/Cargo.toml");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("could not read {}: {}", path.display(), e))
}

/// Returns the entries of `[features] default = [...]`.
fn default_features(manifest: &str) -> Vec<String> {
    let features = manifest
        .split_once("[features]")
        .unwrap_or_else(|| panic!("src-tauri/Cargo.toml has no [features] section"))
        .1;
    let line = features
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with("default"))
        .unwrap_or_else(|| panic!("src-tauri/Cargo.toml has no `default` feature"));
    let list = line
        .split_once('[')
        .and_then(|(_, rest)| rest.split_once(']'))
        .map(|(inner, _)| inner)
        .unwrap_or_else(|| panic!("could not parse the default feature list from {:?}", line));

    list.split(',')
        .map(|entry| entry.trim().trim_matches('"').to_string())
        .filter(|entry| !entry.is_empty())
        .collect()
}

#[test]
fn e2e_control_is_not_a_default_feature() {
    let defaults = default_features(&tauri_manifest());

    assert!(
        !defaults.iter().any(|f| f == "e2e-control"),
        "e2e-control is enabled by default, so it would ship in release builds. \
         Default features: {:?}",
        defaults
    );
}

/// Remote debugging and the methods that read and drive the screen exist only
/// in beta and E2E builds. A release build must carry none of them,
/// so none may be in the default set.
#[test]
fn the_debug_features_are_not_default_features() {
    let defaults = default_features(&tauri_manifest());

    for feature in ["e2e-control", "debug-tools", "debug-remote"] {
        assert!(
            !defaults.iter().any(|f| f == feature),
            "{} is enabled by default, so it would ship in release builds. \
             Default features: {:?}",
            feature,
            defaults
        );
    }
}

/// The guard above is only meaningful if it is reading the real list; a
/// parser that silently returned nothing would let anything through.
#[test]
fn the_guard_actually_reads_the_default_feature_list() {
    let defaults = default_features(&tauri_manifest());

    assert!(
        defaults.iter().any(|f| f == "custom-protocol"),
        "expected custom-protocol among the default features, got {:?} - \
         the guard is not parsing the manifest correctly",
        defaults
    );
}

/// The feature has to exist and be declared separately, otherwise a build
/// with `--features e2e-control` would fail and the GUI suite could never
/// run.
#[test]
fn e2e_control_is_declared_as_an_opt_in_feature() {
    let manifest = tauri_manifest();
    let features = manifest
        .split_once("[features]")
        .expect("src-tauri/Cargo.toml has no [features] section")
        .1;

    assert!(
        features
            .lines()
            .map(str::trim)
            .any(|line| line.starts_with("e2e-control")),
        "e2e-control is not declared in [features]"
    );
}

/// A parser check with a hand-written manifest, so a change to the real one
/// cannot quietly make the assertions above vacuous.
#[test]
fn default_features_are_parsed_from_the_declared_list() {
    let manifest = r#"
[package]
name = "example"

[features]
default = ["custom-protocol", "other"]
custom-protocol = []
e2e-control = ["dep:axum"]
"#;

    assert_eq!(
        default_features(manifest),
        vec!["custom-protocol".to_string(), "other".to_string()]
    );
}

fn release_workflow_lines() -> Vec<String> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(".github/workflows/release.yml");
    std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("could not read {}: {}", path.display(), e))
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .map(str::to_string)
        .collect()
}

#[test]
fn the_release_workflow_turns_the_debug_features_on_for_a_tag_with_a_hyphen_only() {
    let for_a_beta_only = "${{ contains(needs.prepare.outputs.tag, '-') && format(";
    let lines = release_workflow_lines();

    assert!(lines.iter().any(|line| line.contains("cargo tauri build")));
    for line in lines {
        let line = line.replace("check-debug-remote.sh", "");
        let for_every_tag = line.split(for_a_beta_only).next().unwrap();
        for feature in ["debug-remote", "debug-tools", "e2e-control"] {
            assert!(!for_every_tag.contains(feature), "{line}");
        }
    }
}

#[test]
fn the_release_workflow_puts_the_element_picker_in_the_screen_for_a_tag_with_a_hyphen_only() {
    let settings: Vec<String> = release_workflow_lines()
        .into_iter()
        .filter(|line| line.contains("VITE_ELEMENT_GRAB"))
        .collect();

    assert_eq!(
        settings,
        ["VITE_ELEMENT_GRAB: ${{ contains(needs.prepare.outputs.tag, '-') && 'true' || '' }}"]
    );
}

#[test]
fn the_screen_loads_the_element_picker_only_in_development_or_when_the_build_asks_for_it() {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui/src/main.tsx");
    let main = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("could not read {}: {}", path.display(), e));

    assert_eq!(main.matches("lib/elementGrab").count(), 1);
    assert!(main.contains(
        "if (import.meta.env.DEV || import.meta.env.VITE_ELEMENT_GRAB === \"true\") {\n  void import(\"./lib/elementGrab\")"
    ));
}
