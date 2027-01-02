//! Where the app crashed, kept for the next launch.
//!
//! A panic cannot count on the network, so the hook writes a small file and
//! the next launch sends it. Only the place is kept - file, line, function.
//! The panic message is not, as it can carry paths, room codes or addresses.

use std::panic;
use std::path::Path;

use chrono::Utc;
use serde::{Deserialize, Serialize};

use super::collector::UsageReporter;
use super::event::{format_ts, Crash};
use super::install::{is_valid_launch, take_record, write_record, CRASH_FILE};

/// The crash record on disk.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct CrashFile {
    pub ts: String,
    /// The launch that crashed, so its `app_start` and this line can be joined.
    pub launch_id: String,
    pub app_version: String,
    pub file: String,
    pub line: u32,
    pub function: Option<String>,
}

impl CrashFile {
    /// The `crash` event, or `None` when the file names a place that is not
    /// a plain source location (a hand-edited file must not be a way to send
    /// free text).
    pub(crate) fn event(&self) -> Option<Crash> {
        Some(Crash {
            file: clean_file(&self.file)?,
            line: self.line,
            function: self.function.as_deref().and_then(clean_function),
        })
    }

    pub(crate) fn has_valid_ids(&self) -> bool {
        is_valid_launch(&self.launch_id, &self.app_version)
    }
}

pub(crate) fn write(dir: &Path, crash: &CrashFile) {
    write_record(dir, CRASH_FILE, crash);
}

/// Reads and removes the pending crash record.
pub(crate) fn take(dir: &Path) -> Option<CrashFile> {
    take_record(dir, CRASH_FILE)
}

/// The file as it may be sent: relative to the crate for our own code, the
/// bare file name for anything outside it (an absolute path names the user's
/// home directory).
fn clean_file(path: &str) -> Option<String> {
    let path = path.replace('\\', "/");
    let shown = if path.starts_with('/') || path.chars().nth(1) == Some(':') {
        path.rsplit('/').next()?.to_string()
    } else {
        path.trim_start_matches("./").to_string()
    };
    let ok = !shown.is_empty()
        && shown.len() <= 120
        && !shown.contains("..")
        && shown
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_./-".contains(&b));
    ok.then_some(shown)
}

/// A function path with only the characters the schema allows: the
/// `{{closure}}` marker and generic brackets are reduced to their letters.
fn clean_function(name: &str) -> Option<String> {
    let cleaned: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '<' | '>'))
        .take(200)
        .collect();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// The innermost frame of our own code in a captured backtrace, without the
/// hash the compiler appends.
fn function_from_backtrace(backtrace: &str) -> Option<String> {
    backtrace.lines().find_map(|line| {
        let (index, symbol) = line.trim().split_once(": ")?;
        if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let without_hash = match symbol.rsplit_once("::h") {
            Some((head, hash))
                if hash.len() == 16 && hash.bytes().all(|b| b.is_ascii_hexdigit()) =>
            {
                head
            }
            _ => symbol,
        };
        let name = plain_path(without_hash);
        let ours = name.starts_with("jamjam::") || name.starts_with("jamjam_app_lib::");
        (ours && !name.contains("::telemetry::")).then_some(name)
    })
}

fn plain_path(symbol: &str) -> String {
    let (owner, rest) = match symbol.strip_prefix('<') {
        Some(inner) => {
            let end = closing_bracket(inner).unwrap_or(inner.len());
            (&inner[..end], inner.get(end + 1..).unwrap_or(""))
        }
        None => ("", symbol),
    };
    let owner = without_generics(owner);
    let owner = owner.split(" as ").next().unwrap_or("");
    format!("{owner}{}", without_generics(rest))
        .replace("::::", "::")
        .trim_end_matches("::")
        .to_string()
}

fn closing_bracket(text: &str) -> Option<usize> {
    let mut depth = 0;
    let mut before = ' ';
    for (at, c) in text.char_indices() {
        let is_arrow = before == '-' && c == '>';
        match c {
            '<' => depth += 1,
            '>' if is_arrow => {}
            '>' if depth == 0 => return Some(at),
            '>' => depth -= 1,
            _ => {}
        }
        before = c;
    }
    None
}

fn without_generics(text: &str) -> String {
    let mut kept = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        kept.push_str(&rest[..open]);
        let inner = &rest[open + 1..];
        rest = closing_bracket(inner).map_or("", |end| &inner[end + 1..]);
    }
    kept + rest
}

/// Makes a panic leave a crash record, while the reporter is on. The hook
/// that was there before still runs, so the diagnostic log keeps its line.
pub(crate) fn install_hook(reporter: &UsageReporter) {
    let reporter = reporter.clone();
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if let (true, Some(dir), Some(location)) =
            (reporter.is_enabled(), reporter.state_dir(), info.location())
        {
            let backtrace = std::backtrace::Backtrace::force_capture().to_string();
            write(
                dir,
                &CrashFile {
                    ts: format_ts(Utc::now()),
                    launch_id: reporter.launch_id().to_string(),
                    app_version: reporter.app_version().to_string(),
                    file: location.file().to_string(),
                    line: location.line(),
                    function: function_from_backtrace(&backtrace),
                },
            );
        }
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_file_is_the_bare_name_when_the_path_is_absolute() {
        assert_eq!(
            clean_file("/home/alice/.cargo/registry/src/x/tokio-1/src/io.rs").as_deref(),
            Some("io.rs")
        );
        assert_eq!(
            clean_file(r"C:\Users\alice\.cargo\lib.rs").as_deref(),
            Some("lib.rs")
        );
    }

    #[test]
    fn the_file_stays_relative_when_it_is_in_the_crate() {
        assert_eq!(
            clean_file("src/network/connection.rs").as_deref(),
            Some("src/network/connection.rs")
        );
    }

    #[test]
    fn the_file_is_rejected_when_it_is_not_a_plain_path() {
        assert_eq!(clean_file("src/../secret.rs"), None);
        assert_eq!(clean_file("send me @ alice.rs"), None);
        assert_eq!(clean_file(""), None);
    }

    #[test]
    fn the_function_loses_the_compiler_hash_and_the_closure_braces() {
        let backtrace = "   0: std::panicking::begin_panic\n   \
                         1: jamjam::network::connection::poll::{{closure}}::h0123456789abcdef\n             \
                         at ./src/network/connection.rs:10:5\n";
        let function = function_from_backtrace(backtrace).unwrap();
        assert_eq!(function, "jamjam::network::connection::poll::{{closure}}");
        assert_eq!(
            clean_function(&function).as_deref(),
            Some("jamjam::network::connection::poll::closure")
        );
    }

    #[test]
    fn the_function_is_named_when_the_symbol_puts_its_type_in_brackets() {
        for (symbol, expected) in [
            (
                "<jamjam::audio::Resampler>::process::<jamjam::cli::run::{{closure}}>",
                "jamjam::audio::Resampler::process",
            ),
            (
                "<jamjam::audio::Ring<f32> as core::ops::drop::Drop>::drop::h0123456789abcdef",
                "jamjam::audio::Ring::drop",
            ),
            (
                "<jamjam::audio::Tap<fn(u8) -> u8>>::push::{{closure}}",
                "jamjam::audio::Tap::push::{{closure}}",
            ),
            (
                "jamjam::audio::mix::<f32>::{{closure}}",
                "jamjam::audio::mix::{{closure}}",
            ),
        ] {
            assert_eq!(
                function_from_backtrace(&format!("   3: {symbol}\n")).as_deref(),
                Some(expected),
                "{symbol}"
            );
        }
    }

    #[test]
    fn the_function_is_not_ours_when_our_name_is_only_a_type_argument() {
        for symbol in [
            "<core::option::Option<jamjam::audio::Ring>>::unwrap",
            "core::ptr::drop_in_place::<jamjam::audio::Ring>",
            "<alloc::vec::Vec<u8> as jamjam::audio::Sink>::push",
            "<jamjam::telemetry::crash::Hook>::run::<u8>",
        ] {
            assert_eq!(
                function_from_backtrace(&format!("   3: {symbol}\n")),
                None,
                "{symbol}"
            );
        }
    }

    #[test]
    fn the_function_is_none_when_no_frame_is_ours() {
        assert_eq!(
            function_from_backtrace("   0: std::panicking::begin_panic\n   1: main\n"),
            None
        );
    }
}
