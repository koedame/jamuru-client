//! Signaling client and the messages it exchanges with the signaling server
//!
//! Handles room creation, peer discovery, and connection coordination.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::error::ProtocolError;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{
    connect_async_with_config, tungstenite::Error as WsError, tungstenite::Message,
};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::clock::{clock_skew_of_refusal, now_unix_secs};
use super::device_identity::DeviceIdentity;
use super::discovery::discover_signaling_url;
use super::dropout::CONNECTION_DEAD_AFTER;
use super::error::{NetworkError, SignalingFailure};
use super::link_facts::{route_preference, CandidateOrigin, CandidateOrigins};
use super::port_mapping::{self, PortMapping, PortMappingError, UpnpResult};
use super::transport::IpFamilies;
use crate::protocol::{MIN_PROTOCOL_VERSION, PROTOCOL_VERSION};
use crate::telemetry::{AppStart, AudioEnv};

/// The four `X-Device-*` handshake headers proving `identity` to a server,
/// signed for the current time.
pub(super) fn signed_device_headers(identity: &DeviceIdentity) -> [(&'static str, String); 4] {
    let timestamp = now_unix_secs();
    [
        (DEVICE_ID_HEADER, identity.device_id().to_string()),
        (DEVICE_PUBKEY_HEADER, identity.public_key_b64()),
        (DEVICE_SIGNATURE_HEADER, identity.sign_timestamp(timestamp)),
        (DEVICE_TIMESTAMP_HEADER, timestamp.to_string()),
    ]
}

/// Maximum peers per room
pub const MAX_PEERS_PER_ROOM: usize = 16;

/// How large one message from the signaling server may be, in bytes. The server takes at most
/// 16 KiB in one message, and a room lists every one of its [`MAX_PEERS_PER_ROOM`] peers from
/// what each of them sent, so what the room says is no more than 16 times that. A larger one
/// ends the connection as soon as its size is known, before the rest of it is read into
/// memory, where the library's own limit is 64 MiB.
pub const MAX_SIGNALING_MESSAGE_BYTES: usize = 512 * 1024;

/// The most addresses of one peer that the app sends to. The signaling server keeps a
/// peer to this many too, but the app does not rely on that: every address is probed,
/// then sent keep-alives for as long as the peer is silent.
pub const MAX_PEER_CANDIDATES: usize = 32;

/// How many ports besides the first one STUN saw are offered when the servers see the audio
/// socket at different ports: three ports tell a NAT that gives each destination a port from one
/// that gives them at random
const OTHER_VIEWS: usize = 2;

/// The feature an app announces when it creates or joins a room to say it
/// takes [`SignalingMessage::PeerMessage`]s. The server relays peer
/// messages only to apps that announced it, so an older app never receives
/// one, and lists each participant's features in its [`PeerInfo`].
pub const PEER_MESSAGE_FEATURE: &str = "peer_message";

/// WebSocket handshake headers carrying a client's device identity.
/// [`SignalingClient::connect`] always sends all four: the server
/// refuses a connection without them.
pub const DEVICE_ID_HEADER: &str = "x-device-id";
pub const DEVICE_PUBKEY_HEADER: &str = "x-device-pubkey";
pub const DEVICE_SIGNATURE_HEADER: &str = "x-device-signature";
pub const DEVICE_TIMESTAMP_HEADER: &str = "x-device-timestamp";

/// The type preference in the priority of an address the router was asked to forward. It is the
/// one thing that tells such a candidate from one STUN found, both being server reflexive on
/// the wire.
const PORT_MAPPED_TYPE_PREF: u32 = 110;

/// Address candidate type for ICE-like connection establishment
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CandidateType {
    /// Local address (highest priority for same network)
    Host,
    /// Server reflexive address (public IP via STUN)
    ServerReflexive,
}

/// A single address candidate for connection
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddressCandidate {
    /// The socket address
    pub address: SocketAddr,
    /// Type of candidate
    pub candidate_type: CandidateType,
    /// Priority (higher = better, RFC 5245 style)
    pub priority: u32,
}

impl AddressCandidate {
    /// How the address came to be published: an interface of the peer, what STUN saw, or a port
    /// its router forwards. Read from the priority, which tells the last two apart.
    pub fn origin(&self) -> CandidateOrigin {
        match self.candidate_type {
            CandidateType::Host => CandidateOrigin::Host,
            CandidateType::ServerReflexive if self.priority >> 24 == PORT_MAPPED_TYPE_PREF => {
                CandidateOrigin::RouterMapped
            }
            CandidateType::ServerReflexive => CandidateOrigin::Stun,
        }
    }

    /// Create a new host candidate
    pub fn host(address: SocketAddr) -> Self {
        // Host candidates have high priority. Among them the nearer route
        // wins (LAN, then the rest, then an overlay such as Tailscale, which may be
        // a relay when it is not a direct path): every
        // interface address used to tie, so the order a peer probed them in
        // was whatever order the OS listed the interfaces in.
        // IPv6 gets slightly higher priority than IPv4 (Happy Eyeballs)
        let type_pref: u32 = 126; // Host type preference
        let local_pref: u32 = route_preference(address) * 0x2000 + u32::from(address.is_ipv6());
        let priority = (type_pref << 24) | (local_pref << 8) | 255;

        Self {
            address,
            candidate_type: CandidateType::Host,
            priority,
        }
    }

    /// Create a candidate for an address the router forwards to this app because it was asked
    /// to (UPnP). On the wire it is a server reflexive candidate - a peer treats it
    /// as a public address to send to, whatever the way it was found - but ranked above the
    /// ones STUN found: a symmetric NAT gives STUN's address to the server alone, while a
    /// mapping the router was asked for takes anyone's packets.
    pub fn port_mapped(address: SocketAddr) -> Self {
        let type_pref: u32 = PORT_MAPPED_TYPE_PREF;
        let local_pref: u32 = 65534;
        let priority = (type_pref << 24) | (local_pref << 8) | 255;

        Self {
            address,
            candidate_type: CandidateType::ServerReflexive,
            priority,
        }
    }

    /// Create a new server reflexive candidate (from STUN)
    pub fn server_reflexive(address: SocketAddr) -> Self {
        // Server reflexive has lower priority than host
        let type_pref: u32 = 100;
        let local_pref: u32 = if address.is_ipv6() { 65535 } else { 65534 };
        let priority = (type_pref << 24) | (local_pref << 8) | 255;

        Self {
            address,
            candidate_type: CandidateType::ServerReflexive,
            priority,
        }
    }
}

/// Peer information with multiple address candidates
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerInfo {
    pub id: Uuid,
    pub name: String,
    /// All address candidates for this peer (sorted by priority)
    pub candidates: Vec<AddressCandidate>,
    /// Unix timestamp (seconds) when this peer joined the room.
    pub joined_at: u64,
    /// What the peer's app announced it can do beyond the base protocol
    /// (such as [`PEER_MESSAGE_FEATURE`]). Empty from an app that announces none.
    pub features: Vec<String>,
    /// The key the peer signs its half of the audio link's key exchange with, as
    /// [`crate::network::LinkIdentity::public_key`] gives it. The server relays what the
    /// peer told it. A participant who told it none is not listed.
    pub link_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<AudioVersions>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioVersions {
    pub version: u32,
    pub min_version: u32,
}

impl AudioVersions {
    pub const OURS: Self = Self {
        version: PROTOCOL_VERSION as u32,
        min_version: MIN_PROTOCOL_VERSION as u32,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AudioMismatch {
    TheyMustUpdate,
    YouMustUpdate,
}

pub fn audio_mismatch(ours: AudioVersions, theirs: Option<AudioVersions>) -> Option<AudioMismatch> {
    let theirs = theirs?;
    if theirs.version < ours.min_version {
        Some(AudioMismatch::TheyMustUpdate)
    } else if ours.version < theirs.min_version {
        Some(AudioMismatch::YouMustUpdate)
    } else {
        None
    }
}

impl PeerInfo {
    /// Whether the peer's app takes peer messages.
    pub fn takes_peer_messages(&self) -> bool {
        self.features.iter().any(|f| f == PEER_MESSAGE_FEATURE)
    }

    /// How each address the peer published came to be, for the addresses [`Self::get_sorted_candidates`]
    /// gives. An address the peer gave only the old way is not among them.
    pub fn candidate_origins(&self) -> CandidateOrigins {
        self.candidates
            .iter()
            .map(|c| (c.address, c.origin()))
            .collect()
    }

    /// Get all candidate addresses sorted by priority (highest first)
    pub fn get_sorted_candidates(&self) -> Vec<SocketAddr> {
        let mut candidates = self.candidates.clone();
        candidates.sort_by_key(|c| std::cmp::Reverse(c.priority));

        usable_candidates(candidates.into_iter().map(|c| c.address).collect())
    }
}

/// Whether the app may send to an address a peer published: one host and a port.
/// Loopback and private addresses are allowed, since a peer on the same machine or
/// LAN publishes exactly those.
fn is_sendable_candidate(addr: SocketAddr) -> bool {
    // An IPv4-mapped IPv6 address (`::ffff:224.0.0.1`) is sent to as the IPv4 one
    let ip = addr.ip().to_canonical();
    addr.port() != 0
        // A bind address (`0.0.0.0:port`) names no host: macOS refuses the send
        // (EHOSTUNREACH) and Linux delivers it to ourselves.
        && !ip.is_unspecified()
        && !ip.is_multicast()
        && ip != IpAddr::V4(Ipv4Addr::BROADCAST)
        // A link-local IPv6 address names a host only together with the interface it is on
        // (`fe80::1%en0`), which an address on the wire does not carry.
        && !is_v6_link_local(ip)
}

/// Whether `ip` is an IPv6 link-local address (`fe80::/10`)
fn is_v6_link_local(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xffc0) == 0xfe80)
}

/// Whether `ip` is an IPv6 global unicast address (`2000::/3`): one a host elsewhere on the
/// Internet can send to
fn is_v6_global(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(v6) if (v6.segments()[0] & 0xe000) == 0x2000)
}

/// The addresses of a peer to send to, in the order given: those that name one host,
/// each once, and no more than [`MAX_PEER_CANDIDATES`] of them
pub(super) fn usable_candidates(addrs: Vec<SocketAddr>) -> Vec<SocketAddr> {
    let mut usable: Vec<SocketAddr> = Vec::with_capacity(addrs.len().min(MAX_PEER_CANDIDATES));
    for addr in addrs {
        if usable.len() == MAX_PEER_CANDIDATES {
            break;
        }
        // An IPv4-mapped address and the IPv4 one are one host
        let addr = super::transport::canonical_addr(addr);
        if is_sendable_candidate(addr) && !usable.contains(&addr) {
            usable.push(addr);
        }
    }
    usable
}

/// Room information
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomInfo {
    pub id: String,
    pub name: String,
    pub peer_count: usize,
    pub max_peers: usize,
    pub has_password: bool,
    /// Invite code for easy room sharing
    pub invite_code: InviteCode,
    /// True for the room the server offers for trying a connection. The app
    /// shows a shortcut into it only when the server lists one, so which room
    /// that is - and whether there is one at all - is the server's to decide.
    ///
    /// Defaulted so a list from a server that predates this field parses, as
    /// a list with no such room.
    #[serde(default)]
    pub test_room: bool,
}

/// What the app tells the server about itself when it enters a room, for the
/// people who run the service to read. The server keeps it with the seat and
/// hands it to nobody else: it is not part of [`PeerInfo`], so the other
/// participants never receive it, and this app never reads it back.
///
/// Built from what the usage log already collects ([`AppStart`], [`AudioEnv`]),
/// so the display name and everything else [`crate::telemetry`] leaves out of
/// the settings is left out here too.
///
/// The server refuses a message whose `client_info` is outside its definition,
/// and a refused message is a room that cannot be entered, so every string is
/// cut to the length the definition allows ([`ClientInfo::new`]).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientInfo {
    pub app_version: String,
    pub os: String,
    pub arch: String,
    #[serde(flatten)]
    pub machine: AppStart,
    #[serde(flatten)]
    pub audio: AudioEnv,
}

/// The longest an app version or an OS version may be.
const MAX_VERSION_TEXT: usize = 32;
/// The longest a language or a WebView version may be.
const MAX_SHORT_TEXT: usize = 16;
/// The longest a device name, a device ID or a settings value may be.
const MAX_LONG_TEXT: usize = 128;
/// The most items of the settings file the server takes.
const MAX_SETTINGS: usize = 64;

impl ClientInfo {
    pub fn new(app_version: &str, mut machine: AppStart, mut audio: AudioEnv) -> Self {
        for (text, max) in [
            (&mut machine.os_version, MAX_VERSION_TEXT),
            (&mut machine.webview_version, MAX_SHORT_TEXT),
            (&mut machine.language, MAX_SHORT_TEXT),
            (&mut audio.input_id, MAX_LONG_TEXT),
            (&mut audio.output_id, MAX_LONG_TEXT),
        ] {
            if let Some(text) = text {
                cut(text, max);
            }
        }
        machine.settings = std::mem::take(&mut machine.settings)
            .into_iter()
            .filter(|(_, value)| {
                !matches!(value, serde_json::Value::String(s) if s.chars().count() > MAX_LONG_TEXT)
            })
            .take(MAX_SETTINGS)
            .collect();
        for device in [&mut audio.input, &mut audio.output].into_iter().flatten() {
            cut(&mut device.name, MAX_LONG_TEXT);
        }
        let mut app_version = app_version.to_string();
        cut(&mut app_version, MAX_VERSION_TEXT);
        Self {
            app_version,
            os: std::env::consts::OS.to_string(),
            arch: std::env::consts::ARCH.to_string(),
            machine,
            audio,
        }
    }
}

/// `text` shortened to at most `max` characters.
fn cut(text: &mut String, max: usize) {
    if let Some((end, _)) = text.char_indices().nth(max) {
        text.truncate(end);
    }
}

/// Signaling message types
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data")]
pub enum SignalingMessage {
    // Client -> Server
    CreateRoom {
        room_name: String,
        password: Option<String>,
        peer_name: String,
        /// What this app can do beyond the base protocol, told to the others
        /// in its [`PeerInfo`]. Left out when empty, as an older app does.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
        /// What this app is, for the server's operators. Left out by an app
        /// that has nothing to tell (the CLI). Never passed on to the others.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_info: Option<ClientInfo>,
        /// The public key this app signs its key exchanges with for as long as it is in the
        /// room, told to the others in its [`PeerInfo`].
        link_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio: Option<AudioVersions>,
    },
    JoinRoom {
        room_id: String,
        password: Option<String>,
        peer_name: String,
        /// As [`SignalingMessage::CreateRoom`]'s.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        features: Vec<String>,
        /// As [`SignalingMessage::CreateRoom`]'s.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        client_info: Option<ClientInfo>,
        /// As [`SignalingMessage::CreateRoom`]'s.
        link_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        audio: Option<AudioVersions>,
    },
    LeaveRoom,
    /// Update peer connection information with multiple candidates
    UpdatePeerInfo {
        /// All address candidates
        #[serde(default)]
        candidates: Vec<AddressCandidate>,
        /// The address the server checks against the connection it came in on (the room
        /// check), the best candidate's. `None` when there is none yet
        #[serde(default)]
        public_addr: Option<SocketAddr>,
    },
    ListRooms,
    /// Asks how long ago the server last heard from each of the other participants' connections.
    /// Answered with [`SignalingMessage::Presence`].
    GetPresence,

    // Server -> Client
    RoomCreated {
        room_id: String,
        peer_id: Uuid,
        /// Invite code for easy room sharing
        invite_code: InviteCode,
    },
    RoomJoined {
        room_id: String,
        peer_id: Uuid,
        /// The room's invite code, so every participant can share the room -
        /// not just whoever created it. Without it a client has nothing to
        /// show but the room's UUID, which is not a code anyone can join with.
        invite_code: InviteCode,
        peers: Vec<PeerInfo>,
    },
    PeerJoined {
        peer: PeerInfo,
    },
    PeerLeft {
        peer_id: Uuid,
    },
    PeerUpdated {
        peer: PeerInfo,
    },
    RoomList {
        rooms: Vec<RoomInfo>,
    },
    /// The participants of the asker's room, the asker included, each with how long ago the
    /// server last heard from their connection. A participant who is not listed is not in the room.
    Presence {
        peers: Vec<PeerPresence>,
    },
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        code: Option<String>,
    },

    // Chat messages
    /// Send a chat message to the room
    ChatMessage {
        sender_id: String,
        sender_name: String,
        content: String,
        timestamp: u64,
    },

    /// A message from one app to another in the same room, relayed by the
    /// server. Sent with `to` naming one participant, or without it
    /// for everyone in the room who takes peer messages (the sender too, when
    /// it announced that it takes them). It arrives with `from` and
    /// `from_name` set by the server to the sending participant, whatever the
    /// sender wrote there; a received one without `from` did not come through
    /// a server and is to be dropped. The server does not read `body` - what
    /// it means is between the apps - but it has to be a JSON object.
    ///
    /// Nothing comes back when the server does not deliver it (the addressee
    /// left, is in another room, or does not take peer messages): an exchange
    /// built on these messages cannot wait for an answer forever.
    PeerMessage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from: Option<Uuid>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_name: Option<String>,
        body: serde_json::Map<String, serde_json::Value>,
    },
}

/// One participant in a [`SignalingMessage::Presence`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerPresence {
    pub peer_id: Uuid,
    /// How long ago, in milliseconds, the server last heard a ping from their connection;
    /// `None` when it never has: an app that does not ping, or one that has only just come in.
    #[serde(default)]
    pub idle_ms: Option<u64>,
}

/// The text an app sends the server to show its connection is alive, and the server answers
/// without waking the room.
pub const PING_TEXT: &str = "ping";

/// What the server answers [`PING_TEXT`] with.
pub const PONG_TEXT: &str = "pong";

pub const REPLACED_CLOSE_REASON: &str = "Replaced by a newer connection of the same device";

/// Rustls 0.23 requires exactly one process-wide default `CryptoProvider`
/// and refuses to auto-select one when more than one crypto backend crate
/// is linked in. Rather than depend on which backends happen to be linked
/// into a given binary, every TLS entry point (such as
/// [`SignalingClient::connect`]) installs the provider explicitly before
/// first use. `Once`-guarded so calling it from multiple entry points in the
/// same process is harmless.
pub fn ensure_crypto_provider_installed() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

/// Characters used for invite code generation.
/// Excludes visually confusing characters: 0, O, I, 1, L
const INVITE_CODE_CHARS: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";

/// Length of an invite code. Must differ from the 8-character room ID, which
/// shares the join field with invite codes.
const INVITE_CODE_LENGTH: usize = 9;

/// A room's invite code: exactly [`INVITE_CODE_LENGTH`] upper-case characters
/// from the invite alphabet. There is no other way to make one than
/// [`InviteCode::generate`] or parsing, so a room cannot be given a code of
/// another shape - not by the server, not by a deployment's setting for its
/// own rooms.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct InviteCode(String);

/// The text was not a well-formed invite code.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InvalidInviteCode;

impl std::fmt::Display for InvalidInviteCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "not an invite code ({} characters from the invite alphabet)",
            INVITE_CODE_LENGTH
        )
    }
}

impl std::error::Error for InvalidInviteCode {}

impl InviteCode {
    /// Generate a code using readable characters.
    /// Uses characters A-H, J-N, P-Z, 2-9 (excludes 0, O, I, 1, L for readability).
    pub fn generate() -> Self {
        use rand::RngExt;
        let mut rng = rand::rng();
        Self(
            (0..INVITE_CODE_LENGTH)
                .map(|_| {
                    let idx = rng.random_range(0..INVITE_CODE_CHARS.len());
                    INVITE_CODE_CHARS[idx] as char
                })
                .collect(),
        )
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for InviteCode {
    type Err = InvalidInviteCode;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s.len() == INVITE_CODE_LENGTH && s.bytes().all(|b| INVITE_CODE_CHARS.contains(&b)) {
            Ok(Self(s.to_string()))
        } else {
            Err(InvalidInviteCode)
        }
    }
}

impl TryFrom<String> for InviteCode {
    type Error = InvalidInviteCode;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<InviteCode> for String {
    fn from(code: InviteCode) -> Self {
        code.0
    }
}

impl std::fmt::Display for InviteCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// URL scheme used by invite links (`jamuru://join/ABC234XYZ`)
pub const INVITE_URL_SCHEME: &str = "jamuru";

/// Path segment that identifies a join link
const INVITE_URL_PATH: &str = "join";

/// Build the invite URL for a room code
///
/// ```
/// use jamjam::network::invite_url;
/// assert_eq!(invite_url("ABC234XYZ"), "jamuru://join/ABC234XYZ");
/// ```
pub fn invite_url(invite_code: &str) -> String {
    format!(
        "{}://{}/{}",
        INVITE_URL_SCHEME, INVITE_URL_PATH, invite_code
    )
}

/// Extract the invite code from an invite URL
///
/// Returns `None` unless the URL uses the `jamuru` scheme, names the `join`
/// path, and carries a code that parses as an [`InviteCode`]. Rejecting a
/// malformed code here means the join attempt fails locally with a clear cause
/// rather than as a "room not found" from the server.
///
/// The code is upper-cased first, so a link that has been lower-cased in transit
/// still works. Nothing else about the input is normalised.
///
/// ```
/// use jamjam::network::parse_invite_url;
/// assert_eq!(parse_invite_url("jamuru://join/ABC234XYZ"), Some("ABC234XYZ".to_string()));
/// assert_eq!(parse_invite_url("https://example.com/join/ABC234XYZ"), None);
/// ```
pub fn parse_invite_url(url: &str) -> Option<String> {
    let prefix = format!("{}://{}/", INVITE_URL_SCHEME, INVITE_URL_PATH);
    let rest = url.trim().strip_prefix(&prefix)?;

    // Tolerate a trailing slash or query string, but nothing further down a path:
    // `jamuru://join/ABC234XYZ/extra` is not a code this function should guess at.
    let code = rest
        .split(['?', '#'])
        .next()
        .unwrap_or_default()
        .trim_end_matches('/');
    if code.contains('/') {
        return None;
    }

    let code = code.to_ascii_uppercase();
    if code.parse::<InviteCode>().is_ok() {
        Some(code)
    } else {
        None
    }
}

/// Signaling client for connecting to a signaling server
///
/// Knows the jamuru server, not the signaling server: [`Self::connect`] asks
/// the server where its signaling is (`GET /api/v1/signaling`) and connects
/// there, proving the device identity. There is no anonymous
/// connection.
pub struct SignalingClient {
    server_url: String,
    device_identity: Arc<DeviceIdentity>,
}

impl SignalingClient {
    /// A client for the jamuru server at `server_url` (`http://` or
    /// `https://`), connecting as `device_identity`.
    pub fn new(server_url: &str, device_identity: Arc<DeviceIdentity>) -> Self {
        ensure_crypto_provider_installed();
        Self {
            server_url: server_url.to_string(),
            device_identity,
        }
    }

    /// The jamuru server this client asks for the signaling server.
    pub fn server_url(&self) -> &str {
        &self.server_url
    }

    /// Asks the server where its signaling is, then connects there with the
    /// four `X-Device-*` headers on the handshake.
    pub async fn connect(&self) -> Result<SignalingConnection, NetworkError> {
        let signaling_url = discover_signaling_url(&self.server_url).await?;
        let mut request = signaling_url
            .as_str()
            .into_client_request()
            .map_err(|e| NetworkError::SignalingError(format!("Invalid signaling URL: {}", e)))?;
        for (name, value) in signed_device_headers(&self.device_identity) {
            let header_value = value.parse().map_err(|e| {
                NetworkError::SignalingError(format!("Invalid {} header: {}", name, e))
            })?;
            request.headers_mut().insert(name, header_value);
        }
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_SIGNALING_MESSAGE_BYTES))
            .max_frame_size(Some(MAX_SIGNALING_MESSAGE_BYTES));
        let (ws_stream, _) = connect_async_with_config(request, Some(config), false)
            .await
            .map_err(|e| {
                use tokio_tungstenite::tungstenite::Error as WsError;
                if let WsError::Http(response) = &e {
                    let date = response.headers().get("date").and_then(|v| v.to_str().ok());
                    if let Some(skew) = clock_skew_of_refusal(response.status().as_u16(), date) {
                        return skew;
                    }
                }
                let failure = match &e {
                    WsError::Http(response) => {
                        SignalingFailure::of_status(response.status().as_u16())
                    }
                    WsError::Tls(_) => SignalingFailure::Tls,
                    WsError::Io(io) => SignalingFailure::of_error(io),
                    _ => SignalingFailure::Other,
                };
                NetworkError::SignalingUnreachable {
                    failure,
                    message: format!("Connect failed: {}", e),
                }
            })?;

        debug!("Connected to signaling server: {}", signaling_url);

        Ok(SignalingConnection {
            ws_stream,
            last_heard: Instant::now(),
        })
    }
}

/// An active connection to the signaling server
pub struct SignalingConnection {
    ws_stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    /// When anything last came in over the connection: a message, an answer to a ping.
    last_heard: Instant,
}

impl SignalingConnection {
    /// How long nothing has come in over the connection. The server answers a ping at once, so
    /// a connection that is quiet for longer than a ping is late is not carrying anything.
    pub fn quiet_for(&self) -> Duration {
        self.last_heard.elapsed()
    }

    pub fn is_dead(&self) -> bool {
        self.quiet_for() > CONNECTION_DEAD_AFTER
    }

    pub async fn recv_within(
        &mut self,
        wait: Duration,
    ) -> Option<Result<SignalingMessage, NetworkError>> {
        match tokio::time::timeout(wait, self.recv()).await {
            Ok(received) => Some(received),
            Err(_) if self.is_dead() => Some(Err(NetworkError::SignalingError(format!(
                "No answer from the server for {} s",
                self.quiet_for().as_secs()
            )))),
            Err(_) => None,
        }
    }

    pub async fn keep_alive(&mut self, in_room: bool) -> Result<(), NetworkError> {
        if in_room {
            self.send_ping().await
        } else {
            self.send_frame_ping().await
        }
    }

    /// Send a message to the server
    pub async fn send(&mut self, msg: SignalingMessage) -> Result<(), NetworkError> {
        let json = serde_json::to_string(&msg)
            .map_err(|e| NetworkError::SignalingError(format!("Serialize failed: {}", e)))?;

        self.ws_stream
            .send(Message::Text(json.into()))
            .await
            .map_err(|e| NetworkError::SignalingError(format!("Send failed: {}", e)))?;

        Ok(())
    }

    /// Sends a WebSocket ping frame, which the server's runtime answers at once and which costs
    /// the server nothing. For a connection that is not in a room, where there is nothing to tell
    /// the others; see [`Self::send_ping`] for one that is.
    pub async fn send_frame_ping(&mut self) -> Result<(), NetworkError> {
        self.ws_stream
            .send(Message::Ping(Vec::new().into()))
            .await
            .map_err(|e| NetworkError::SignalingError(format!("Ping failed: {}", e)))?;
        Ok(())
    }

    /// Sends the server a ping, which it answers at once ([`PONG_TEXT`]). `recv()` only puts
    /// bytes on the wire when there is a message to relay, so a client that is merely listening
    /// (connected to the server but not yet in a room, or in a quiet room) can go silent long
    /// enough to hit an edge/proxy idle timeout. The host calls this on a timer to keep the
    /// connection alive regardless of application traffic, and the answer shows the connection
    /// is carrying something both ways ([`Self::quiet_for`]). The server also keeps when it last
    /// heard one, and tells the others in the room.
    pub async fn send_ping(&mut self) -> Result<(), NetworkError> {
        self.ws_stream
            .send(Message::Text(PING_TEXT.into()))
            .await
            .map_err(|e| NetworkError::SignalingError(format!("Ping failed: {}", e)))?;
        Ok(())
    }

    /// Receive a message from the server
    ///
    /// A message whose `type` this client does not know is skipped: the
    /// server may have gained a message type after this client was built, and
    /// failing here would make every such message look like a lost connection
    /// to an app that is already installed. A known type that does not parse
    /// is still an error - that is a real incompatibility, not a newer message.
    pub async fn recv(&mut self) -> Result<SignalingMessage, NetworkError> {
        loop {
            let frame = self.ws_stream.next().await;
            if matches!(frame, Some(Ok(_))) {
                self.last_heard = Instant::now();
            }
            match frame {
                Some(Ok(Message::Text(text))) if text.as_str() == PONG_TEXT => continue,
                Some(Ok(Message::Text(text))) => match serde_json::from_str(&text) {
                    Ok(msg) => return Ok(msg),
                    Err(e) if is_of_unknown_type(&text) => {
                        debug!(
                            "Skipping a signaling message this client does not know: {}",
                            e
                        );
                        continue;
                    }
                    Err(e) => {
                        return Err(NetworkError::SignalingError(format!(
                            "Deserialize failed: {}",
                            e
                        )));
                    }
                },
                Some(Ok(Message::Close(Some(frame))))
                    if frame.reason.as_str() == REPLACED_CLOSE_REASON =>
                {
                    return Err(NetworkError::Replaced);
                }
                Some(Ok(Message::Close(_))) | None => {
                    return Err(NetworkError::ConnectionClosed);
                }
                Some(Err(e)) => {
                    return Err(NetworkError::SignalingError(format!(
                        "Receive failed: {}",
                        e
                    )));
                }
                _ => continue,
            }
        }
    }

    /// Close the connection
    pub async fn close(mut self) -> Result<(), NetworkError> {
        match self.ws_stream.close(None).await {
            Ok(())
            | Err(WsError::ConnectionClosed)
            | Err(WsError::AlreadyClosed)
            | Err(WsError::Protocol(ProtocolError::SendAfterClosing)) => Ok(()),
            Err(e) => Err(NetworkError::SignalingError(format!("Close failed: {}", e))),
        }
    }
}

/// Whether `text` is a message whose `type` is not one of [`SignalingMessage`]'s.
///
/// Decided from the tag alone: the tag is parsed on its own, with no data
/// beside it, so serde's "unknown variant" can only be about the tag. Parsing
/// the whole message would give the same wording for an unknown value deep
/// inside a known message (a candidate type the protocol gained later), which
/// is an incompatibility to report, not a newer message to skip.
fn is_of_unknown_type(text: &str) -> bool {
    let Some(tag) = serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(String::from))
    else {
        return false;
    };
    match serde_json::from_value::<SignalingMessage>(serde_json::json!({ "type": tag })) {
        Ok(_) => false,
        Err(e) => e.to_string().starts_with("unknown variant"),
    }
}

/// Gather all address candidates for the local peer
///
/// This function collects:
/// 1. Local host addresses of the interfaces that `audio_socket`'s IP families can use
///    (IPv4 addresses, and IPv6 global unicast ones for an IPv6 socket), each with the
///    socket's port
/// 2. The server reflexive address via STUN (public IP/port mapping), for IPv4 and, when
///    the host has a global IPv6 address, for IPv6
///
/// STUN is asked through `audio_socket` itself. The mapping a NAT creates is
/// per source socket, and NATs that renumber ports give a different socket a
/// different port, so a query from any other socket would advertise a port
/// nothing is mapped to. The reflexive candidate is exactly what the STUN
/// server saw, port included.
///
/// The socket must not be reading for anything else while this runs: the
/// reply arrives on it. Call it before the connection starts receiving.
///
/// Candidates are returned sorted by priority (highest first).
pub async fn gather_candidates(audio_socket: &Arc<tokio::net::UdpSocket>) -> Vec<AddressCandidate> {
    gather_candidates_using(audio_socket, super::stun::DEFAULT_STUN_SERVERS).await
}

/// What [`gather_candidates_on`] found: the candidates, and the router port forward that one of
/// them is, which holds only while it is kept
pub struct Gathered {
    pub candidates: Vec<AddressCandidate>,
    pub port_mapping: Option<PortMapping>,
    /// How asking the router went, which is `Opened` exactly when `port_mapping` is there
    pub router: UpnpResult,
}

/// [`gather_candidates`] for a socket that is not yet handed to the runtime, such as the one
/// whose port the room is to be told before the audio session starts.
///
/// Asks through a duplicate descriptor, which shares the socket - the same port, the same NAT
/// mapping - and leaves `socket` untouched for whatever will read it afterwards (a
/// [`UdpMux`](super::UdpMux), which would swallow the reply). `None` if no duplicate could be made.
///
/// With `ask_router`, the router is also asked to forward the socket's port (UPnP)
/// while STUN is asked; keep the returned [`Gathered::port_mapping`] as long as the socket is
/// in use.
pub async fn gather_candidates_on(
    socket: &std::net::UdpSocket,
    ask_router: bool,
) -> Option<Gathered> {
    let asking = match socket.try_clone().and_then(tokio::net::UdpSocket::from_std) {
        Ok(socket) => Arc::new(socket),
        Err(e) => {
            warn!("Could not ask STUN through the audio socket: {}", e);
            return None;
        }
    };
    let stun_servers = super::stun::DEFAULT_STUN_SERVERS;
    Some(if ask_router {
        gather_candidates_mapped(&asking, stun_servers, Some(port_mapping::open)).await
    } else {
        Gathered {
            candidates: gather_candidates_using(&asking, stun_servers).await,
            port_mapping: None,
            router: UpnpResult::Off,
        }
    })
}

/// [`gather_candidates_using`], and with `open` the router asked to forward the audio port at
/// the same time, its public address added as a candidate.
///
/// The router is asked while STUN is, so a network with no router that answers costs the
/// search's wait and not more. A router that does not map the port leaves the candidates STUN
/// gave, exactly as without `open`.
pub async fn gather_candidates_mapped<F, Fut>(
    audio_socket: &Arc<tokio::net::UdpSocket>,
    stun_servers: &[&str],
    open: Option<F>,
) -> Gathered
where
    F: FnOnce(u16) -> Fut,
    Fut: std::future::Future<Output = Result<PortMapping, PortMappingError>>,
{
    let (Some(open), Ok(local)) = (open, audio_socket.local_addr()) else {
        return Gathered {
            candidates: gather_candidates_using(audio_socket, stun_servers).await,
            port_mapping: None,
            router: UpnpResult::Off,
        };
    };
    let (mut candidates, mapping) = tokio::join!(
        gather_candidates_using(audio_socket, stun_servers),
        open(local.port())
    );
    let (port_mapping, router) = match mapping {
        Ok(mapping) => {
            candidates.push(AddressCandidate::port_mapped(mapping.external_addr()));
            sort_and_dedupe(&mut candidates);
            (Some(mapping), UpnpResult::Opened)
        }
        Err(e) => {
            info!("No port forward on the router, using STUN only: {}", e);
            (None, e.result())
        }
    };
    Gathered {
        candidates,
        port_mapping,
        router,
    }
}

/// [`gather_candidates`] with an explicit STUN server list.
pub async fn gather_candidates_using(
    audio_socket: &Arc<tokio::net::UdpSocket>,
    stun_servers: &[&str],
) -> Vec<AddressCandidate> {
    let mut candidates = Vec::new();

    let local_addr = match audio_socket.local_addr() {
        Ok(addr) => addr,
        Err(e) => {
            warn!("Audio socket has no local address: {}", e);
            return candidates;
        }
    };

    // Only the families the socket can send to and receive from can be used to reach it.
    let families = IpFamilies::of_tokio(audio_socket);
    candidates.extend(gather_host_candidates_for(local_addr.port(), families));

    // A host with no global IPv6 address has no IPv6 route to ask through.
    let ask = IpFamilies {
        v4: families.v4,
        v6: families.v6 && candidates.iter().any(|c| is_v6_global(c.address.ip())),
    };
    let stun = super::stun::StunClient::new(audio_socket.clone());
    let reflexive = stun.discover_public_addresses_from(stun_servers, ask).await;
    if reflexive.is_empty() {
        warn!("No server reflexive candidate");
    }
    for result in &reflexive {
        let addr = result.mapped_address;
        candidates.push(AddressCandidate::server_reflexive(addr));
        info!("Added server reflexive candidate: {}", addr);
    }

    // A NAT that gives each destination its own port (such as the one in front of a peer on a
    // MAP-E line) sends a peer's packets to a port STUN did not see. The ports other servers see
    // are told to the peer too, and it guesses from them where to send. A NAT that
    // keeps one port reports the same to every server, and nothing is added.
    if let Some(first) = reflexive.iter().find(|r| r.mapped_address.is_ipv4()) {
        let before = candidates.len();
        for seen in stun.mappings_seen_by(stun_servers).await {
            let addr = seen.mapped_address;
            let new = addr.is_ipv4()
                && addr != first.mapped_address
                && !candidates.iter().any(|c| c.address == addr);
            if new && candidates.len() - before < OTHER_VIEWS {
                candidates.push(AddressCandidate::server_reflexive(addr));
                info!(
                    "Added server reflexive candidate seen by {}: {}",
                    seen.server, addr
                );
            }
        }
        if candidates.len() > before {
            warn!(
                "The router gives the audio socket a different port for each destination (seen at {} and {} more)",
                first.mapped_address,
                candidates.len() - before
            );
        }
    }

    keep_the_ipv6_address_stun_saw(&mut candidates);

    sort_and_dedupe(&mut candidates);

    info!("Gathered {} address candidates", candidates.len());
    candidates
}

/// `told`, with the addresses STUN saw the audio socket at since (`seen`) that it does not have
/// added as server-reflexive candidates, ahead of the ones STUN gave before
///
/// The older ones stay, up to [`super::MAX_TOLD_MAPPINGS`]: the router may have given other
/// links the address the room was first told. The oldest go first.
pub fn with_mappings_seen(told: &[AddressCandidate], seen: &[SocketAddr]) -> Vec<AddressCandidate> {
    let told_addrs: Vec<SocketAddr> = told.iter().map(|c| c.address).collect();
    let new = super::mapping_watch::untold(&told_addrs, seen);
    if new.is_empty() {
        return told.to_vec();
    }
    let mut out = told.to_vec();
    let is_stun_ipv4 = |c: &AddressCandidate| {
        c.candidate_type == CandidateType::ServerReflexive
            && c.address.is_ipv4()
            && c.priority == AddressCandidate::server_reflexive(c.address).priority
    };
    let at = out.iter().position(is_stun_ipv4).unwrap_or(out.len());
    for (i, addr) in new.into_iter().enumerate() {
        out.insert(at + i, AddressCandidate::server_reflexive(addr));
    }
    while out.iter().filter(|c| is_stun_ipv4(c)).count() > super::mapping_watch::MAX_TOLD_MAPPINGS {
        let Some(oldest) = out.iter().rposition(is_stun_ipv4) else {
            break;
        };
        out.remove(oldest);
    }
    sort_and_dedupe(&mut out);
    out
}

/// Sorts by priority (highest first), and keeps one candidate per address, the highest priority:
/// an IPv6 host has no NAT, so STUN reports its own address back; a router that keeps the
/// mapping it was asked for also gives the audio socket that same public port toward STUN.
fn sort_and_dedupe(candidates: &mut Vec<AddressCandidate>) {
    candidates.sort_by_key(|c| std::cmp::Reverse(c.priority));
    let mut seen = std::collections::HashSet::new();
    candidates.retain(|c| seen.insert(c.address));
}

/// Drops the IPv6 host candidates other than the address STUN saw, when it saw one.
///
/// An IPv6 interface commonly has several global addresses (a stable one and temporary ones
/// the system rotates), and the system sends from one of them. The address STUN saw is that
/// one: a firewall that lets in only what was first sent out opens for it alone, so the others
/// are paths that do not work, and each would add a probe to the connectivity check and one
/// more address to what the room is told. With no answer from STUN, all the addresses stay.
fn keep_the_ipv6_address_stun_saw(candidates: &mut Vec<AddressCandidate>) {
    let seen: Vec<SocketAddr> = candidates
        .iter()
        .filter(|c| c.candidate_type == CandidateType::ServerReflexive && c.address.is_ipv6())
        .map(|c| c.address)
        .collect();
    if seen.is_empty() {
        return;
    }
    candidates.retain(|c| {
        c.candidate_type != CandidateType::Host || !c.address.is_ipv6() || seen.contains(&c.address)
    });
}

/// Host candidates: every non-loopback interface address, at `local_port`.
///
/// Needs no STUN, so it is all that can be offered when the audio socket is
/// not available to ask through.
pub fn gather_host_candidates(local_port: u16) -> Vec<AddressCandidate> {
    gather_host_candidates_for(local_port, IpFamilies { v4: true, v6: true })
}

/// [`gather_host_candidates`] for the interface addresses of `families` only
pub fn gather_host_candidates_for(local_port: u16, families: IpFamilies) -> Vec<AddressCandidate> {
    let mut candidates = Vec::new();
    if let Ok(addrs) = local_ip_address::list_afinet_netifas() {
        candidates = host_candidates_of(addrs.into_iter().map(|(_, ip)| ip), local_port, families);
    }
    for c in &candidates {
        debug!("Added host candidate: {}", c.address);
    }
    candidates
}

/// The host candidates for interface addresses `ips`: those a peer can send to, in the
/// families `families` takes. IPv4 loopback and link-local IPv6 are left out; so is any IPv6
/// address that is not global unicast (a unique-local one names a host only inside one
/// network, where its IPv4 address does as well).
fn host_candidates_of(
    ips: impl Iterator<Item = IpAddr>,
    local_port: u16,
    families: IpFamilies,
) -> Vec<AddressCandidate> {
    ips.filter(|ip| !ip.is_loopback() && families.reach(*ip))
        .filter(|ip| ip.is_ipv4() || is_v6_global(*ip))
        .map(|ip| AddressCandidate::host(SocketAddr::new(ip, local_port)))
        .collect()
}

/// Get sorted addresses from candidates for connection attempts
pub fn candidates_to_addrs(candidates: &[AddressCandidate]) -> Vec<SocketAddr> {
    candidates.iter().map(|c| c.address).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ips(list: &[&str]) -> Vec<IpAddr> {
        list.iter().map(|ip| ip.parse().unwrap()).collect()
    }

    fn both() -> IpFamilies {
        IpFamilies { v4: true, v6: true }
    }

    fn addresses(candidates: &[AddressCandidate]) -> Vec<String> {
        candidates.iter().map(|c| c.address.to_string()).collect()
    }

    #[test]
    fn when_the_socket_is_dual_stack_the_global_ipv6_addresses_are_host_candidates_too() {
        let candidates = host_candidates_of(
            ips(&["192.168.1.10", "2001:db8::10", "127.0.0.1", "::1"]).into_iter(),
            5000,
            both(),
        );

        assert_eq!(
            addresses(&candidates),
            vec!["192.168.1.10:5000", "[2001:db8::10]:5000"]
        );
    }

    #[test]
    fn when_an_ipv6_address_cannot_be_sent_to_from_elsewhere_it_is_not_a_host_candidate() {
        let candidates = host_candidates_of(
            ips(&[
                "fe80::1",
                "fd7a:115c:a1e0::1",
                "fc00::1",
                "ff02::1",
                "::",
                "64:ff9b::c000:201",
            ])
            .into_iter(),
            5000,
            both(),
        );

        assert!(candidates.is_empty(), "{:?}", addresses(&candidates));
    }

    #[test]
    fn when_the_socket_is_ipv4_only_no_ipv6_address_is_a_host_candidate() {
        let candidates = host_candidates_of(
            ips(&["192.168.1.10", "2001:db8::10"]).into_iter(),
            5000,
            IpFamilies::V4_ONLY,
        );

        assert_eq!(addresses(&candidates), vec!["192.168.1.10:5000"]);
    }

    #[test]
    fn when_stun_saw_an_ipv6_address_the_other_ipv6_host_addresses_are_dropped() {
        let host = |a: &str| AddressCandidate::host(a.parse().unwrap());
        let mut candidates = vec![
            host("192.168.1.10:5000"),
            host("[2001:db8::10]:5000"),
            host("[2001:db8::99]:5000"),
            AddressCandidate::server_reflexive("[2001:db8::99]:5000".parse().unwrap()),
            AddressCandidate::server_reflexive("203.0.113.5:41000".parse().unwrap()),
        ];

        keep_the_ipv6_address_stun_saw(&mut candidates);

        assert_eq!(
            addresses(&candidates),
            vec![
                "192.168.1.10:5000",
                "[2001:db8::99]:5000",
                "[2001:db8::99]:5000",
                "203.0.113.5:41000"
            ]
        );
    }

    #[test]
    fn when_stun_saw_no_ipv6_address_every_ipv6_host_address_stays() {
        let host = |a: &str| AddressCandidate::host(a.parse().unwrap());
        let mut candidates = vec![
            host("[2001:db8::10]:5000"),
            host("[2001:db8::99]:5000"),
            AddressCandidate::server_reflexive("203.0.113.5:41000".parse().unwrap()),
        ];

        keep_the_ipv6_address_stun_saw(&mut candidates);

        assert_eq!(candidates.len(), 3);
    }

    #[test]
    fn when_a_peer_publishes_ipv6_candidates_they_are_used_in_the_order_given() {
        let usable = usable_candidates(vec![
            "[2001:db8::1]:5000".parse().unwrap(),
            "192.0.2.1:5000".parse().unwrap(),
        ]);

        assert_eq!(
            usable,
            vec![
                "[2001:db8::1]:5000".parse::<SocketAddr>().unwrap(),
                "192.0.2.1:5000".parse().unwrap()
            ]
        );
    }

    #[test]
    fn when_a_peer_publishes_an_ipv4_mapped_address_it_is_the_ipv4_address_once() {
        let usable = usable_candidates(vec![
            "[::ffff:192.0.2.1]:5000".parse().unwrap(),
            "192.0.2.1:5000".parse().unwrap(),
        ]);

        assert_eq!(
            usable,
            vec!["192.0.2.1:5000".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn when_a_peer_publishes_a_link_local_ipv6_address_it_is_not_sent_to() {
        let usable = usable_candidates(vec![
            "[fe80::1]:5000".parse().unwrap(),
            "[2001:db8::1]:5000".parse().unwrap(),
        ]);

        assert_eq!(
            usable,
            vec!["[2001:db8::1]:5000".parse::<SocketAddr>().unwrap()]
        );
    }

    /// A server on this machine whose clock reads `now - behind_secs`: it
    /// answers the question of where its signaling is, and refuses the
    /// WebSocket handshake with a 401 dated by that clock. Returns its URL.
    async fn refusing_server(behind_secs: i64) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut request = [0u8; 2048];
                let read = stream.read(&mut request).await.unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]).to_lowercase();
                let date = chrono::DateTime::from_timestamp(now_unix_secs() - behind_secs, 0)
                    .unwrap()
                    .format("%a, %d %b %Y %H:%M:%S GMT");
                let response = if request.contains("upgrade: websocket") {
                    format!(
                        "HTTP/1.1 401 Unauthorized\r\nDate: {date}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                } else {
                    let body = format!(r#"{{"url":"ws://{addr}/v1/signaling"}}"#);
                    format!(
                        "HTTP/1.1 200 OK\r\nDate: {date}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    )
                };
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        format!("{}://{}", "http", addr)
    }

    async fn connect_error(server: &str) -> NetworkError {
        SignalingClient::new(server, Arc::new(DeviceIdentity::generate()))
            .connect()
            .await
            .err()
            .expect("the server refuses the connection")
    }

    async fn connection_the_server_closes_with(
        reason: &'static str,
    ) -> (SignalingConnection, NetworkError) {
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(stream).await.unwrap();
            ws.close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: reason.into(),
            }))
            .await
            .unwrap();
            while ws.next().await.is_some() {}
        });
        let stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let (ws_stream, _) = tokio_tungstenite::client_async(
            format!("ws://{addr}/"),
            tokio_tungstenite::MaybeTlsStream::Plain(stream),
        )
        .await
        .unwrap();
        let mut connection = SignalingConnection {
            ws_stream,
            last_heard: Instant::now(),
        };
        let error = connection.recv().await.unwrap_err();
        (connection, error)
    }

    #[tokio::test]
    async fn when_the_server_closes_because_the_same_device_joined_again_the_error_says_replaced() {
        let (_, error) = connection_the_server_closes_with(REPLACED_CLOSE_REASON).await;

        assert!(matches!(error, NetworkError::Replaced), "got {error:?}");
    }

    #[tokio::test]
    async fn when_the_server_closes_for_another_reason_the_connection_is_just_closed() {
        let (_, error) = connection_the_server_closes_with("Restarting").await;

        assert!(
            matches!(error, NetworkError::ConnectionClosed),
            "got {error:?}"
        );
    }

    #[tokio::test]
    async fn when_the_server_has_already_closed_the_connection_closing_it_succeeds() {
        let (connection, _) = connection_the_server_closes_with(REPLACED_CLOSE_REASON).await;

        let closed = connection.close().await;

        assert!(closed.is_ok(), "got {closed:?}");
    }

    #[tokio::test]
    async fn when_the_clock_is_minutes_off_and_the_server_refuses_the_identity_the_error_is_the_clock_with_its_size(
    ) {
        let server = refusing_server(375).await;

        let error = connect_error(&server).await;

        assert!(
            matches!(error, NetworkError::ClockSkew { offset_secs } if (374..=376).contains(&offset_secs)),
            "{error:?}"
        );
        assert!(
            error.to_string().contains("ahead of the server's by 37"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn when_the_clock_is_behind_and_the_server_refuses_the_identity_the_error_says_behind() {
        let server = refusing_server(-900).await;

        let error = connect_error(&server).await;

        assert!(
            matches!(error, NetworkError::ClockSkew { offset_secs } if (-901..=-899).contains(&offset_secs)),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn when_the_clock_is_right_and_the_server_refuses_the_identity_it_is_still_a_4xx() {
        let server = refusing_server(0).await;

        let error = connect_error(&server).await;

        assert!(
            matches!(
                error,
                NetworkError::SignalingUnreachable {
                    failure: SignalingFailure::Http4xx,
                    ..
                }
            ),
            "{error:?}"
        );
    }

    #[tokio::test]
    async fn when_asked_the_server_says_how_far_the_clock_is_from_its_own() {
        let server = refusing_server(375).await;

        let offset = super::super::discovery::server_clock_offset_secs(&server)
            .await
            .expect("the server dates its answer");

        assert!((374..=376).contains(&offset), "{offset}");
    }

    #[test]
    fn a_room_list_from_a_server_that_marks_no_test_room_parses_with_none_marked() {
        let json = r#"{"type":"RoomList","data":{"rooms":[{"id":"r1","name":"Jam","peer_count":1,"max_peers":10,"has_password":false,"invite_code":"ABC234XYZ"}]}}"#;

        let SignalingMessage::RoomList { rooms } = serde_json::from_str(json).unwrap() else {
            panic!("not a RoomList");
        };
        assert!(!rooms[0].test_room);
    }

    #[test]
    fn a_room_the_server_marks_as_its_test_room_parses_as_one() {
        let json = r#"{"type":"RoomList","data":{"rooms":[{"id":"r1","name":"Test Room","peer_count":0,"max_peers":10,"has_password":false,"invite_code":"ABC234XYZ","test_room":true}]}}"#;

        let SignalingMessage::RoomList { rooms } = serde_json::from_str(json).unwrap() else {
            panic!("not a RoomList");
        };
        assert!(rooms[0].test_room);
        assert_eq!(rooms[0].invite_code.as_str(), "ABC234XYZ");
    }

    #[test]
    fn a_message_of_a_type_the_protocol_gained_later_is_classified_as_unknown() {
        assert!(is_of_unknown_type(
            r#"{"type":"SomethingNewer","data":{"anything":[1,2,{"nested":true}]}}"#
        ));
        assert!(is_of_unknown_type(r#"{"data":{},"type":"SomethingNewer"}"#));
    }

    /// A known type that does not parse is an incompatibility to report, not
    /// a newer message to skip.
    #[test]
    fn a_known_message_type_with_a_malformed_field_is_not_classified_as_unknown() {
        let malformed = r#"{"type":"PeerLeft","data":{"peer_id":"not-a-uuid"}}"#;
        assert!(serde_json::from_str::<SignalingMessage>(malformed).is_err());
        assert!(!is_of_unknown_type(malformed));
    }

    /// An unknown value inside a known message reads, to serde, exactly like an
    /// unknown message type. It must still be reported: skipping it would drop
    /// a peer's arrival without a trace.
    #[test]
    fn a_known_message_carrying_an_unknown_value_deep_inside_is_not_classified_as_unknown() {
        let peer_id = Uuid::new_v4();
        let text = format!(
            r#"{{"type":"PeerJoined","data":{{"peer":{{"id":"{peer_id}","name":"A","candidates":[{{"address":"192.0.2.1:5000","candidate_type":"Relay","priority":1}}]}}}}}}"#
        );
        let e = serde_json::from_str::<SignalingMessage>(&text).unwrap_err();
        assert!(e.to_string().starts_with("unknown variant"), "{}", e);

        assert!(!is_of_unknown_type(&text));
    }

    #[test]
    fn text_that_is_not_a_tagged_message_is_not_classified_as_unknown() {
        for text in ["not json", "[]", r#"{"data":{}}"#, r#"{"type":7}"#] {
            assert!(!is_of_unknown_type(text), "{}", text);
        }
    }

    /// An app with nothing to announce sends the message as an app from
    /// before features did, so an older server reads it unchanged.
    #[test]
    fn an_app_that_announces_no_features_sends_no_features_field() {
        let json = serde_json::to_value(SignalingMessage::JoinRoom {
            link_key: KEY.to_string(),
            audio: None,
            room_id: "ABC234XYZ".to_string(),
            password: None,
            peer_name: "Bob".to_string(),
            features: vec![],
            client_info: None,
        })
        .unwrap();
        assert!(json["data"].get("features").is_none(), "{}", json);

        let json = serde_json::to_value(SignalingMessage::CreateRoom {
            link_key: KEY.to_string(),
            audio: None,
            room_name: "Jam".to_string(),
            password: None,
            peer_name: "Alice".to_string(),
            features: vec![PEER_MESSAGE_FEATURE.to_string()],
            client_info: None,
        })
        .unwrap();
        assert_eq!(
            json["data"]["features"],
            serde_json::json!(["peer_message"])
        );
    }

    fn info_for_test() -> ClientInfo {
        let mut settings = serde_json::Map::new();
        settings.insert("preset".to_string(), serde_json::json!("ultra"));
        settings.insert("buffer_size".to_string(), serde_json::json!(64));
        ClientInfo::new(
            "0.4.0-beta.2",
            AppStart {
                os_version: Some("14.6".to_string()),
                cpu_cores: Some(12),
                ram_gb: Some(32),
                settings,
                ..AppStart::default()
            },
            AudioEnv {
                input: None,
                output: None,
                input_id: Some("alsa:mic".to_string()),
                output_id: None,
            },
        )
    }

    /// The app's own information goes in the entering message beside the other
    /// fields as a flat object, and a message without it (one from an app that
    /// predates it) carries no such field.
    #[test]
    fn the_app_information_is_sent_in_the_entering_message_and_left_out_when_there_is_none() {
        let json = serde_json::to_value(SignalingMessage::JoinRoom {
            link_key: KEY.to_string(),
            audio: None,
            room_id: "ABC234XYZ".to_string(),
            password: None,
            peer_name: "Bob".to_string(),
            features: vec![],
            client_info: Some(info_for_test()),
        })
        .unwrap();
        let info = &json["data"]["client_info"];
        assert_eq!(info["app_version"], "0.4.0-beta.2");
        assert_eq!(info["os"], std::env::consts::OS);
        assert_eq!(info["os_version"], "14.6");
        assert_eq!(info["cpu_cores"], 12);
        assert_eq!(info["settings"]["preset"], "ultra");
        assert_eq!(info["input"], serde_json::Value::Null);
        assert_eq!(info["input_id"], "alsa:mic");
        assert!(info.get("output_id").is_none(), "{}", info);

        let json = serde_json::to_value(SignalingMessage::CreateRoom {
            link_key: KEY.to_string(),
            audio: None,
            room_name: "Jam".to_string(),
            password: None,
            peer_name: "Alice".to_string(),
            features: vec![],
            client_info: None,
        })
        .unwrap();
        assert!(json["data"].get("client_info").is_none(), "{}", json);
    }

    /// The server refuses a message whose information is outside its
    /// definition, and then the room cannot be entered. What the app cannot
    /// control the length of is cut to what the definition allows.
    #[test]
    fn app_information_with_text_longer_than_the_server_accepts_is_cut_to_the_limit() {
        let long = "x".repeat(300);
        let mut settings = serde_json::Map::new();
        settings.insert("server_url".to_string(), serde_json::json!(long));
        settings.insert("preset".to_string(), serde_json::json!("ultra"));
        for i in 0..80 {
            settings.insert(format!("item_{i:02}"), serde_json::json!(i));
        }
        let info = ClientInfo::new(
            &long,
            AppStart {
                os_version: Some(long.clone()),
                language: Some(long.clone()),
                webview_version: Some(long.clone()),
                settings,
                ..AppStart::default()
            },
            AudioEnv {
                input: Some(crate::telemetry::Device {
                    name: "あ".repeat(300),
                    kind: crate::telemetry::DeviceKind::Usb,
                    channels: 2,
                    sample_rates: vec![48000],
                    min_buffer_frames: None,
                    is_default: false,
                }),
                output: None,
                input_id: Some(long.clone()),
                output_id: Some(long.clone()),
            },
        );

        assert_eq!(info.app_version.chars().count(), 32);
        assert_eq!(
            info.machine.os_version.as_ref().unwrap().chars().count(),
            32
        );
        assert_eq!(info.machine.language.as_ref().unwrap().chars().count(), 16);
        assert_eq!(
            info.machine
                .webview_version
                .as_ref()
                .unwrap()
                .chars()
                .count(),
            16
        );
        assert_eq!(info.audio.input.as_ref().unwrap().name.chars().count(), 128);
        assert_eq!(info.audio.input_id.as_ref().unwrap().chars().count(), 128);
        assert_eq!(info.audio.output_id.as_ref().unwrap().chars().count(), 128);
        assert!(info.machine.settings.len() <= 64);
        assert!(
            !info.machine.settings.contains_key("server_url"),
            "a settings value longer than the definition allows is left out, not cut"
        );
    }

    /// What the server hands to the other participants has no place for the
    /// app's information, so it cannot reach another app through it.
    #[test]
    fn a_participant_as_the_others_receive_it_has_no_app_information() {
        let peer = PeerInfo {
            link_key: KEY.to_string(),
            audio: None,
            id: Uuid::nil(),
            name: "Alice".to_string(),
            candidates: vec![],
            joined_at: 0,
            features: vec![],
        };
        let mut keys: Vec<String> = serde_json::to_value(&peer)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            [
                "candidates",
                "features",
                "id",
                "joined_at",
                "link_key",
                "name"
            ]
        );
    }

    /// A participant who announces no features takes no peer messages - so none is offered to it.
    #[test]
    fn a_participant_listed_without_features_takes_no_peer_messages() {
        let listed = |features: &str| -> PeerInfo {
            serde_json::from_str(&format!(
                r#"{{"id":"{ID}","name":"Peer","candidates":[],"joined_at":0,"features":{features},"link_key":"{KEY}"}}"#
            ))
            .unwrap()
        };
        assert!(!listed("[]").takes_peer_messages());
        assert!(listed(r#"["something_else","peer_message"]"#).takes_peer_messages());
    }

    fn versions(version: u32, min_version: u32) -> AudioVersions {
        AudioVersions {
            version,
            min_version,
        }
    }

    #[test]
    fn audio_versions_that_do_not_meet_say_who_has_to_update() {
        assert_eq!(
            audio_mismatch(versions(3, 3), Some(versions(2, 2))),
            Some(AudioMismatch::TheyMustUpdate)
        );
        assert_eq!(
            audio_mismatch(versions(3, 3), Some(versions(4, 4))),
            Some(AudioMismatch::YouMustUpdate)
        );
        assert_eq!(audio_mismatch(versions(3, 3), Some(versions(3, 3))), None);
        assert_eq!(audio_mismatch(versions(3, 3), Some(versions(4, 3))), None);
        assert_eq!(audio_mismatch(versions(4, 3), Some(versions(3, 3))), None);
    }

    #[test]
    fn a_participant_who_said_no_audio_versions_is_not_held_to_any() {
        assert_eq!(audio_mismatch(AudioVersions::OURS, None), None);
    }

    #[test]
    fn a_participant_without_audio_versions_or_with_more_about_them_is_still_read() {
        let listed = |audio: &str| -> PeerInfo {
            serde_json::from_str(&format!(
                r#"{{"id":"{ID}","name":"Peer","candidates":[],"joined_at":0,"features":[],{audio}"link_key":"{KEY}"}}"#
            ))
            .unwrap()
        };
        assert_eq!(listed("").audio, None);
        assert_eq!(
            listed(r#""audio":{"version":4,"min_version":3,"codec":"new"},"#).audio,
            Some(versions(4, 3))
        );
    }

    #[test]
    fn an_entry_without_audio_versions_leaves_them_out_of_the_message() {
        let json = serde_json::to_value(SignalingMessage::JoinRoom {
            room_id: "r1".to_string(),
            password: None,
            peer_name: "Aki".to_string(),
            features: Vec::new(),
            client_info: None,
            link_key: KEY.to_string(),
            audio: None,
        })
        .unwrap();
        assert!(!object(json["data"].clone()).contains_key("audio"));
    }

    fn object(value: serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        value.as_object().expect("an object").clone()
    }

    const ID: &str = "11111111-1111-4111-8111-111111111111";
    const KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

    fn room_joined(invite_code: &str) -> String {
        format!(
            r#"{{"type":"RoomJoined","data":{{"room_id":"r1","peer_id":"{ID}",{invite_code}"peers":[{{"id":"{ID}","name":"Alice","candidates":[],"joined_at":0,"features":["peer_message"],"link_key":"{KEY}"}}]}}}}"#
        )
    }

    /// The reply the current server gives to a join is what the app reads: the room's
    /// code, and each participant with the key its link is checked against.
    #[test]
    fn a_join_reply_with_the_code_and_each_participants_key_is_read_whole() {
        let json = room_joined(r#""invite_code":"ABC234XYZ","#);
        let SignalingMessage::RoomJoined {
            invite_code, peers, ..
        } = serde_json::from_str(&json).unwrap()
        else {
            panic!("not a RoomJoined");
        };
        assert_eq!(invite_code.to_string(), "ABC234XYZ");
        assert_eq!(peers[0].link_key, KEY);
        assert!(peers[0].takes_peer_messages());
    }

    /// A server that does not give the room's code is not one this app joins through.
    #[test]
    fn a_join_reply_without_the_rooms_code_is_not_read() {
        assert!(serde_json::from_str::<SignalingMessage>(&room_joined("")).is_err());
    }

    /// A participant without a key is one whose link cannot be checked: the server must not list it.
    #[test]
    fn a_listed_participant_without_a_link_key_is_not_read() {
        let json =
            format!(r#"{{"id":"{ID}","name":"Old","candidates":[],"joined_at":0,"features":[]}}"#);
        assert!(serde_json::from_str::<PeerInfo>(&json).is_err());
    }

    /// The two addresses a participant used to be listed with are not part of it:
    /// its places are its candidates. A server that still sends them is read all the same.
    #[test]
    fn a_listed_participant_with_the_old_address_fields_is_read_by_its_candidates() {
        let json = format!(
            r#"{{"id":"{ID}","name":"Mid","candidates":[{{"address":"203.0.113.7:5000","candidate_type":"ServerReflexive","priority":1}}],"public_addr":"203.0.113.7:5000","local_addr":"0.0.0.0:5000","joined_at":0,"features":[],"link_key":"{KEY}"}}"#
        );
        let peer: PeerInfo = serde_json::from_str(&json).unwrap();
        assert_eq!(
            peer.get_sorted_candidates(),
            vec!["203.0.113.7:5000".parse::<SocketAddr>().unwrap()]
        );
    }

    /// Entering a room always tells the server the key the others check this app's link against.
    #[test]
    fn entering_a_room_always_sends_the_link_key() {
        let join = serde_json::to_value(SignalingMessage::JoinRoom {
            room_id: "ABC234XYZ".to_string(),
            password: None,
            peer_name: "Bob".to_string(),
            features: vec![],
            client_info: None,
            link_key: KEY.parse().unwrap(),
            audio: None,
        })
        .unwrap();
        assert_eq!(join["data"]["link_key"], KEY);
        let create = serde_json::to_value(SignalingMessage::CreateRoom {
            room_name: "Jam".to_string(),
            password: None,
            peer_name: "Alice".to_string(),
            features: vec![],
            client_info: None,
            link_key: KEY.parse().unwrap(),
            audio: None,
        })
        .unwrap();
        assert_eq!(create["data"]["link_key"], KEY);
    }

    /// What the app tells the room about where it can be reached keeps its shape.
    #[test]
    fn the_candidates_an_app_publishes_are_sent_with_the_address_the_server_checks() {
        let json = serde_json::to_value(SignalingMessage::UpdatePeerInfo {
            candidates: vec![AddressCandidate::server_reflexive(
                "203.0.113.7:5000".parse().unwrap(),
            )],
            public_addr: Some("203.0.113.7:5000".parse().unwrap()),
        })
        .unwrap();
        assert_eq!(json["data"]["public_addr"], "203.0.113.7:5000");
        assert!(json["data"].get("local_addr").is_none(), "{json}");
        assert_eq!(json["data"]["candidates"].as_array().unwrap().len(), 1);
    }

    /// Sent, a peer message carries only the addressee and the body; relayed,
    /// it arrives with the sender the server stamped.
    #[test]
    fn a_peer_message_is_sent_without_a_sender_and_arrives_with_the_one_the_server_stamped() {
        let to = Uuid::new_v4();
        let sent = serde_json::to_value(SignalingMessage::PeerMessage {
            to: Some(to),
            from: None,
            from_name: None,
            body: object(serde_json::json!({"settings_help": {"kind": "request"}})),
        })
        .unwrap();
        assert_eq!(
            sent,
            serde_json::json!({"type": "PeerMessage", "data": {"to": to, "body": {"settings_help": {"kind": "request"}}}})
        );

        let from = Uuid::new_v4();
        let relayed: SignalingMessage = serde_json::from_value(serde_json::json!({
            "type": "PeerMessage",
            "data": {"from": from, "from_name": "Aki", "to": null, "body": {"any": 1}}
        }))
        .unwrap();
        let SignalingMessage::PeerMessage {
            to,
            from: stamped,
            from_name,
            body,
        } = relayed
        else {
            panic!("not a PeerMessage");
        };
        assert_eq!(to, None, "to everyone in the room");
        assert_eq!(stamped, Some(from));
        assert_eq!(from_name.as_deref(), Some("Aki"));
        assert_eq!(body, object(serde_json::json!({"any": 1})));

        let not_an_object: Result<SignalingMessage, _> =
            serde_json::from_value(serde_json::json!({
                "type": "PeerMessage",
                "data": {"from": from, "from_name": "Aki", "body": "text"}
            }));
        assert!(
            not_an_object.is_err(),
            "a body that is not an object is refused"
        );
    }

    #[test]
    fn test_signaling_message_serialize() {
        let msg = SignalingMessage::CreateRoom {
            link_key: KEY.to_string(),
            audio: None,
            room_name: "Test Room".to_string(),
            password: None,
            peer_name: "Alice".to_string(),
            features: vec![],
            client_info: None,
        };

        let json = serde_json::to_string(&msg).unwrap();
        let parsed: SignalingMessage = serde_json::from_str(&json).unwrap();

        match parsed {
            SignalingMessage::CreateRoom {
                room_name,
                password,
                peer_name,
                ..
            } => {
                assert_eq!(room_name, "Test Room");
                assert!(password.is_none());
                assert_eq!(peer_name, "Alice");
            }
            _ => panic!("Wrong message type"),
        }
    }

    #[test]
    fn test_generate_invite_code_length() {
        let code = InviteCode::generate();
        assert_eq!(code.as_str().len(), INVITE_CODE_LENGTH);
        assert!(
            code.as_str().parse::<InviteCode>().is_ok(),
            "{:?} fails the format check",
            code
        );
    }

    #[test]
    fn test_generate_invite_code_valid_chars() {
        // Generate multiple codes to test character validity
        for _ in 0..100 {
            let code = InviteCode::generate();
            for c in code.as_str().chars() {
                assert!(
                    INVITE_CODE_CHARS.contains(&(c as u8)),
                    "Invalid character '{}' in invite code",
                    c
                );
            }
        }
    }

    #[test]
    fn test_generate_invite_code_excludes_confusing_chars() {
        // Generate many codes and verify excluded characters never appear
        let excluded_chars = ['0', 'O', 'I', '1', 'L'];
        for _ in 0..1000 {
            let code = InviteCode::generate();
            for c in excluded_chars {
                assert!(
                    !code.as_str().contains(c),
                    "Invite code '{}' contains excluded character '{}'",
                    code,
                    c
                );
            }
        }
    }

    #[test]
    fn test_generate_invite_code_uniqueness() {
        // Generate codes and check for uniqueness (probabilistic test)
        // Using 100 samples to minimize collision probability (~1/100,000)
        // while still validating the randomness of the generator
        use std::collections::HashSet;
        let mut codes = HashSet::new();
        for _ in 0..100 {
            let code = InviteCode::generate();
            codes.insert(code);
        }
        // With 31^9 possible codes (~2.6e13), 100 codes should all be unique
        assert_eq!(codes.len(), 100);
    }

    fn is_code(s: &str) -> bool {
        s.parse::<InviteCode>().is_ok()
    }

    #[test]
    fn test_an_invite_code_of_nine_alphabet_characters_parses() {
        assert!(is_code("ABC234XYZ"));
        assert!(is_code("HJKMNPQRS"));
        assert!(is_code("TUVWXY789"));
    }

    #[test]
    fn test_an_invite_code_of_six_characters_does_not_parse() {
        assert!(!is_code("HJK567"));
        assert!(!is_code("ABC234"));
        assert!(!is_code("HJKMNP"));
    }

    #[test]
    fn test_an_invite_code_of_any_other_length_does_not_parse() {
        assert!(!is_code("ABC23")); // Too short
        assert!(!is_code("ABC2345")); // Between six and nine
        assert!(!is_code("ABC234XY")); // 8 characters is a room ID
        assert!(!is_code("ABC234XYZ2")); // Too long
        assert!(!is_code("")); // Empty
    }

    #[test]
    fn test_an_invite_code_with_a_character_outside_the_alphabet_does_not_parse() {
        assert!(!is_code("ABC234XY0")); // Contains '0'
        assert!(!is_code("ABCDEFGH1")); // Contains '1'
        assert!(!is_code("ABCDEFGHO")); // Contains 'O'
        assert!(!is_code("ABCDEFGHI")); // Contains 'I'
        assert!(!is_code("ABCDEFGHL")); // Contains 'L'
        assert!(!is_code("abc234xyz")); // Lowercase
    }

    #[test]
    fn test_uuid_like_strings_do_not_parse_as_an_invite_code() {
        assert!(!is_code("a1b2c3d4")); // 8-char UUID prefix
        assert!(!is_code("a1b2c3d4-e5f6"));
    }

    #[test]
    fn test_a_room_message_with_a_six_character_code_is_refused() {
        let json = r#"{"type":"RoomCreated","data":{"room_id":"r1","peer_id":"00000000-0000-0000-0000-000000000001","invite_code":"HJK567"}}"#;
        assert!(serde_json::from_str::<SignalingMessage>(json).is_err());
    }

    #[test]
    fn test_an_invite_code_serializes_as_its_text() {
        let code: InviteCode = "ABC234XYZ".parse().unwrap();
        assert_eq!(serde_json::to_string(&code).unwrap(), "\"ABC234XYZ\"");
    }

    #[test]
    fn test_address_candidate_host_ipv4() {
        let addr: std::net::SocketAddr = "192.168.1.100:5000".parse().unwrap();
        let candidate = AddressCandidate::host(addr);

        assert_eq!(candidate.address, addr);
        assert_eq!(candidate.candidate_type, CandidateType::Host);
        // Host type preference = 126, local_pref for IPv4 = 65534
        assert!(candidate.priority > 0);
    }

    #[test]
    fn test_address_candidate_host_ipv6() {
        let addr: std::net::SocketAddr = "[::1]:5000".parse().unwrap();
        let candidate = AddressCandidate::host(addr);

        assert_eq!(candidate.address, addr);
        assert_eq!(candidate.candidate_type, CandidateType::Host);
        assert!(candidate.priority > 0);
    }

    #[test]
    fn test_address_candidate_server_reflexive() {
        let addr: std::net::SocketAddr = "203.0.113.50:5000".parse().unwrap();
        let candidate = AddressCandidate::server_reflexive(addr);

        assert_eq!(candidate.address, addr);
        assert_eq!(candidate.candidate_type, CandidateType::ServerReflexive);
        assert!(candidate.priority > 0);
    }

    #[test]
    fn test_address_candidate_priority_ordering() {
        // Host candidates should have higher priority than server reflexive
        let host_v4 = AddressCandidate::host("192.168.1.100:5000".parse().unwrap());
        let host_v6 = AddressCandidate::host("[fd00::1]:5000".parse().unwrap());
        let srflx_v4 = AddressCandidate::server_reflexive("203.0.113.50:5000".parse().unwrap());
        let srflx_v6 = AddressCandidate::server_reflexive("[2001:db8::2]:5000".parse().unwrap());

        // Host > ServerReflexive
        assert!(host_v4.priority > srflx_v4.priority);
        assert!(host_v6.priority > srflx_v6.priority);

        // IPv6 slightly higher than IPv4 within same type
        assert!(host_v6.priority > host_v4.priority);
        assert!(srflx_v6.priority > srflx_v4.priority);
    }

    #[test]
    fn when_the_interfaces_are_listed_overlay_first_the_lan_candidate_is_still_probed_first() {
        let mut peer = PeerInfo {
            link_key: KEY.to_string(),
            audio: None,
            id: Uuid::nil(),
            name: "peer".into(),
            candidates: vec![
                AddressCandidate::host("100.98.128.5:5000".parse().unwrap()),
                AddressCandidate::host("203.0.113.9:5000".parse().unwrap()),
                AddressCandidate::host("192.168.1.20:5000".parse().unwrap()),
                AddressCandidate::server_reflexive("203.0.113.50:5000".parse().unwrap()),
            ],
            joined_at: 0,
            features: Vec::new(),
        };

        let order: Vec<String> = peer
            .get_sorted_candidates()
            .iter()
            .map(|a| a.ip().to_string())
            .collect();
        assert_eq!(
            order,
            [
                "192.168.1.20",
                "203.0.113.9",
                "100.98.128.5",
                "203.0.113.50"
            ]
        );

        peer.candidates.reverse();
        assert_eq!(
            peer.get_sorted_candidates()[0].ip().to_string(),
            "192.168.1.20"
        );
    }

    fn peer_with(addrs: &[&str]) -> PeerInfo {
        PeerInfo {
            link_key: KEY.to_string(),
            audio: None,
            id: Uuid::nil(),
            name: "peer".into(),
            candidates: addrs
                .iter()
                .map(|a| AddressCandidate::host(a.parse().unwrap()))
                .collect(),
            joined_at: 0,
            features: Vec::new(),
        }
    }

    #[test]
    fn when_a_candidate_names_no_one_host_and_port_it_is_not_a_destination() {
        let peer = peer_with(&[
            "192.168.1.20:0",
            "224.0.0.251:5353",
            "[ff02::fb]:5353",
            "[::ffff:224.0.0.251]:5353",
            "255.255.255.255:5000",
            "0.0.0.0:5000",
            "[::]:5000",
            "203.0.113.9:5000",
        ]);

        assert_eq!(
            peer.get_sorted_candidates(),
            ["203.0.113.9:5000".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn when_a_candidate_is_on_this_machine_or_a_private_network_it_stays_a_destination() {
        let peer = peer_with(&[
            "127.0.0.1:5000",
            "192.168.1.20:5000",
            "10.0.0.2:5000",
            "169.254.1.2:5000",
            "[::1]:5000",
            "[fd00::1]:5000",
            "100.64.0.2:5000",
        ]);

        assert_eq!(peer.get_sorted_candidates().len(), 7);
    }

    #[test]
    fn when_a_peer_publishes_many_candidates_the_best_ones_are_kept_up_to_the_limit() {
        let addrs: Vec<String> = (0..250)
            .map(|i| format!("192.168.1.20:{}", 5000 + i))
            .collect();
        let addrs: Vec<&str> = addrs.iter().map(String::as_str).collect();
        let mut peer = peer_with(&addrs);
        let best = AddressCandidate::server_reflexive("203.0.113.9:1".parse().unwrap());
        peer.candidates.push(AddressCandidate {
            priority: u32::MAX,
            ..best
        });

        let sorted = peer.get_sorted_candidates();

        assert_eq!(sorted.len(), MAX_PEER_CANDIDATES);
        assert_eq!(sorted[0], "203.0.113.9:1".parse::<SocketAddr>().unwrap());
    }

    #[test]
    fn when_a_candidate_is_published_twice_it_is_a_destination_once() {
        let peer = peer_with(&[
            "192.168.1.20:5000",
            "192.168.1.20:5000",
            "192.168.1.21:5000",
        ]);

        assert_eq!(peer.get_sorted_candidates().len(), 2);
    }

    #[test]
    fn test_candidates_to_addrs() {
        let candidates = vec![
            AddressCandidate::host("192.168.1.100:5000".parse().unwrap()),
            AddressCandidate::server_reflexive("203.0.113.50:5000".parse().unwrap()),
        ];

        let addrs = candidates_to_addrs(&candidates);

        assert_eq!(addrs.len(), 2);
        assert_eq!(addrs[0], "192.168.1.100:5000".parse().unwrap());
        assert_eq!(addrs[1], "203.0.113.50:5000".parse().unwrap());
    }

    #[test]
    fn test_candidates_to_addrs_empty() {
        let candidates: Vec<AddressCandidate> = vec![];
        let addrs = candidates_to_addrs(&candidates);
        assert!(addrs.is_empty());
    }

    #[test]
    fn test_peer_info_with_candidates() {
        let peer = PeerInfo {
            link_key: KEY.to_string(),
            audio: None,
            id: uuid::Uuid::new_v4(),
            name: "TestPeer".to_string(),
            candidates: vec![AddressCandidate::host(
                "192.168.1.100:5000".parse().unwrap(),
            )],
            joined_at: 0,
            features: vec![],
        };

        assert_eq!(peer.candidates.len(), 1);
        assert_eq!(peer.candidates[0].candidate_type, CandidateType::Host);
    }

    fn sock(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    #[test]
    fn when_stun_sees_a_new_address_then_it_is_told_ahead_of_the_one_the_room_had() {
        let told = vec![
            AddressCandidate::host(sock("192.168.1.5:5000")),
            AddressCandidate::server_reflexive(sock("203.0.113.5:5000")),
        ];

        let now = with_mappings_seen(&told, &[sock("203.0.113.5:6100")]);

        let addrs: Vec<SocketAddr> = now.iter().map(|c| c.address).collect();
        assert_eq!(
            addrs,
            vec![
                sock("192.168.1.5:5000"),
                sock("203.0.113.5:6100"),
                sock("203.0.113.5:5000")
            ]
        );
    }

    #[test]
    fn when_a_candidate_is_published_its_origin_is_read_from_how_it_was_made() {
        let addr = sock("203.0.113.5:5000");

        assert_eq!(AddressCandidate::host(addr).origin(), CandidateOrigin::Host);
        assert_eq!(
            AddressCandidate::server_reflexive(addr).origin(),
            CandidateOrigin::Stun
        );
        assert_eq!(
            AddressCandidate::port_mapped(addr).origin(),
            CandidateOrigin::RouterMapped
        );
    }

    #[test]
    fn when_the_candidates_travel_through_the_server_the_origin_survives_the_wire() {
        let sent = vec![
            AddressCandidate::port_mapped(sock("203.0.113.5:5000")),
            AddressCandidate::server_reflexive(sock("203.0.113.5:5001")),
            AddressCandidate::host(sock("192.168.1.2:5000")),
        ];

        let received: Vec<AddressCandidate> =
            serde_json::from_str(&serde_json::to_string(&sent).unwrap()).unwrap();

        let origins: Vec<CandidateOrigin> = received.iter().map(AddressCandidate::origin).collect();
        assert_eq!(
            origins,
            vec![
                CandidateOrigin::RouterMapped,
                CandidateOrigin::Stun,
                CandidateOrigin::Host
            ]
        );
    }

    #[test]
    fn when_stun_sees_only_what_the_room_was_told_then_the_candidates_stay_as_they_were() {
        let told = vec![AddressCandidate::server_reflexive(sock("203.0.113.5:5000"))];

        let now = with_mappings_seen(&told, &[sock("203.0.113.5:5000")]);

        assert_eq!(now.len(), 1);
        assert_eq!(now[0].address, sock("203.0.113.5:5000"));
    }

    #[test]
    fn when_the_address_keeps_moving_then_the_oldest_ones_are_dropped_and_a_forwarded_port_stays() {
        let mut told = vec![AddressCandidate::port_mapped(sock("203.0.113.5:7000"))];
        told.push(AddressCandidate::server_reflexive(sock("203.0.113.5:5000")));
        for port in 6001..6006 {
            let seen = [sock(&format!("203.0.113.5:{port}"))];
            told = with_mappings_seen(&told, &seen);
        }

        let addrs: Vec<SocketAddr> = told.iter().map(|c| c.address).collect();
        assert_eq!(addrs.len(), 1 + crate::network::MAX_TOLD_MAPPINGS);
        assert_eq!(addrs[0], sock("203.0.113.5:7000"));
        assert_eq!(addrs[1], sock("203.0.113.5:6005"));
        assert!(!addrs.contains(&sock("203.0.113.5:5000")));
    }

    #[test]
    fn when_stun_sees_more_addresses_than_are_kept_then_after_telling_none_is_untold() {
        let seen: Vec<SocketAddr> = (1..=5)
            .map(|i| format!("203.0.113.1:{}", 40000 + i).parse().unwrap())
            .collect();
        let told = vec![AddressCandidate::server_reflexive(
            "203.0.113.1:39999".parse().unwrap(),
        )];

        let told = with_mappings_seen(&told, &seen);
        let told_addrs: Vec<SocketAddr> = told.iter().map(|c| c.address).collect();

        assert!(crate::network::untold(&told_addrs, &seen).is_empty());
    }
}
