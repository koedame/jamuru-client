use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("git is needed");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

struct Tap {
    dir: tempfile::TempDir,
}

impl Tap {
    fn with_casks(casks: &[(&str, &str)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        git(
            root,
            &["init", "--quiet", "--bare", "-b", "main", "tap.git"],
        );
        git(root, &["clone", "--quiet", "tap.git", "tap"]);
        let tap = root.join("tap");
        git(&tap, &["config", "user.name", "test"]);
        git(&tap, &["config", "user.email", "test@example.com"]);
        std::fs::create_dir(tap.join("Casks")).unwrap();
        for (token, version) in casks {
            std::fs::write(tap.join(format!("Casks/{token}.rb")), cask(token, version)).unwrap();
        }
        git(&tap, &["add", "Casks"]);
        git(&tap, &["commit", "--quiet", "-m", "casks"]);
        git(&tap, &["push", "--quiet", "-u", "origin", "main"]);

        let gh = root.join("gh");
        std::fs::write(
            &gh,
            r#"#!/usr/bin/env bash
set -eu
state=$(dirname "$0")
[ "$1 $2" = "release list" ] || exit 2
cat "$state/releases"
"#,
        )
        .unwrap();
        Command::new("chmod").arg("+x").arg(&gh).status().unwrap();
        Self { dir }
    }

    fn published(&self, releases: &[&str]) {
        std::fs::write(self.dir.path().join("releases"), releases.join("\n") + "\n").unwrap();
    }

    fn publish(&self, tag: &str) -> Output {
        let token = if tag.contains('-') {
            "jamuru@beta"
        } else {
            "jamuru"
        };
        let generated = self.dir.path().join("cask.rb");
        std::fs::write(&generated, cask(token, &tag[1..])).unwrap();
        Command::new("bash")
            .arg("scripts/publish-cask.sh")
            .args([tag, token])
            .arg(&generated)
            .arg(self.dir.path().join("tap"))
            .current_dir(repo_root())
            .env("GH", self.dir.path().join("gh"))
            .env("GITHUB_REPOSITORY", "koedame/jamuru-client")
            .output()
            .expect("bash is needed to run scripts/publish-cask.sh")
    }

    fn cask(&self, token: &str) -> String {
        git(
            &self.dir.path().join("tap.git"),
            &["show", &format!("main:Casks/{token}.rb")],
        )
    }
}

fn cask(token: &str, version: &str) -> String {
    format!("cask \"{token}\" do\n  version \"{version}\"\nend")
}

#[test]
fn when_an_older_beta_is_run_again_after_a_newer_one_was_published_the_cask_is_kept() {
    let tap = Tap::with_casks(&[("jamuru@beta", "0.2.0-beta.10")]);
    tap.published(&["v0.2.0-beta.10", "v0.2.0-beta.9"]);

    let output = tap.publish("v0.2.0-beta.9");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        tap.cask("jamuru@beta"),
        cask("jamuru@beta", "0.2.0-beta.10")
    );
}

#[test]
fn when_a_newer_release_is_published_and_its_cask_is_not_written_yet_the_cask_is_kept() {
    let tap = Tap::with_casks(&[("jamuru@beta", "0.2.0-beta.8")]);
    tap.published(&["v0.2.0-beta.10", "v0.2.0-beta.8"]);

    let output = tap.publish("v0.2.0-beta.9");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(tap.cask("jamuru@beta"), cask("jamuru@beta", "0.2.0-beta.8"));
}

#[test]
fn when_the_newest_beta_is_published_the_cask_moves_to_it() {
    let tap = Tap::with_casks(&[("jamuru@beta", "0.2.0-beta.9")]);
    tap.published(&["v0.2.0-beta.10", "v0.2.0-beta.9"]);

    let output = tap.publish("v0.2.0-beta.10");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        tap.cask("jamuru@beta"),
        cask("jamuru@beta", "0.2.0-beta.10")
    );
}

#[test]
fn when_only_the_other_channel_has_a_newer_release_the_cask_is_written() {
    let tap = Tap::with_casks(&[("jamuru@beta", "0.1.0-beta.3")]);
    tap.published(&["v0.2.0", "v0.1.0-beta.4", "beta-channel"]);

    let output = tap.publish("v0.1.0-beta.4");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(tap.cask("jamuru@beta"), cask("jamuru@beta", "0.1.0-beta.4"));
}

#[test]
fn when_an_older_release_is_run_again_after_a_newer_one_was_published_the_cask_is_kept() {
    let tap = Tap::with_casks(&[("jamuru", "0.10.0")]);
    tap.published(&["v0.10.0", "v0.9.0"]);

    let output = tap.publish("v0.9.0");

    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(tap.cask("jamuru"), cask("jamuru", "0.10.0"));
}

#[test]
fn when_listing_the_releases_fails_the_cask_is_not_written() {
    let tap = Tap::with_casks(&[("jamuru@beta", "0.2.0-beta.10")]);

    let output = tap.publish("v0.2.0-beta.9");

    assert!(!output.status.success());
    assert_eq!(
        tap.cask("jamuru@beta"),
        cask("jamuru@beta", "0.2.0-beta.10")
    );
}
