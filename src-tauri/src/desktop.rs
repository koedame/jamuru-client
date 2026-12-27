use std::ffi::OsStr;

/// The OS command that opens a folder in the file manager or an address in
/// the browser.
pub(crate) fn opener() -> &'static str {
    if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(target_os = "windows") {
        "explorer"
    } else {
        "xdg-open"
    }
}

pub(crate) fn open_with(opener: &str, target: impl AsRef<OsStr>) -> std::io::Result<()> {
    std::process::Command::new(opener)
        .arg(target)
        .spawn()
        .map(|_| ())
}
