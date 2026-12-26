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
    for lockfile in ["Cargo.lock", "src-tauri/Cargo.lock"] {
        let entries = cpal_entries(lockfile);

        assert_eq!(entries.len(), 1, "{lockfile} should list cpal once");
        assert!(
            !entries[0].contains("source = "),
            "{lockfile} takes cpal from a registry, so the change in vendor/cpal is not built. \
             See vendor/README.md."
        );
    }
}
