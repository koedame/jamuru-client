use std::net::{Ipv4Addr, Ipv6Addr};
use std::sync::Mutex;

const MASK: &str = "***";

/// Keys whose values must never reach the file.
const SECRET_KEYS: [&str; 4] = ["password", "passwd", "secret", "token"];

/// Set to `off` to write STUN/candidate addresses and audio device ids
/// unmasked, for when a NAT/LAN fallback bug needs the real values.
/// Default is to mask them: the file is the thing users are told to attach
/// to a bug report, most often a public GitHub issue.
pub const REDACT_ENV_VAR: &str = "JAMURU_LOG_REDACT";

pub(crate) fn redaction_enabled() -> bool {
    parse_redact_flag(std::env::var(REDACT_ENV_VAR).ok().as_deref())
}

fn parse_redact_flag(value: Option<&str>) -> bool {
    !value.is_some_and(|v| v.eq_ignore_ascii_case("off"))
}

/// `scheme://user:pass@host/x` -> `scheme://host/x`.
pub fn strip_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{}://{}", scheme, &rest[at + 1..]),
        None => url.to_string(),
    }
}

/// Replaces the value of every `password`, `passwd`, `secret` and `token` key
/// (`password=x`, `"roomPassword": "x"`, `?token=x`) with `***`.
///
/// The webview can print anything, including a room password inside an object
/// it logs. The file is the thing users send to someone else, so this is
/// applied where the text enters it. It recognises `key: value` and `key=value`
/// only: free text such as `password hunter2` is left alone, because masking
/// the word after "password" in every sentence would hide the messages this
/// file exists to keep. The desktop app has no way to enter a room password
/// today; this is here for when it does.
pub fn redact_secrets(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search_from = 0;
    while let Some(key_end) = next_secret_key_end(&lower, search_from) {
        match secret_value_range(text, key_end) {
            Some((start, end)) => {
                out.push_str(&text[copied..start]);
                out.push_str(MASK);
                copied = end;
                search_from = end;
            }
            None => search_from = key_end,
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn next_secret_key_end(lower: &str, from: usize) -> Option<usize> {
    SECRET_KEYS
        .iter()
        .filter_map(|key| lower[from..].find(key).map(|at| from + at + key.len()))
        .min()
}

/// Where the value of a secret key sits, given the end of the key.
fn secret_value_range(text: &str, key_end: usize) -> Option<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut i = key_end;
    // The rest of the name (`password_hash`, `roomPasswordConfirm`) and the
    // closing quote of a JSON key.
    while i < bytes.len()
        && (bytes[i].is_ascii_alphanumeric()
            || matches!(bytes[i], b'_' | b'-' | b'"' | b'\'' | b'\\'))
    {
        i += 1;
    }
    while bytes.get(i) == Some(&b' ') {
        i += 1;
    }
    if !matches!(bytes.get(i), Some(b':' | b'=')) {
        return None;
    }
    i += 1;
    while bytes.get(i) == Some(&b' ') {
        i += 1;
    }

    let (start, end) = match bytes.get(i) {
        Some(&quote) if quote == b'"' || quote == b'\'' => {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != quote {
                end += if bytes[end] == b'\\' { 2 } else { 1 };
            }
            (start, end.min(bytes.len()))
        }
        _ => {
            let mut end = i;
            while end < bytes.len()
                && !matches!(
                    bytes[end],
                    b' ' | b',' | b';' | b'&' | b')' | b'}' | b']' | b'\n'
                )
            {
                end += 1;
            }
            (i, end)
        }
    };
    (start < end).then_some((start, end))
}

/// Masks IPv4 and IPv6 literals anywhere in a rendered log line: the last
/// IPv4 octet, and the IPv6 interface identifier (the lower 64 bits, which
/// an EUI-64 link-local address derives from the network card's MAC
/// address). The network prefix and the port number survive, since NAT/LAN
/// fallback issues are diagnosed from whether the candidate is global, LAN
/// or link-local, not from the exact host part.
///
/// `enabled` is threaded in rather than read from the environment here so
/// this stays a pure function: [`redaction_enabled`] reads `JAMURU_LOG_REDACT`.
pub(super) fn redact_network_identifiers(text: &str, enabled: bool) -> String {
    if !enabled {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if let Some((len, replacement)) = match_ipv6(text, i).or_else(|| match_ipv4(text, i)) {
            out.push_str(&replacement);
            i += len;
        } else {
            let ch = text[i..]
                .chars()
                .next()
                .expect("i is a char boundary within text");
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn match_ipv4(text: &str, start: usize) -> Option<(usize, String)> {
    let end = run_end(text, start, |c| c.is_ascii_digit() || c == '.');
    let addr: Ipv4Addr = text[start..end].parse().ok()?;
    let o = addr.octets();
    Some((end - start, format!("{}.{}.{}.x", o[0], o[1], o[2])))
}

fn match_ipv6(text: &str, start: usize) -> Option<(usize, String)> {
    let end = run_end(text, start, |c| c.is_ascii_hexdigit() || c == ':');
    let candidate = &text[start..end];
    if candidate.matches(':').count() < 2 {
        // Rejects timestamps and other digit:digit text before it is even
        // parsed: a real IPv6 literal always has at least two colons.
        return None;
    }
    let addr: Ipv6Addr = candidate.parse().ok()?;
    let s = addr.segments();
    Some((
        end - start,
        format!("{:x}:{:x}:{:x}:{:x}:x:x:x:x", s[0], s[1], s[2], s[3]),
    ))
}

/// End of the maximal run of `pred`-matching chars starting at `start`
/// (which must be a char boundary).
fn run_end(text: &str, start: usize, pred: impl Fn(char) -> bool) -> usize {
    text[start..]
        .char_indices()
        .find(|(_, c)| !pred(*c))
        .map(|(i, _)| start + i)
        .unwrap_or(text.len())
}

/// What the app has learned about the people and rooms it is talking to, so
/// that the file can leave their values out wherever they turn up in a line.
/// The log sites do not have to know which of their arguments are
/// somebody's: a value registered here is replaced wherever it appears.
#[derive(Default)]
struct Known {
    /// Room IDs and invite codes, kept as the server wrote them.
    rooms: Vec<String>,
    /// Display names of everybody in the room, this app's own included. A
    /// name is replaced by `peer<n>`, `n` being its place in this list.
    names: Vec<String>,
    /// Device IDs and names with what to write instead.
    devices: Vec<(String, String)>,
}

static KNOWN: Mutex<Known> = Mutex::new(Known {
    rooms: Vec::new(),
    names: Vec::new(),
    devices: Vec::new(),
});

fn known() -> std::sync::MutexGuard<'static, Known> {
    KNOWN.lock().unwrap_or_else(|e| e.into_inner())
}

/// The shortest registered value that is replaced anywhere in a line. A one
/// character name would rewrite ordinary words.
const MIN_KNOWN_CHARS: usize = 2;

/// A room ID or an invite code that must not reach the file whole.
pub fn register_room(room_id: &str, invite_code: &str) {
    let mut known = known();
    for value in [room_id, invite_code] {
        if value.chars().count() >= MIN_KNOWN_CHARS && !known.rooms.iter().any(|r| r == value) {
            known.rooms.push(value.to_string());
        }
    }
}

/// A display name (the other participants' and this app's own).
pub fn register_participant_name(name: &str) {
    let name = name.trim();
    let mut known = known();
    if name.chars().count() >= MIN_KNOWN_CHARS && !known.names.iter().any(|n| n == name) {
        known.names.push(name.to_string());
    }
}

/// A device as the OS lists it. The raw ID and name are replaced by what
/// [`redact_device_id`] and [`redact_device_owner`] leave of them, wherever a
/// log site writes them.
pub fn register_device(id: &str, name: &str) {
    let mut known = known();
    let replacements = [
        (id, redact_device_id(id, true)),
        (name, redact_device_owner(name)),
    ];
    for (raw, masked) in replacements {
        if raw != masked
            && raw.chars().count() >= MIN_KNOWN_CHARS
            && !known.devices.iter().any(|(r, _)| r == raw)
        {
            known.devices.push((raw.to_string(), masked));
        }
    }
}

/// Keeps the first two characters of an invite code or a room ID.
fn shorten_room(value: &str) -> String {
    let head: String = value.chars().take(2).collect();
    format!("{}***", head)
}

/// `text` with every `needle` replaced. A needle made of ASCII letters and
/// digits only matches as a whole word, so that the name `ann` does not
/// rewrite `channel`.
fn replace_known(text: &str, needle: &str, replacement: &str) -> String {
    let whole_word = needle.chars().all(|c| c.is_ascii_alphanumeric());
    if !whole_word {
        return text.replace(needle, replacement);
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(needle) {
        let before = rest[..at].chars().next_back();
        let after = rest[at + needle.len()..].chars().next();
        let inside_word =
            before.is_some_and(char::is_alphanumeric) || after.is_some_and(char::is_alphanumeric);
        out.push_str(&rest[..at]);
        out.push_str(if inside_word { needle } else { replacement });
        rest = &rest[at + needle.len()..];
    }
    out.push_str(rest);
    out
}

/// Leaves out what identifies a person from a rendered log line: the display
/// names, room IDs and invite codes the app has registered, the peer IDs
/// (UUIDs; the first four characters survive) and the user name in a home
/// folder path (`/Users/taro/Library` -> `~/Library`). What is diagnosed from
/// is the kind, the version and the shape of a value, never whose it is.
///
/// `enabled` is threaded in as in [`redact_network_identifiers`].
pub(super) fn redact_personal_identifiers(text: &str, enabled: bool) -> String {
    if !enabled {
        return text.to_string();
    }
    let known = known();
    apply_known(text, &known)
}

fn apply_known(text: &str, known: &Known) -> String {
    let mut out = text.to_string();
    // Longest first: a name that contains another one is replaced whole.
    let mut names: Vec<(usize, &String)> = known.names.iter().enumerate().collect();
    names.sort_by_key(|(_, name)| std::cmp::Reverse(name.len()));
    for (index, name) in names {
        out = replace_known(&out, name, &format!("peer{}", index + 1));
    }
    for room in &known.rooms {
        out = replace_known(&out, room, &shorten_room(room));
    }
    for (raw, masked) in &known.devices {
        out = out.replace(raw.as_str(), masked);
    }
    redact_home_dir(&redact_device_identifiers(&redact_uuids(&out)))
}

fn redact_uuids(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i + 36 <= bytes.len() {
        let standalone = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if standalone
            && is_uuid(&bytes[i..i + 36])
            && !bytes.get(i + 36).is_some_and(u8::is_ascii_alphanumeric)
        {
            out.push_str(&text[copied..i]);
            out.push_str(&text[i..i + 4]);
            out.push('…');
            i += 36;
            copied = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// This installation's device identifier (26 base32 characters, the one the
/// app presents to the signaling server): its first four characters stay.
fn redact_device_identifiers(text: &str) -> String {
    const LEN: usize = 26;
    let bytes = text.as_bytes();
    let is_base32 = |b: &u8| b.is_ascii_uppercase() || (b'2'..=b'7').contains(b);
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut i = 0;
    while i + LEN <= bytes.len() {
        let standalone = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if standalone
            && bytes[i..i + LEN].iter().all(is_base32)
            && !bytes.get(i + LEN).is_some_and(u8::is_ascii_alphanumeric)
        {
            out.push_str(&text[copied..i]);
            out.push_str(&text[i..i + 4]);
            out.push('…');
            i += LEN;
            copied = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn is_uuid(bytes: &[u8]) -> bool {
    bytes.iter().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => *b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

/// `/Users/<name>/`, `/home/<name>/` and `C:\Users\<name>\` to `~/`.
fn redact_home_dir(text: &str) -> String {
    // A Windows path written with `{:?}` has its separators doubled
    // (`C:\\Users\\<name>\\`); that form is looked for before the plain one.
    const MARKERS: [&str; 4] = ["/Users/", "/home/", "\\\\Users\\\\", "\\Users\\"];
    let mut out = text.to_string();
    for marker in MARKERS {
        let mut from = 0;
        while let Some(found) = out[from..].find(marker) {
            let at = from + found;
            let name_start = at + marker.len();
            // A Windows user name may hold a space; a macOS or Linux one does not.
            let windows = marker.starts_with('\\');
            let name_end = out[name_start..]
                .find(|c: char| {
                    matches!(c, '/' | '\\' | '"' | '\'' | ')' | '\n') || (!windows && c == ' ')
                })
                .map_or(out.len(), |n| name_start + n);
            if name_end == name_start {
                from = name_start;
                continue;
            }
            // The drive letter in front belongs to the path that is replaced.
            let bytes = out.as_bytes();
            let start = if marker.starts_with('\\')
                && at >= 2
                && bytes[at - 1] == b':'
                && bytes[at - 2].is_ascii_alphabetic()
            {
                at - 2
            } else {
                at
            };
            out.replace_range(start..name_end, "~");
            from = start + 1;
        }
    }
    out
}

/// The owner out of a device name: `Taro's AirPods` -> `***'s AirPods`,
/// `太郎のAirPods` -> `***のAirPods`. The device itself stays readable, since
/// what is diagnosed from is which product it is. Apple's own names for a
/// built-in device (`MacBook Proのスピーカー`) are not somebody's and stay.
pub(crate) fn redact_device_owner(name: &str) -> String {
    const PRODUCTS: [&str; 7] = [
        "macbook", "imac", "mac", "studio", "iphone", "ipad", "apple",
    ];
    for separator in ["'s ", "\u{2019}s ", "の"] {
        let Some((owner, rest)) = name.split_once(separator) else {
            continue;
        };
        let first_word = owner.split_whitespace().next().unwrap_or("").to_lowercase();
        if owner.is_empty() || rest.is_empty() || PRODUCTS.contains(&first_word.as_str()) {
            return name.to_string();
        }
        return format!("***{}{}", separator, rest);
    }
    name.to_string()
}

/// Reduces a cpal device id (`"{host}:{backend-specific value}"`, e.g.
/// `coreaudio:AppleUSBAudioEngine:Yamaha Corporation:AG06/AG03:20221310:1,2`
/// on macOS) to the product-looking segment, dropping the serial number and
/// channel counts the backend-specific value can embed. Strings that are
/// not colon-shaped (`"system default"`) are returned unchanged.
///
/// `enabled` is threaded in for the same reason as in
/// [`redact_network_identifiers`].
pub(crate) fn redact_device_id(raw: &str, enabled: bool) -> String {
    if !enabled {
        return raw.to_string();
    }
    let mut segments: Vec<&str> = raw.split(':').collect();
    if segments.len() < 2 {
        return redact_device_owner(raw);
    }
    while segments.len() > 1 && segments.last().is_some_and(|s| is_numeric_ish(s)) {
        segments.pop();
    }
    redact_device_owner(segments.last().copied().unwrap_or(raw))
}

fn is_numeric_ish(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit() || c == ',')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_is_in_a_camel_case_key_or_after_a_colon_the_value_is_masked() {
        assert_eq!(
            redact_secrets("roomPassword: abc123, other: 1"),
            "roomPassword: ***, other: 1"
        );
        assert_eq!(redact_secrets("?token=abc&room=1"), "?token=***&room=1");
    }

    #[test]
    fn text_has_no_secret_key_it_is_unchanged() {
        let text = "Connected in 120ms 接続しました has_password without value";
        assert_eq!(redact_secrets(text), text);
    }

    #[test]
    fn multibyte_text_surrounds_a_secret_the_value_is_masked_up_to_the_next_space() {
        // An unquoted value has no visible end in Japanese text, so everything
        // up to the next ASCII delimiter goes: too much is masked, never too little.
        assert_eq!(
            redact_secrets("参加できません password=あいう。 終わり"),
            "参加できません password=*** 終わり"
        );
    }

    #[test]
    fn a_global_ipv4_address_is_in_the_line_only_the_last_octet_is_masked() {
        let line =
            redact_network_identifiers("STUN discovered public address: 203.0.113.67:61711", true);

        assert_eq!(line, "STUN discovered public address: 203.0.113.x:61711");
    }

    #[test]
    fn a_lan_ipv4_address_is_in_the_line_it_is_still_recognisable_as_lan() {
        let line = redact_network_identifiers("Added host candidate: 192.168.1.186:61711", true);

        assert_eq!(line, "Added host candidate: 192.168.1.x:61711");
    }

    #[test]
    fn a_link_local_ipv6_address_is_in_the_line_the_eui_64_interface_id_is_masked() {
        let line = redact_network_identifiers(
            "Added host candidate: [fe80::4037:96ff:fee1:fcde]:61711",
            true,
        );

        assert_eq!(line, "Added host candidate: [fe80:0:0:0:x:x:x:x]:61711");
        assert!(!line.contains("4037"), "{}", line);
        assert!(!line.contains("fcde"), "{}", line);
    }

    #[test]
    fn text_has_no_address_the_line_is_unchanged() {
        let text = "Connected in 120ms buffer=128 sample_rate=48000";
        assert_eq!(redact_network_identifiers(text, true), text);
    }

    #[test]
    fn redaction_is_disabled_addresses_reach_the_line_unmasked() {
        let text = "STUN discovered public address: 203.0.113.67:61711";
        assert_eq!(redact_network_identifiers(text, false), text);
    }

    #[test]
    fn env_var_is_off_the_flag_parses_to_disabled() {
        assert!(!parse_redact_flag(Some("off")));
        assert!(!parse_redact_flag(Some("OFF")));
        assert!(parse_redact_flag(Some("trace")));
        assert!(parse_redact_flag(None));
    }

    #[test]
    fn a_device_id_holds_a_serial_number_only_the_product_name_survives() {
        let name = redact_device_id(
            "coreaudio:AppleUSBAudioEngine:Yamaha Corporation:AG06/AG03:20221310:1,2",
            true,
        );

        assert_eq!(name, "AG06/AG03");
    }

    #[test]
    fn device_id_is_the_system_default_placeholder_it_is_unchanged() {
        assert_eq!(redact_device_id("system default", true), "system default");
    }

    #[test]
    fn device_id_redaction_is_disabled_the_raw_id_survives() {
        let raw = "coreaudio:AppleUSBAudioEngine:Yamaha Corporation:AG06/AG03:20221310:1,2";
        assert_eq!(redact_device_id(raw, false), raw);
    }

    fn known_with(rooms: &[&str], names: &[&str]) -> Known {
        Known {
            rooms: rooms.iter().map(|r| r.to_string()).collect(),
            names: names.iter().map(|n| n.to_string()).collect(),
            devices: Vec::new(),
        }
    }

    #[test]
    fn a_room_id_or_invite_code_is_in_a_line_only_its_first_two_characters_survive() {
        let known = known_with(&["ABC234XYZ"], &[]);

        let line = apply_known("Created room ABC234XYZ as host", &known);

        assert_eq!(line, "Created room AB*** as host");
    }

    #[test]
    fn a_display_name_is_in_a_line_it_becomes_a_numbered_peer() {
        let known = known_with(&[], &["Taro", "花子"]);

        let line = apply_known("Taro joined; 花子さん left; Taro again", &known);

        assert_eq!(line, "peer1 joined; peer2さん left; peer1 again");
    }

    #[test]
    fn a_display_name_is_part_of_another_word_the_word_is_left_alone() {
        let known = known_with(&[], &["ann"]);

        let line = apply_known("channel 2, ann, Joann", &known);

        assert_eq!(line, "channel 2, peer1, Joann");
    }

    #[test]
    fn a_name_contains_another_name_the_longer_one_is_replaced_whole() {
        let known = known_with(&[], &["Taro", "Taro Yamada"]);

        let line = apply_known("Taro Yamada joined", &known);

        assert_eq!(line, "peer2 joined");
    }

    #[test]
    fn a_peer_id_is_in_a_line_only_its_first_four_characters_survive() {
        let known = known_with(&[], &[]);

        let line = apply_known(
            "Peer 3f2a9c10-7b1e-4d55-9a02-0c6d5e8f1a77 joined the room",
            &known,
        );

        assert_eq!(line, "Peer 3f2a… joined the room");
    }

    #[test]
    fn a_device_identifier_is_in_a_line_only_its_first_four_characters_survive() {
        let known = known_with(&[], &[]);

        let line = apply_known("this device is ZV552SMKNDGMD56IKZ5CGND4LQ (beta)", &known);

        assert_eq!(line, "this device is ZV55… (beta)");
    }

    #[test]
    fn text_that_only_looks_like_a_device_identifier_it_is_left_alone() {
        let known = known_with(&[], &[]);

        for text in [
            "ZV552SMKNDGMD56IKZ5CGND4L",
            "ZV552SMKNDGMD56IKZ5CGND4LQX",
            "zv552smkndgmd56ikz5cgnd4lq",
            "ZV552SMKNDGMD56IKZ5CGND4L1",
        ] {
            assert_eq!(apply_known(text, &known), text);
        }
    }

    #[test]
    fn text_that_only_looks_like_a_peer_id_it_is_left_alone() {
        let known = known_with(&[], &[]);

        for text in [
            "3f2a9c10-7b1e-4d55-9a02-0c6d5e8f1a7",
            "x3f2a9c10-7b1e-4d55-9a02-0c6d5e8f1a77",
            "3f2a9c10-7b1e-4d55-9a02-0c6d5e8f1a77f",
            "zzzzzzzz-7b1e-4d55-9a02-0c6d5e8f1a77",
        ] {
            assert_eq!(apply_known(text, &known), text);
        }
    }

    #[test]
    fn a_path_is_in_a_home_folder_the_user_name_becomes_a_tilde() {
        let known = known_with(&[], &[]);

        for (text, expected) in [
            (
                "log file: /Users/taro/Library/Logs/jp.jamuru/jamuru.log",
                "log file: ~/Library/Logs/jp.jamuru/jamuru.log",
            ),
            (
                "opened /home/taro/.config/jamuru",
                "opened ~/.config/jamuru",
            ),
            (
                "C:\\Users\\Taro Y\\AppData\\Roaming\\jamuru",
                "~\\AppData\\Roaming\\jamuru",
            ),
            ("/usr/lib/libasound.so", "/usr/lib/libasound.so"),
        ] {
            assert_eq!(apply_known(text, &known), expected, "{text}");
        }
    }

    #[test]
    fn a_windows_path_is_written_with_debug_formatting_the_user_name_becomes_a_tilde() {
        let known = known_with(&[], &[]);
        let path = std::path::Path::new("C:\\Users\\Taro Y\\AppData\\Roaming\\jamuru\\config.toml");

        let written = apply_known(&format!("{path:?} could not be used"), &known);

        assert!(!written.contains("Taro"), "{written}");
        assert!(written.starts_with("\"~\\\\AppData"), "{written}");
    }

    #[test]
    fn a_device_name_has_an_owner_the_owner_is_hidden_and_the_product_stays() {
        assert_eq!(
            redact_device_owner("Taro's AirPods Pro"),
            "***'s AirPods Pro"
        );
        assert_eq!(redact_device_owner("太郎のAirPods"), "***のAirPods");
        assert_eq!(redact_device_owner("Yamaha AG06/AG03"), "Yamaha AG06/AG03");
    }

    #[test]
    fn a_device_name_is_the_names_of_a_built_in_device_it_is_left_alone() {
        assert_eq!(
            redact_device_owner("MacBook Proのスピーカー"),
            "MacBook Proのスピーカー"
        );
        assert_eq!(redact_device_owner("iPhoneのマイク"), "iPhoneのマイク");
    }

    #[test]
    fn a_device_id_names_its_owner_the_owner_is_hidden_with_the_serial() {
        assert_eq!(
            redact_device_id("coreaudio:Taro's AirPods:20221310:1,2", true),
            "***'s AirPods"
        );
    }

    #[test]
    fn personal_redaction_is_turned_off_the_line_is_unchanged() {
        let line = "/Users/taro/x 3f2a9c10-7b1e-4d55-9a02-0c6d5e8f1a77";

        assert_eq!(redact_personal_identifiers(line, false), line);
    }

    #[test]
    fn a_registered_value_is_logged_the_line_in_the_file_does_not_hold_it() {
        register_room("QWE789RTY", "");
        register_participant_name("Registered Tester");
        register_device("coreaudio:Registered's Mic:99887766:1", "Registered's Mic");

        let line = redact_personal_identifiers(
            "room QWE789RTY, Registered Tester, coreaudio:Registered's Mic:99887766:1",
            true,
        );

        assert!(!line.contains("QWE789RTY"), "{line}");
        assert!(!line.contains("Registered Tester"), "{line}");
        assert!(!line.contains("99887766"), "{line}");
        assert!(line.contains("QW***"), "{line}");
    }

    #[test]
    fn a_device_is_logged_before_it_is_registered_the_line_in_the_file_holds_its_id() {
        let line = redact_personal_identifiers(
            "CoreAudio did not report the transport type of coreaudio:AA-BB-CC-DD-EE-FF:output",
            true,
        );

        assert!(line.contains("AA-BB-CC-DD-EE-FF"), "{line}");
    }

    #[test]
    fn server_url_has_credentials_the_summary_omits_them() {
        assert_eq!(
            strip_userinfo("https://user:pass@signal.example.com/ws?x=1"),
            "https://signal.example.com/ws?x=1"
        );
        assert_eq!(
            strip_userinfo("https://signal.example.com/a@b"),
            "https://signal.example.com/a@b"
        );
    }
}
