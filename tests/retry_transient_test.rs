//! Guards `scripts/retry-transient.sh`: a command that failed on a download
//! that passes by itself is run again, and any other failure is not.
//!
//! The script runs for real. The command it runs is a stand-in that fails
//! with a given message for its first N runs and counts how often it ran.

use std::path::PathBuf;
use std::process::{Command, Output};

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Runs the script around a command that prints `message` and exits 1 on its
/// first `failures` runs, then succeeds. Returns the output and the number of
/// times the command ran.
fn run(message: &str, failures: u32, attempts: u32) -> (Output, u32) {
    let dir = tempfile::tempdir().unwrap();
    let command = dir.path().join("command");
    std::fs::write(
        &command,
        format!(
            r#"#!/usr/bin/env bash
count=$(cat "{count}" 2>/dev/null || echo 0)
count=$((count + 1))
echo "$count" > "{count}"
if [ "$count" -le {failures} ]; then
  echo "{message}" >&2
  exit 1
fi
echo built
"#,
            count = dir.path().join("count").display(),
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let output = Command::new("bash")
        .arg(repo_root().join("scripts/retry-transient.sh"))
        .arg(&command)
        .env("RETRY_ATTEMPTS", attempts.to_string())
        .env("RETRY_DELAY", "0")
        .output()
        .unwrap();
    let ran = std::fs::read_to_string(dir.path().join("count"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    (output, ran)
}

#[test]
fn when_the_command_passes_the_first_time_it_runs_once() {
    let (output, ran) = run("unused", 0, 4);
    assert!(output.status.success());
    assert_eq!(ran, 1);
}

#[test]
fn when_a_download_fails_with_a_504_and_then_passes_the_command_is_run_again() {
    let (output, ran) = run("failed to bundle project: http status: 504", 2, 4);
    assert!(output.status.success());
    assert_eq!(ran, 3);
    assert!(String::from_utf8_lossy(&output.stdout).contains("built"));
}

#[test]
fn when_the_download_keeps_failing_it_stops_after_the_attempts_and_keeps_the_exit_code() {
    let (output, ran) = run("failed to bundle project: http status: 504", 99, 3);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(ran, 3);
}

#[test]
fn when_the_failure_is_not_a_download_the_command_is_not_run_again() {
    let (output, ran) = run("error[E0425]: cannot find value `x` in this scope", 99, 4);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(ran, 1);
}

#[test]
fn when_the_failure_is_an_http_error_that_is_not_a_server_error_the_command_is_not_run_again() {
    let (_, ran) = run("failed to bundle project: http status: 404", 99, 4);
    assert_eq!(ran, 1);
}
