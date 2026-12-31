use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

const REVIEWED_TREE: &str = "5d6fa2682ea17fc9c948aa960835cbdfe69b8eae9b3a9245c6265f77ab028b4b";

fn cpal_entries(lockfile: &str) -> Vec<String> {
    let path = format!("{}/{lockfile}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(&path).unwrap_or_else(|error| panic!("{path}: {error}"));
    text.split("[[package]]")
        .filter(|entry| entry.lines().any(|line| line == "name = \"cpal\""))
        .map(str::to_owned)
        .collect()
}

#[test]
fn every_lockfile_builds_cpal_from_the_vendored_copy() {
    for lockfile in ["Cargo.lock", "src-tauri/Cargo.lock", "tests/e2e/Cargo.lock"] {
        let entries = cpal_entries(lockfile);

        assert_eq!(entries.len(), 1, "{lockfile} should list cpal once");
        assert!(
            !entries[0].contains("source = "),
            "{lockfile} takes cpal from a registry, so the change in vendor/cpal is not built. \
             See vendor/README.md."
        );
    }
}

#[test]
fn the_vendored_cpal_is_the_copy_that_was_reviewed() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor/cpal");
    let mut files = Vec::new();
    collect_files(&root, "", &mut files);
    files.retain(|(name, _)| name != "Cargo.lock");
    files.sort();

    let mut manifest = String::new();
    for (name, path) in &files {
        let bytes = std::fs::read(path).unwrap_or_else(|error| panic!("{name}: {error}"));
        manifest.push_str(&format!("{} {name}\n", sha256_hex(&bytes)));
    }

    assert_eq!(
        sha256_hex(manifest.as_bytes()),
        REVIEWED_TREE,
        "vendor/cpal differs from the reviewed copy. See vendor/README.md."
    );
}

fn collect_files(directory: &Path, prefix: &str, files: &mut Vec<(String, PathBuf)>) {
    for entry in std::fs::read_dir(directory).expect("vendor/cpal is readable") {
        let entry = entry.expect("vendor/cpal is readable");
        let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
        if entry.path().is_dir() {
            collect_files(&entry.path(), &format!("{name}/"), files);
        } else {
            files.push((name, entry.path()));
        }
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}
