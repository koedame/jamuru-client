//! How the link to a peer came up: which kind of address carries it, how long
//! it took, and when the first audio arrived.
//!
//! The connection writes these once while it connects and receives; anyone
//! holding the handle from [`super::Connection::link_facts`] can read them at
//! any time. They exist for the usage log, which reports the kind of route and
//! two durations, never the peer's address.

use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;

/// Stored in a millisecond slot that has not been measured.
const NOT_MEASURED: u64 = u64::MAX;

/// What kind of address the audio goes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LinkRoute {
    /// A private, link-local or unique-local address: the peer is reached
    /// inside a local network.
    Lan,
    /// Any other address: the peer is reached through its public address.
    Public,
    /// This machine itself.
    Loopback,
}

impl LinkRoute {
    /// The kind of route that sending to `addr` is.
    pub fn of(addr: SocketAddr) -> Self {
        match addr.ip() {
            IpAddr::V4(ip) if ip.is_loopback() => Self::Loopback,
            IpAddr::V4(ip) if ip.is_private() || ip.is_link_local() => Self::Lan,
            IpAddr::V6(ip) if ip.is_loopback() => Self::Loopback,
            // fe80::/10 (link-local) and fc00::/7 (unique local)
            IpAddr::V6(ip) if (ip.segments()[0] & 0xffc0) == 0xfe80 => Self::Lan,
            IpAddr::V6(ip) if (ip.segments()[0] & 0xfe00) == 0xfc00 => Self::Lan,
            _ => Self::Public,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Self::Lan => 1,
            Self::Public => 2,
            Self::Loopback => 3,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Lan),
            2 => Some(Self::Public),
            3 => Some(Self::Loopback),
            _ => None,
        }
    }
}

/// How the peer came to publish the address the link runs on. It tells a link that rests on
/// a port the peer's router was asked to open from one that rests on what STUN saw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateOrigin {
    /// An address of one of the peer's own network interfaces
    Host,
    /// The public address a STUN server saw the peer's audio socket at
    Stun,
    /// A port the peer's router was asked to forward (UPnP) and agreed to
    RouterMapped,
}

impl CandidateOrigin {
    fn to_u8(self) -> u8 {
        match self {
            Self::Host => 1,
            Self::Stun => 2,
            Self::RouterMapped => 3,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Host),
            2 => Some(Self::Stun),
            3 => Some(Self::RouterMapped),
            _ => None,
        }
    }
}

/// The peer's addresses and how each came to be published.
pub type CandidateOrigins = Vec<(SocketAddr, CandidateOrigin)>;

/// Why the link runs on the address it does
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteReason {
    /// The address answered the connectivity check and was the nearest that did
    Answered,
    /// The peer offered one address: there was nothing to choose
    OnlyCandidate,
    /// Nothing answered the check, and the first public address was taken
    NoAnswerPublic,
    /// Nothing answered the check, and no public address could be sent to: the first that could
    NoAnswerFirst,
    /// The peer was heard from another address than the one in use, and the link went there
    Followed,
}

impl RouteReason {
    fn to_u8(self) -> u8 {
        match self {
            Self::Answered => 1,
            Self::OnlyCandidate => 2,
            Self::NoAnswerPublic => 3,
            Self::NoAnswerFirst => 4,
            Self::Followed => 5,
        }
    }

    fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Answered),
            2 => Some(Self::OnlyCandidate),
            3 => Some(Self::NoAnswerPublic),
            4 => Some(Self::NoAnswerFirst),
            5 => Some(Self::Followed),
            _ => None,
        }
    }
}

/// [`route_preference`] of the best kind of route: nothing can beat it.
pub(super) const NEAREST_ROUTE_PREFERENCE: u32 = 3;

/// How good a route to `addr` is expected to be, the higher the better: inside
/// a local network (3), any other address (2), through an overlay network such
/// as Tailscale (1). This ranks routes that cannot be timed (a peer that does
/// not answer the connectivity check's probes) and breaks ties between routes
/// whose round trips are alike. A peer on the same LAN is a hop away. A public
/// address that answers is a direct path across the NAT. An overlay that
/// answers may be a direct path too, but it may as well be a relay (Tailscale's
/// DERP), so it is never better than a public address that answers.
pub(super) fn route_preference(addr: SocketAddr) -> u32 {
    if is_overlay(addr.ip()) {
        return 1;
    }
    match LinkRoute::of(addr) {
        LinkRoute::Lan | LinkRoute::Loopback => NEAREST_ROUTE_PREFERENCE,
        LinkRoute::Public => 2,
    }
}

/// How much slower than a public address a route through an overlay is held to be when
/// the two are compared by round trip. An overlay that answers may be relayed (Tailscale's
/// DERP), and a relay can stall for seconds after a check that looked fine, so it has to be
/// clearly faster than the public address to be used, not merely level with it.
pub(super) const OVERLAY_HANDICAP: Duration = Duration::from_millis(10);

/// What is added to a round trip to `addr` before routes are compared:
/// [`OVERLAY_HANDICAP`] for an overlay address, nothing for any other.
pub(super) fn route_handicap(addr: SocketAddr) -> Duration {
    if is_overlay(addr.ip()) {
        OVERLAY_HANDICAP
    } else {
        Duration::ZERO
    }
}

/// Which of the peer's addresses a connection may use, when a developer pins it
/// with the `JAMJAM_ROUTE` environment variable. Without it the connection
/// measures every address and takes the nearest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RouteOverride {
    /// `lan`: addresses inside a local network
    Lan,
    /// `public`: addresses that are neither a LAN's nor an overlay's
    Public,
    /// `tailscale`: addresses in Tailscale's range
    Overlay,
    /// An IP address: that host, on any port
    Host(IpAddr),
}

impl RouteOverride {
    /// The route named by `JAMJAM_ROUTE`; `None` when it is unset or empty.
    /// A value that names nothing is an error, so a typo does not quietly
    /// leave the route unpinned.
    pub(super) fn from_env() -> Result<Option<Self>, String> {
        match std::env::var("JAMJAM_ROUTE") {
            Ok(value) if !value.trim().is_empty() => Self::parse(&value).map(Some),
            _ => Ok(None),
        }
    }

    fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        match value.to_ascii_lowercase().as_str() {
            "lan" => Ok(Self::Lan),
            "public" => Ok(Self::Public),
            "tailscale" | "overlay" => Ok(Self::Overlay),
            _ => value.parse::<IpAddr>().map(Self::Host).map_err(|_| {
                format!("JAMJAM_ROUTE={value:?} is none of lan, public, tailscale or an IP address")
            }),
        }
    }

    pub(super) fn allows(self, addr: SocketAddr) -> bool {
        match self {
            Self::Lan => route_preference(addr) == NEAREST_ROUTE_PREFERENCE,
            Self::Public => route_preference(addr) == 2,
            Self::Overlay => is_overlay(addr.ip()),
            Self::Host(ip) => addr.ip() == ip,
        }
    }
}

/// Whether `ip` is in the range Tailscale hands out: 100.64.0.0/10 (the
/// carrier-grade NAT space) or fd7a:115c:a1e0::/48.
fn is_overlay(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => ip.octets()[0] == 100 && (ip.octets()[1] & 0xc0) == 0x40,
        IpAddr::V6(ip) => ip.segments()[..3] == [0xfd7a, 0x115c, 0xa1e0],
    }
}

/// What has been learned about the link so far. A value that has not been
/// measured yet is `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LinkSnapshot {
    /// The kind of address the link went up on.
    pub route: Option<LinkRoute>,
    /// Whether that address was chosen because it answered a probe. `false`
    /// when the connection went up on an address that never answered (the
    /// only candidate, or the first one after no candidate answered in time).
    pub route_confirmed: Option<bool>,
    /// Milliseconds from starting to connect to the link going up.
    pub connect_ms: Option<u64>,
    /// Milliseconds from the link going up to the first audio packet.
    pub first_audio_ms: Option<u64>,
    /// Why the link runs on the address it does.
    pub route_reason: Option<RouteReason>,
    /// When the first packet went to the peer, in milliseconds since the Unix epoch. It is what
    /// two ends' first packets are put in order by: which went first and how far apart.
    pub first_sent_unix_ms: Option<u64>,
    /// When the first packet from the peer arrived, in milliseconds since the Unix epoch.
    pub first_heard_unix_ms: Option<u64>,
    /// When the check began, that is when this end had the peer's addresses, in milliseconds
    /// since the Unix epoch. The other times of the link are put in order against it.
    pub started_unix_ms: Option<u64>,
    /// Whether this end told the room its address just before the link started, so the peer
    /// learned of it only after this end learned of the peer's.
    pub advertised_before_link: bool,
    /// When the first keep-alive that opens this end's NAT went out, in milliseconds since the
    /// Unix epoch. `None` when none went out.
    pub opener_unix_ms: Option<u64>,
    /// How many private and how many other addresses the peer offered for the check.
    pub candidates_lan: u8,
    pub candidates_public: u8,
    /// Packets sent to an address of the peer other than the one in use.
    pub sent_to_other: u64,
    /// How many times the sending started over after a quiet while the peer was not heard.
    pub punch_tries: u32,
    /// Whether this end sent first in the latest of those tries.
    pub punched_first: Option<bool>,
    /// How many times the route moved to another address after the link went up.
    pub route_moves: u32,
    /// How the peer came to publish the address the link is on. `None` when the peer did not
    /// publish it as a candidate (an address it was heard from, or one it only gave the old way).
    pub route_origin: Option<CandidateOrigin>,
}

impl LinkSnapshot {
    /// Whether nothing has been measured, as before any connection.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The shared cells behind [`LinkSnapshot`].
#[derive(Debug)]
pub struct LinkFacts {
    route: AtomicU8,
    route_confirmed: AtomicBool,
    connect_ms: AtomicU64,
    first_audio_ms: AtomicU64,
    route_reason: AtomicU8,
    first_sent_unix_ms: AtomicU64,
    first_heard_unix_ms: AtomicU64,
    started_unix_ms: AtomicU64,
    advertised_before_link: AtomicBool,
    opener_unix_ms: AtomicU64,
    candidates_lan: AtomicU8,
    candidates_public: AtomicU8,
    sent_to_other: AtomicU64,
    punch_tries: AtomicU32,
    /// 0 = never punched again, 1 = second, 2 = first in the latest try
    punched_first: AtomicU8,
    route_moves: AtomicU32,
    /// 0 = not known, else [`CandidateOrigin::to_u8`]
    route_origin: AtomicU8,
    /// What the peer published, to say how the address in use came to be
    origins: Mutex<CandidateOrigins>,
    up_at: Mutex<Option<Instant>>,
}

/// Stores the time now in `cell` unless a time is there already.
fn first_time(cell: &AtomicU64) {
    let _ = cell.compare_exchange(
        NOT_MEASURED,
        unix_ms(),
        Ordering::Relaxed,
        Ordering::Relaxed,
    );
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX - 1))
}

impl LinkFacts {
    pub(crate) fn new() -> Self {
        Self {
            route: AtomicU8::new(0),
            route_confirmed: AtomicBool::new(false),
            connect_ms: AtomicU64::new(NOT_MEASURED),
            first_audio_ms: AtomicU64::new(NOT_MEASURED),
            route_reason: AtomicU8::new(0),
            first_sent_unix_ms: AtomicU64::new(NOT_MEASURED),
            first_heard_unix_ms: AtomicU64::new(NOT_MEASURED),
            started_unix_ms: AtomicU64::new(NOT_MEASURED),
            advertised_before_link: AtomicBool::new(false),
            opener_unix_ms: AtomicU64::new(NOT_MEASURED),
            candidates_lan: AtomicU8::new(0),
            candidates_public: AtomicU8::new(0),
            sent_to_other: AtomicU64::new(0),
            punch_tries: AtomicU32::new(0),
            punched_first: AtomicU8::new(0),
            route_moves: AtomicU32::new(0),
            route_origin: AtomicU8::new(0),
            origins: Mutex::new(Vec::new()),
            up_at: Mutex::new(None),
        }
    }

    /// What the peer published, before the link goes up: how each of its addresses came to be.
    pub fn set_candidate_origins(&self, origins: CandidateOrigins) {
        *self.origins.lock().unwrap_or_else(|e| e.into_inner()) = origins;
    }

    fn remember_origin_of(&self, addr: SocketAddr) {
        let origin = self
            .origins
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|(candidate, _)| *candidate == addr)
            .map(|(_, origin)| origin.to_u8());
        self.route_origin
            .store(origin.unwrap_or(0), Ordering::Relaxed);
    }

    /// The link went up on `addr`, `started` being when connecting began.
    pub(crate) fn link_up(&self, addr: SocketAddr, confirmed: bool, started: Instant) {
        let now = Instant::now();
        self.route
            .store(LinkRoute::of(addr).to_u8(), Ordering::Relaxed);
        self.route_confirmed.store(confirmed, Ordering::Relaxed);
        self.remember_origin_of(addr);
        self.connect_ms.store(
            u64::try_from(now.duration_since(started).as_millis()).unwrap_or(u64::MAX - 1),
            Ordering::Relaxed,
        );
        self.first_audio_ms.store(NOT_MEASURED, Ordering::Relaxed);
        *self.up_at.lock().unwrap() = Some(now);
    }

    /// The route moved to `addr` after the link went up. Nothing has answered
    /// there yet, and the connect time and first audio stay as they were.
    pub(crate) fn route_moved(&self, addr: SocketAddr) {
        self.route
            .store(LinkRoute::of(addr).to_u8(), Ordering::Relaxed);
        self.route_confirmed.store(false, Ordering::Relaxed);
        self.remember_origin_of(addr);
        self.route_moves.fetch_add(1, Ordering::Relaxed);
        self.chosen_because(RouteReason::Followed);
    }

    /// Why the link runs on the address it went up on.
    pub(crate) fn chosen_because(&self, reason: RouteReason) {
        self.route_reason.store(reason.to_u8(), Ordering::Relaxed);
    }

    /// The check is about to send to `candidates`, the peer's addresses.
    pub(crate) fn candidates_offered(&self, candidates: &[SocketAddr]) {
        let lan = candidates
            .iter()
            .filter(|addr| LinkRoute::of(**addr) == LinkRoute::Lan)
            .count();
        self.candidates_lan
            .store(u8::try_from(lan).unwrap_or(u8::MAX), Ordering::Relaxed);
        self.candidates_public.store(
            u8::try_from(candidates.len() - lan).unwrap_or(u8::MAX),
            Ordering::Relaxed,
        );
    }

    /// The check began, this end having the peer's addresses. Only the first time counts.
    pub(crate) fn check_started(&self) {
        first_time(&self.started_unix_ms);
    }

    /// This end told the room its address just before the link started.
    pub(crate) fn advertised_before_link(&self) {
        self.advertised_before_link.store(true, Ordering::Relaxed);
    }

    /// A keep-alive that opens this end's NAT went out. Only the first one counts.
    pub(crate) fn opener_sent(&self) {
        first_time(&self.opener_unix_ms);
    }

    /// A packet went to the peer. Only the first one counts.
    pub(crate) fn sent_first(&self) {
        let _ = self.first_sent_unix_ms.compare_exchange(
            NOT_MEASURED,
            unix_ms(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// A packet from the peer arrived. Only the first one counts.
    pub(crate) fn heard(&self) {
        let _ = self.first_heard_unix_ms.compare_exchange(
            NOT_MEASURED,
            unix_ms(),
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// A packet went to an address of the peer other than the one in use.
    pub(crate) fn sent_to_other(&self) {
        self.sent_to_other.fetch_add(1, Ordering::Relaxed);
    }

    /// The sending started over after a quiet, this end being first or second.
    pub(crate) fn punched_again(&self, first: bool) {
        self.punch_tries.fetch_add(1, Ordering::Relaxed);
        self.punched_first
            .store(if first { 2 } else { 1 }, Ordering::Relaxed);
    }

    /// An audio packet arrived. Only the first one since the link went up counts.
    pub(crate) fn audio_received(&self) {
        if self.first_audio_ms.load(Ordering::Relaxed) != NOT_MEASURED {
            return;
        }
        let Some(up_at) = *self.up_at.lock().unwrap() else {
            return;
        };
        let ms = u64::try_from(up_at.elapsed().as_millis()).unwrap_or(u64::MAX - 1);
        let _ = self.first_audio_ms.compare_exchange(
            NOT_MEASURED,
            ms,
            Ordering::Relaxed,
            Ordering::Relaxed,
        );
    }

    /// Reads what is known now.
    pub fn snapshot(&self) -> LinkSnapshot {
        let route = LinkRoute::from_u8(self.route.load(Ordering::Relaxed));
        let measured = |cell: &AtomicU64| {
            let ms = cell.load(Ordering::Relaxed);
            (ms != NOT_MEASURED).then_some(ms)
        };
        LinkSnapshot {
            route,
            route_confirmed: route.map(|_| self.route_confirmed.load(Ordering::Relaxed)),
            connect_ms: measured(&self.connect_ms),
            first_audio_ms: measured(&self.first_audio_ms),
            route_reason: RouteReason::from_u8(self.route_reason.load(Ordering::Relaxed)),
            first_sent_unix_ms: measured(&self.first_sent_unix_ms),
            first_heard_unix_ms: measured(&self.first_heard_unix_ms),
            started_unix_ms: measured(&self.started_unix_ms),
            advertised_before_link: self.advertised_before_link.load(Ordering::Relaxed),
            opener_unix_ms: measured(&self.opener_unix_ms),
            candidates_lan: self.candidates_lan.load(Ordering::Relaxed),
            candidates_public: self.candidates_public.load(Ordering::Relaxed),
            sent_to_other: self.sent_to_other.load(Ordering::Relaxed),
            punch_tries: self.punch_tries.load(Ordering::Relaxed),
            punched_first: match self.punched_first.load(Ordering::Relaxed) {
                0 => None,
                value => Some(value == 2),
            },
            route_moves: self.route_moves.load(Ordering::Relaxed),
            route_origin: route
                .and_then(|_| CandidateOrigin::from_u8(self.route_origin.load(Ordering::Relaxed))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn when_the_address_is_private_the_route_is_lan() {
        for text in [
            "192.168.1.20:5000",
            "10.0.0.5:5000",
            "172.16.4.9:5000",
            "169.254.3.4:5000",
            "[fe80::1]:5000",
            "[fd00::1]:5000",
        ] {
            assert_eq!(LinkRoute::of(addr(text)), LinkRoute::Lan, "{text}");
        }
    }

    #[test]
    fn when_the_address_is_public_the_route_is_public() {
        for text in ["203.0.113.7:5000", "8.8.8.8:5000", "[2001:db8::1]:5000"] {
            assert_eq!(LinkRoute::of(addr(text)), LinkRoute::Public, "{text}");
        }
    }

    #[test]
    fn when_the_address_is_this_machine_the_route_is_loopback() {
        assert_eq!(LinkRoute::of(addr("127.0.0.1:5000")), LinkRoute::Loopback);
        assert_eq!(LinkRoute::of(addr("[::1]:5000")), LinkRoute::Loopback);
    }

    #[test]
    fn when_the_address_is_on_the_lan_it_is_preferred_to_an_overlay_and_to_a_public_one() {
        let lan = route_preference(addr("192.168.1.20:5000"));
        let overlay = route_preference(addr("100.68.50.7:5000"));
        let public = route_preference(addr("203.0.113.7:5000"));

        assert!(lan > public, "{lan} > {public}");
        assert!(lan > overlay, "{lan} > {overlay}");
    }

    #[test]
    fn when_a_public_address_and_a_tailscale_address_both_answer_the_public_one_is_preferred() {
        let overlay = route_preference(addr("100.68.50.7:5000"));
        let public = route_preference(addr("203.0.113.7:5000"));
        let public_v6 = route_preference(addr("[2001:db8::7]:5000"));

        assert!(public > overlay, "{public} > {overlay}");
        assert!(public_v6 > overlay, "{public_v6} > {overlay}");
    }

    #[test]
    fn when_the_address_is_a_tailscale_one_its_round_trip_is_held_to_be_longer_than_any_others() {
        assert_eq!(route_handicap(addr("100.68.50.7:5000")), OVERLAY_HANDICAP);
        assert_eq!(route_handicap(addr("203.0.113.7:5000")), Duration::ZERO);
        assert_eq!(route_handicap(addr("192.168.1.20:5000")), Duration::ZERO);
    }

    #[test]
    fn when_the_address_is_in_the_tailscale_range_it_is_an_overlay_in_both_families() {
        for text in [
            "100.64.0.1:5000",
            "100.127.255.254:5000",
            "[fd7a:115c:a1e0::1]:5000",
        ] {
            assert_eq!(route_preference(addr(text)), 1, "{text}");
        }
        for text in ["100.63.255.255:5000", "100.128.0.1:5000", "[fd00::1]:5000"] {
            assert_ne!(route_preference(addr(text)), 1, "{text}");
        }
    }

    #[test]
    fn when_a_route_is_pinned_only_the_addresses_of_that_kind_are_allowed() {
        let lan = addr("192.168.1.20:5000");
        let overlay = addr("100.68.50.7:5000");
        let public = addr("203.0.113.7:5000");

        assert!(RouteOverride::Lan.allows(lan));
        assert!(!RouteOverride::Lan.allows(overlay) && !RouteOverride::Lan.allows(public));
        assert!(RouteOverride::Overlay.allows(overlay));
        assert!(!RouteOverride::Overlay.allows(lan) && !RouteOverride::Overlay.allows(public));
        assert!(RouteOverride::Public.allows(public));
        assert!(!RouteOverride::Public.allows(lan) && !RouteOverride::Public.allows(overlay));
        assert!(RouteOverride::Host(public.ip()).allows(addr("203.0.113.7:6000")));
        assert!(!RouteOverride::Host(public.ip()).allows(lan));
    }

    #[test]
    fn when_the_pinned_route_is_written_in_any_case_or_as_an_address_it_is_read() {
        assert_eq!(RouteOverride::parse(" LAN "), Ok(RouteOverride::Lan));
        assert_eq!(
            RouteOverride::parse("Tailscale"),
            Ok(RouteOverride::Overlay)
        );
        assert_eq!(RouteOverride::parse("public"), Ok(RouteOverride::Public));
        assert_eq!(
            RouteOverride::parse("203.0.113.7"),
            Ok(RouteOverride::Host("203.0.113.7".parse().unwrap()))
        );
    }

    #[test]
    fn when_the_pinned_route_names_nothing_it_is_an_error() {
        assert!(RouteOverride::parse("wifi").is_err());
    }

    #[test]
    fn when_nothing_has_connected_the_snapshot_is_empty() {
        assert!(LinkFacts::new().snapshot().is_empty());
    }

    #[test]
    fn when_the_link_goes_up_the_route_and_connect_time_are_known_but_not_the_first_audio() {
        let facts = LinkFacts::new();
        facts.link_up(addr("192.168.1.20:5000"), true, Instant::now());

        let snapshot = facts.snapshot();
        assert_eq!(snapshot.route, Some(LinkRoute::Lan));
        assert_eq!(snapshot.route_confirmed, Some(true));
        assert!(snapshot.connect_ms.is_some());
        assert_eq!(snapshot.first_audio_ms, None);
    }

    #[test]
    fn when_the_check_sends_and_hears_the_first_times_and_the_candidate_kinds_are_kept() {
        let facts = LinkFacts::new();
        facts.candidates_offered(&[
            addr("192.168.1.20:5000"),
            addr("203.0.113.7:5000"),
            addr("203.0.113.7:5001"),
        ]);
        facts.sent_first();
        let first_sent = facts.snapshot().first_sent_unix_ms;
        facts.sent_first();
        facts.heard();
        let first_heard = facts.snapshot().first_heard_unix_ms;
        facts.heard();
        facts.sent_to_other();
        facts.sent_to_other();

        let snapshot = facts.snapshot();
        assert_eq!(
            (snapshot.candidates_lan, snapshot.candidates_public),
            (1, 2)
        );
        assert!(first_sent.is_some() && first_heard.is_some());
        assert_eq!(
            snapshot.first_sent_unix_ms, first_sent,
            "only the first counts"
        );
        assert_eq!(
            snapshot.first_heard_unix_ms, first_heard,
            "only the first counts"
        );
        assert_eq!(snapshot.sent_to_other, 2);
    }

    #[test]
    fn when_the_check_starts_and_the_nat_is_opened_the_times_and_the_order_of_telling_are_kept() {
        let facts = LinkFacts::new();
        assert_eq!(facts.snapshot().started_unix_ms, None);
        assert_eq!(facts.snapshot().opener_unix_ms, None);
        assert!(!facts.snapshot().advertised_before_link);

        facts.advertised_before_link();
        facts.check_started();
        let started = facts.snapshot().started_unix_ms;
        facts.opener_sent();
        let opener = facts.snapshot().opener_unix_ms;
        facts.sent_first();
        std::thread::sleep(std::time::Duration::from_millis(15));
        facts.check_started();
        facts.opener_sent();

        let snapshot = facts.snapshot();
        assert!(snapshot.advertised_before_link);
        assert!(started.is_some() && opener.is_some());
        assert_eq!(snapshot.started_unix_ms, started, "only the first counts");
        assert_eq!(snapshot.opener_unix_ms, opener, "only the first counts");
        assert!(
            started <= opener && opener <= snapshot.first_sent_unix_ms,
            "the order the packets went in is kept: {snapshot:?}"
        );
    }

    #[test]
    fn when_the_sending_starts_over_the_tries_and_the_order_are_kept() {
        let facts = LinkFacts::new();
        assert_eq!(facts.snapshot().punched_first, None);

        facts.punched_again(true);
        assert_eq!(facts.snapshot().punched_first, Some(true));
        facts.punched_again(false);

        let snapshot = facts.snapshot();
        assert_eq!(snapshot.punch_tries, 2);
        assert_eq!(snapshot.punched_first, Some(false));
    }

    #[test]
    fn when_the_route_is_chosen_the_reason_is_kept_and_a_move_says_followed() {
        let facts = LinkFacts::new();
        facts.link_up(addr("203.0.113.7:5000"), false, Instant::now());
        facts.chosen_because(RouteReason::NoAnswerPublic);
        assert_eq!(
            facts.snapshot().route_reason,
            Some(RouteReason::NoAnswerPublic)
        );

        facts.route_moved(addr("203.0.113.8:5000"));

        assert_eq!(facts.snapshot().route_reason, Some(RouteReason::Followed));
    }

    #[test]
    fn when_the_route_moves_the_route_changes_and_connect_time_stays() {
        let facts = LinkFacts::new();
        facts.link_up(addr("192.168.1.20:5000"), true, Instant::now());
        let connect_ms = facts.snapshot().connect_ms;

        facts.route_moved(addr("203.0.113.7:5000"));

        let snapshot = facts.snapshot();
        assert_eq!(snapshot.route, Some(LinkRoute::Public));
        assert_eq!(snapshot.route_confirmed, Some(false));
        assert_eq!(snapshot.connect_ms, connect_ms);
        assert_eq!(snapshot.route_moves, 1);
    }

    #[test]
    fn when_audio_arrives_before_the_link_is_up_no_first_audio_time_is_kept() {
        let facts = LinkFacts::new();
        facts.audio_received();
        assert_eq!(facts.snapshot().first_audio_ms, None);
    }

    #[test]
    fn when_several_audio_packets_arrive_only_the_first_sets_the_time() {
        let facts = LinkFacts::new();
        facts.link_up(addr("203.0.113.7:5000"), false, Instant::now());
        facts.audio_received();
        let first = facts.snapshot().first_audio_ms;
        assert!(first.is_some());

        std::thread::sleep(std::time::Duration::from_millis(15));
        facts.audio_received();

        assert_eq!(facts.snapshot().first_audio_ms, first);
    }

    #[test]
    fn when_the_link_goes_up_again_the_first_audio_time_starts_over() {
        let facts = LinkFacts::new();
        facts.link_up(addr("203.0.113.7:5000"), false, Instant::now());
        facts.audio_received();

        facts.link_up(addr("192.168.1.20:5000"), true, Instant::now());

        let snapshot = facts.snapshot();
        assert_eq!(snapshot.route, Some(LinkRoute::Lan));
        assert_eq!(snapshot.first_audio_ms, None);
    }
}
