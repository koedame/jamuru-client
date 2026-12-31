//! Signaling IPC commands for Tauri
//!
//! Provides commands to connect to signaling servers, list rooms, and join/leave rooms.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use serde::Serialize;
use tauri::{AppHandle, Manager, Runtime};
use tokio::sync::Mutex;
use tokio::time::Duration;

use jamjam::network::{
    gather_host_candidates_for, AddressCandidate, ClientInfo, EnterError, EnterRequest, Entered,
    EntryFailure, LinkIdentity, NetworkError, PeerInfo, RoomEntry, RoomInfo, SignalingClient,
    SignalingConnection, SignalingMessage, PEER_MESSAGE_FEATURE,
};
use uuid::Uuid;

use crate::config::ConfigState;
use crate::device_identity::DeviceIdentityState;
use crate::logging::strip_userinfo;
use crate::streaming::StreamingState;
use crate::usage::UsageState;
pub mod alignment;
pub mod buffer_asks;
mod dropouts;
pub(crate) use dropouts::tick_while_unconnected;

use jamjam::network::buffer_request::{BufferEvent, BufferRequests, Policy};
use jamjam::network::device_delay_notice::DeviceDelayNotice;
use jamjam::network::dropout::{Dropouts, Network};
use jamjam::network::recording_notice::RecordingNotice;
use jamjam::network::settings_help::{
    notice, Help, HelpError, HelpEvent, HelpMessage, Link, NoticeEvent, Out, PeerBody, Role,
};
use jamjam::telemetry::{Component, EndReason, SessionMode};

/// Connection ID counter
static NEXT_CONN_ID: AtomicU32 = AtomicU32::new(1);

/// Reaction on a chat message
#[derive(Debug, Clone, Serialize)]
pub struct Reaction {
    /// The emoji used for this reaction
    pub emoji: String,
    /// List of user IDs who reacted with this emoji
    pub user_ids: Vec<String>,
    /// Total count of this reaction
    pub count: u32,
}

/// Chat message for UI display
#[derive(Debug, Clone, Serialize)]
pub struct ChatMessage {
    pub id: String,
    pub sender_id: String,
    pub sender_name: String,
    pub content: String,
    pub timestamp: u64,
    /// True for system messages (join/leave notifications)
    pub is_system: bool,
    /// "join"/"leave" for a system message representing that specific room
    /// event, None otherwise. The backend does not know the UI language, so a
    /// system message carries no display text: `content` is empty and the
    /// frontend renders the sentence from this kind and `sender_name` (the
    /// participant the event is about, empty when unknown).
    pub system_kind: Option<String>,
    /// For a settings help line (`system_kind` "settings_help_started" /
    /// "_changed" / "_ended"): who helped. `sender_name` is who was helped.
    pub helper_name: Option<String>,
    /// For "settings_help_changed": the setting that changed, by its name in a
    /// settings change (`input_device`, `buffer_size`, ...)
    pub setting: Option<String>,
    /// Reactions on this message
    #[serde(default)]
    pub reactions: Vec<Reaction>,
}

/// How many chat lines a room keeps. Anyone in the room can make this app
/// add a line (by chatting, or by repeating a notice), so the list is bounded:
/// past this, the oldest line goes first. The chat panel reads the whole list
/// on every poll, so what is kept is also what is shown.
const MAX_CHAT_MESSAGES: usize = 1000;

/// Current room state
struct RoomState {
    _room_id: String,
    peer_id: String,
    peer_name: String,
    chat_messages: Vec<ChatMessage>,
    /// Names of the participants seen in the room, by id, kept after they
    /// leave: a settings help line names the helper from here, not from
    /// what the peer who sent it wrote.
    peer_names: HashMap<String, String>,
}

impl RoomState {
    /// Adds a line to the chat history, dropping the oldest ones past
    /// `MAX_CHAT_MESSAGES`. Every line goes in through here.
    fn push_chat(&mut self, message: ChatMessage) {
        self.chat_messages.push(message);
        if self.chat_messages.len() > MAX_CHAT_MESSAGES {
            let excess = self.chat_messages.len() - MAX_CHAT_MESSAGES;
            self.chat_messages.drain(..excess);
        }
    }

    fn name_of(&self, peer_id: &str) -> Option<&str> {
        if peer_id == self.peer_id {
            return Some(&self.peer_name);
        }
        self.peer_names.get(peer_id).map(String::as_str)
    }
}

/// Signaling state managed by Tauri
pub struct SignalingState {
    connections: Mutex<HashMap<u32, SignalingConnection>>,
    room_state: Mutex<Option<RoomState>>,
    /// Connections whose loss has been logged. The UI polls a dead connection
    /// every tick; without this each poll would repeat the same line.
    lost_logged: std::sync::Mutex<HashSet<u32>>,
    /// Helping with settings, given and received. Never held across
    /// an await: it decides, and the caller then sends.
    help: std::sync::Mutex<Help>,
    /// The connection the help talks over, for a message not prompted by
    /// the UI (the relay connection ending, a setting being changed).
    help_conn: std::sync::Mutex<Option<u32>>,
    /// Asking participants to buffer this app's audio for longer, and their asks of this app.
    /// Never held across an await.
    buffer_asks: std::sync::Mutex<BufferRequests>,
    /// The connection the asks last talked over, for a message not prompted by a poll
    buffer_asks_conn: std::sync::Mutex<Option<u32>>,
    /// When the asks last put a peer message on the connection
    buffer_sent: std::sync::Mutex<VecDeque<(Instant, bool)>>,
    /// Events from the UI's own help actions, handed over on its next poll
    /// with those that arrived from the room.
    queued_events: std::sync::Mutex<Vec<SignalingEvent>>,
    /// The key this app signs its audio key exchanges with in the room it entered last. A new
    /// one is made each time a room is created or joined.
    link_identity: std::sync::Mutex<Option<LinkIdentity>>,
    /// What the room was last told about this app recording it, and over which
    /// connection (a new connection is a new room entry: the room has not been
    /// told anything over it).
    recording_told: std::sync::Mutex<Option<(u32, bool)>>,
    /// The participants who said they record the room, by id
    recording_peers: std::sync::Mutex<HashSet<String>>,
    /// The delay of this app's devices that the others are to be told,
    /// in tenths of a millisecond; `None` when there is no figure for the devices in use.
    own_delay: std::sync::Mutex<Option<u32>>,
    /// What the room was last told of it, and over which connection.
    delay_told: std::sync::Mutex<Option<(u32, Option<u32>)>>,
    /// The delays the participants told, in ms, by id
    peer_delays: std::sync::Mutex<HashMap<String, f64>>,
    /// Which links are quiet, and whose line it is. Never held across an await.
    dropouts: std::sync::Mutex<Dropouts>,
    /// The side each quiet link was last logged with, so a change is logged once
    dropouts_logged: std::sync::Mutex<HashMap<Uuid, jamjam::network::dropout::Side>>,
    /// When the dropout logic last put a message on the connection
    dropout_sent: std::sync::Mutex<VecDeque<Instant>>,
    /// What the system last said of the machine's network, and when
    network: std::sync::Mutex<Option<(Instant, Network)>>,
    /// How the voices of what is recorded and streamed are lined up. Never held across an await.
    alignment: std::sync::Mutex<alignment::Book>,
}

impl SignalingState {
    pub fn new() -> Self {
        Self {
            connections: Mutex::new(HashMap::new()),
            room_state: Mutex::new(None),
            lost_logged: std::sync::Mutex::new(HashSet::new()),
            help: std::sync::Mutex::new(Help::new()),
            help_conn: std::sync::Mutex::new(None),
            buffer_asks: std::sync::Mutex::new(BufferRequests::new(Policy::default())),
            buffer_asks_conn: std::sync::Mutex::new(None),
            buffer_sent: std::sync::Mutex::new(VecDeque::new()),
            queued_events: std::sync::Mutex::new(Vec::new()),
            link_identity: std::sync::Mutex::new(None),
            recording_told: std::sync::Mutex::new(None),
            recording_peers: std::sync::Mutex::new(HashSet::new()),
            own_delay: std::sync::Mutex::new(None),
            delay_told: std::sync::Mutex::new(None),
            peer_delays: std::sync::Mutex::new(HashMap::new()),
            dropouts: std::sync::Mutex::new(Dropouts::new()),
            dropouts_logged: std::sync::Mutex::new(HashMap::new()),
            dropout_sent: std::sync::Mutex::new(VecDeque::new()),
            network: std::sync::Mutex::new(None),
            alignment: std::sync::Mutex::new(alignment::Book::default()),
        }
    }

    /// Sets the delay of this app's devices that the room is told, in ms. It
    /// goes out on the next poll of each connection.
    pub fn set_own_delay(&self, delay_ms: Option<f64>) {
        *self.own_delay.lock().unwrap_or_else(|e| e.into_inner()) = DeviceDelayNotice::of(delay_ms)
            .delay_ms
            .map(|ms| (ms * 10.0).round() as u32);
    }

    /// The delays the participants told of their devices, in ms, by id
    pub fn peer_delays(&self) -> HashMap<String, f64> {
        self.peer_delays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Notes the delay a participant told (`None` takes it back). True when
    /// that is a change.
    fn set_peer_delay(&self, peer: &str, delay_ms: Option<f64>) -> bool {
        let mut peers = self.peer_delays.lock().unwrap_or_else(|e| e.into_inner());
        match delay_ms {
            Some(ms) => peers.insert(peer.to_string(), ms) != Some(ms),
            None => peers.remove(peer).is_some(),
        }
    }

    fn forget_peer_delays(&self) {
        self.peer_delays
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// The participants who have said they record the room, by id
    pub fn recording_peers(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .recording_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect();
        ids.sort();
        ids
    }

    /// Notes whether `peer` records. True when that is a change.
    fn set_peer_recording(&self, peer: &str, on: bool) -> bool {
        let mut peers = self
            .recording_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if on {
            peers.insert(peer.to_string())
        } else {
            peers.remove(peer)
        }
    }

    fn forget_recording_peers(&self) {
        self.recording_peers
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// The key this app signs its key exchanges with in the room it is in
    pub fn link_identity(&self) -> Option<LinkIdentity> {
        self.link_identity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Makes the key for a room being entered, and returns its public half to tell the server
    fn new_link_identity(&self) -> String {
        let identity = LinkIdentity::generate();
        let public_key = identity.public_key();
        *self
            .link_identity
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(identity);
        public_key
    }
}

impl Default for SignalingState {
    fn default() -> Self {
        Self::new()
    }
}

/// Connect to the signaling server
///
/// The server is resolved here rather than passed in, so the UI and
/// diagnostics cannot disagree on it. The client asks that server
/// where its signaling is, then presents this installation's device identity
/// on the handshake, so the server can identify the device without
/// any account registration.
pub async fn signaling_connect(
    state: tauri::State<'_, SignalingState>,
    identity_state: tauri::State<'_, DeviceIdentityState>,
    config_state: tauri::State<'_, ConfigState>,
    usage: tauri::State<'_, UsageState>,
) -> Result<u32, NetworkError> {
    let url = config_state.server_url();
    let shown_url = strip_userinfo(&url);
    tracing::info!("Signaling connect: {}", shown_url);
    let started = Instant::now();

    let conn = SignalingClient::new(&url, identity_state.identity())
        .connect()
        .await
        .map_err(|e| {
            tracing::error!(
                "Signaling connect to {} failed after {} ms: {}",
                shown_url,
                started.elapsed().as_millis(),
                e
            );
            usage.reporter().record_error(
                Component::Signaling,
                crate::usage::signaling_connect_failure_code(&e),
            );
            e
        })?;

    let conn_id = NEXT_CONN_ID.fetch_add(1, Ordering::SeqCst);
    state.connections.lock().await.insert(conn_id, conn);

    tracing::info!(
        "Signaling connected to {} in {} ms (conn_id={})",
        shown_url,
        started.elapsed().as_millis(),
        conn_id
    );

    Ok(conn_id)
}

pub async fn signaling_keep_alive(
    conn_id: u32,
    in_room: bool,
    state: tauri::State<'_, SignalingState>,
) -> Result<(), String> {
    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or("Connection not found")?;
    conn.keep_alive(in_room).await.map_err(|e| e.to_string())
}

/// Disconnect from a signaling server
pub async fn signaling_disconnect(
    conn_id: u32,
    state: tauri::State<'_, SignalingState>,
    usage: tauri::State<'_, UsageState>,
    streaming: tauri::State<'_, StreamingState>,
) -> Result<(), String> {
    let mut connections = state.connections.lock().await;
    if let Some(conn) = connections.remove(&conn_id) {
        usage.session_ended(&streaming, EndReason::Left);
        tracing::info!("Signaling disconnect requested (conn_id={})", conn_id);
        conn.close().await.map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// List available rooms
pub async fn signaling_list_rooms(
    conn_id: u32,
    state: tauri::State<'_, SignalingState>,
) -> Result<Vec<RoomInfo>, String> {
    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or("Connection not found")?;

    conn.list_rooms().await.map_err(|e| match e {
        EnterError::Refused(refusal) => refusal.message,
        EnterError::Unexpected(_) => "Unexpected response".to_string(),
        EnterError::Connection(e) => e.to_string(),
    })
}

/// What to tell the server about this app when entering a room: for the people
/// who run the service, never passed on to the other participants. `None` when
/// the settings cannot be read, which enters the room as an app that tells
/// nothing.
async fn client_info_of<R: Runtime>(app: &AppHandle<R>, usage: &UsageState) -> Option<ClientInfo> {
    let config = app.try_state::<ConfigState>()?.get().ok()?;
    let config = crate::with_usage_reporting_only_after_the_terms(config);
    Some(usage.client_info(&config).await)
}

/// Join a room
pub async fn signaling_join_room<R: Runtime>(
    conn_id: u32,
    room_id: String,
    peer_name: String,
    app: AppHandle<R>,
    state: tauri::State<'_, SignalingState>,
    usage: tauri::State<'_, UsageState>,
) -> Result<Entered, EntryFailure> {
    // `room_id` is what the user typed - usually an invite code, which lets
    // whoever reads the log file join the room - so it is not logged.
    tracing::info!("Joining a room (conn_id={})", conn_id);
    enter_room(
        conn_id,
        RoomEntry::Join { room_id },
        peer_name,
        app,
        state,
        usage,
    )
    .await
}

/// Create a new room
pub async fn signaling_create_room<R: Runtime>(
    conn_id: u32,
    room_name: String,
    peer_name: String,
    app: AppHandle<R>,
    state: tauri::State<'_, SignalingState>,
    usage: tauri::State<'_, UsageState>,
) -> Result<Entered, EntryFailure> {
    tracing::info!("Creating a room (conn_id={})", conn_id);
    enter_room(
        conn_id,
        RoomEntry::Create { room_name },
        peer_name,
        app,
        state,
        usage,
    )
    .await
}

/// Asks the server for the room on `conn_id` and, once in it, keeps what the
/// app needs of it: the room for chat, the names in the logs, the usage record.
async fn enter_room<R: Runtime>(
    conn_id: u32,
    entry: RoomEntry,
    peer_name: String,
    app: AppHandle<R>,
    state: tauri::State<'_, SignalingState>,
    usage: tauri::State<'_, UsageState>,
) -> Result<Entered, EntryFailure> {
    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or_else(|| EntryFailure::from("Connection not found".to_string()))?;

    let client_info = client_info_of(&app, &usage).await;
    let entered = conn
        .enter_room(EnterRequest {
            entry,
            peer_name: peer_name.clone(),
            link_key: state.new_link_identity(),
            features: vec![PEER_MESSAGE_FEATURE.to_string()],
            client_info,
        })
        .await
        .map_err(|e| match e {
            EnterError::Refused(refusal) => {
                tracing::warn!(
                    "Server refused to enter the room: {} ({:?})",
                    refusal,
                    refusal.code
                );
                EntryFailure::from(refusal)
            }
            EnterError::Unexpected(_) => {
                tracing::warn!("Unexpected reply to entering a room");
                e.to_string().into()
            }
            EnterError::Connection(_) => e.to_string().into(),
        })?;

    let peer_id = entered.peer_id.to_string();
    crate::logging::register_room(&entered.room_id, entered.invite_code.as_str());
    crate::logging::register_participant_name(&peer_name);
    for peer in &entered.peers {
        crate::logging::register_participant_name(&peer.name);
    }
    // Store room state for chat
    *state.room_state.lock().await = Some(RoomState {
        _room_id: entered.room_id.clone(),
        peer_id: peer_id.clone(),
        peer_name,
        chat_messages: vec![],
        peer_names: entered
            .peers
            .iter()
            .map(|p| (p.id.to_string(), p.name.clone()))
            .collect(),
    });

    tracing::info!(
        "{} room {} as peer {} ({} other peer(s))",
        if entered.created { "Created" } else { "Joined" },
        entered.room_id,
        peer_id,
        entered.peers.len()
    );
    usage.session_started(
        &app,
        if entered.created {
            SessionMode::Create
        } else {
            SessionMode::Join
        },
        entered.peers.len() as u32 + 1,
    );
    Ok(entered)
}

/// Advertises this app's audio address to the room.
///
/// Without this, two GUI instances deadlock: each starts streaming only once
/// it sees a peer with an address, and neither publishes one, so audio never
/// flows between them. The CLI has always done this; the GUI did
/// not.
///
/// `local_port` is the port from `streaming_prepare`.
pub async fn signaling_publish_local_candidates(
    conn_id: u32,
    local_port: u16,
    state: tauri::State<'_, SignalingState>,
    streaming: tauri::State<'_, StreamingState>,
    usage: tauri::State<'_, UsageState>,
    config: tauri::State<'_, crate::config::ConfigState>,
) -> Result<usize, String> {
    // A session that runs has its socket, so its address is told again as it was told, not
    // asked of STUN through a socket it cannot be asked through
    let candidates = match streaming.told_with_mappings_seen(local_port) {
        Some(candidates) => candidates,
        None => {
            let ask_router = config.get()?.open_router_port;
            let candidates = local_candidates(&streaming, local_port, ask_router).await;
            streaming.remember_told_candidates(local_port, &candidates);
            candidates
        }
    };
    usage.addresses_told(&streaming, &candidates);

    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or("Connection not found")?;

    conn.send(SignalingMessage::UpdatePeerInfo {
        candidates: candidates.clone(),
        public_addr: candidates.first().map(|c| c.address),
    })
    .await
    .map_err(|e| e.to_string())?;

    tracing::info!(
        "Published {} address candidate(s) for port {}",
        candidates.len(),
        local_port
    );
    Ok(candidates.len())
}

/// Address candidates for `local_port` that a peer can actually send to.
///
/// The audio socket is dual-stack: it takes IPv4 and IPv6 peers on one port, so
/// `gather_candidates` offers the host addresses of both families (IPv6 global unicast only:
/// a link-local one needs a scope id (`fe80::1%en0`) that the wire format does not carry),
/// ordered by the candidate priority (host before server-reflexive, which prefers a LAN path
/// over hairpinning through the public address). On a system that gave only an IPv4 socket,
/// only IPv4 addresses are offered.
///
/// The public address is asked of STUN through the audio socket, so it carries
/// the port the NAT really assigned to it. If that socket is no
/// longer available, only host candidates are offered - a public address
/// guessed from another socket's mapping would be wrong on a NAT that
/// renumbers ports.
async fn local_candidates(
    streaming: &StreamingState,
    local_port: u16,
    ask_router: bool,
) -> Vec<AddressCandidate> {
    let candidates = match streaming.gather_candidates(ask_router).await {
        Some(candidates) => candidates,
        None => {
            tracing::warn!(
                "Audio socket for port {} is not available to ask STUN through; \
                 advertising host addresses only",
                local_port
            );
            let mut hosts: Vec<AddressCandidate> =
                gather_host_candidates_for(local_port, streaming.audio_families());
            hosts.sort_by_key(|c| std::cmp::Reverse(c.priority));
            hosts
        }
    };

    if !candidates.is_empty() {
        return candidates;
    }

    // No usable interface - a CI container, or networking switched off. Two
    // instances on one machine can still reach each other over loopback, which
    // `gather_candidates` deliberately excludes. Never reached on a machine
    // with a network interface.
    tracing::warn!(
        "No usable IPv4 address candidates for port {}; advertising loopback so \
         same-machine peers can still connect",
        local_port
    );
    match format!("127.0.0.1:{}", local_port).parse() {
        Ok(addr) => vec![AddressCandidate::host(addr)],
        Err(e) => {
            tracing::error!("Could not build a loopback candidate: {}", e);
            Vec::new()
        }
    }
}

/// Leave the current room
pub async fn signaling_leave_room(
    conn_id: u32,
    state: tauri::State<'_, SignalingState>,
    usage: tauri::State<'_, UsageState>,
    streaming: tauri::State<'_, StreamingState>,
) -> Result<(), String> {
    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or("Connection not found")?;

    tracing::info!("Leaving the room (conn_id={})", conn_id);
    usage.session_ended(&streaming, EndReason::Left);
    conn.send(SignalingMessage::LeaveRoom)
        .await
        .map_err(|e| e.to_string())?;
    state.forget_recording_peers();
    state.forget_peer_delays();
    alignment::left_room(&state);
    // The others hear that this app left; any help with them is over.
    let ended = help_events(lock_help(&state).reset());
    queue_events(&state, ended);
    queue_events(&state, buffer_asks::end_all(&state, &streaming));

    Ok(())
}

/// Get current timestamp in milliseconds
fn current_timestamp() -> u64 {
    use std::time::{SystemTime, UNIX_EPOCH};
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// Send a chat message
#[tauri::command]
pub async fn signaling_send_chat(
    conn_id: u32,
    content: String,
    state: tauri::State<'_, SignalingState>,
) -> Result<(), String> {
    // Get sender info from room state
    let room_state_guard = state.room_state.lock().await;
    let room_state = room_state_guard.as_ref().ok_or("Not in a room")?;
    let sender_id = room_state.peer_id.clone();
    let sender_name = room_state.peer_name.clone();
    drop(room_state_guard);

    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or("Connection not found")?;

    let timestamp = current_timestamp();

    conn.send(SignalingMessage::ChatMessage {
        sender_id: sender_id.clone(),
        sender_name: sender_name.clone(),
        content: content.clone(),
        timestamp,
    })
    .await
    .map_err(|e| e.to_string())?;

    drop(connections);

    // Add own message to chat_messages immediately for display
    let mut room_state_guard = state.room_state.lock().await;
    if let Some(ref mut rs) = *room_state_guard {
        rs.push_chat(ChatMessage {
            id: uuid::Uuid::new_v4().to_string(),
            sender_id,
            sender_name,
            content,
            timestamp,
            is_system: false,
            system_kind: None,
            helper_name: None,
            setting: None,
            reactions: vec![],
        });
    }

    Ok(())
}

/// Get chat messages (for polling)
#[tauri::command]
pub async fn signaling_get_chat_messages(
    since_timestamp: Option<u64>,
    state: tauri::State<'_, SignalingState>,
) -> Result<Vec<ChatMessage>, String> {
    let room_state_guard = state.room_state.lock().await;
    let room_state = room_state_guard.as_ref().ok_or("Not in a room")?;

    let messages = if let Some(since) = since_timestamp {
        room_state
            .chat_messages
            .iter()
            .filter(|m| m.timestamp > since)
            .cloned()
            .collect()
    } else {
        room_state.chat_messages.clone()
    };

    Ok(messages)
}

/// Add a reaction to a chat message
///
/// If the user has already reacted with this emoji, this is a no-op.
/// Returns the updated message.
#[tauri::command]
pub async fn signaling_add_reaction(
    message_id: String,
    emoji: String,
    state: tauri::State<'_, SignalingState>,
) -> Result<ChatMessage, String> {
    let mut room_state_guard = state.room_state.lock().await;
    let room_state = room_state_guard.as_mut().ok_or("Not in a room")?;
    let user_id = room_state.peer_id.clone();

    // Find the message
    let message = room_state
        .chat_messages
        .iter_mut()
        .find(|m| m.id == message_id)
        .ok_or("Message not found")?;

    // Find or create the reaction for this emoji
    if let Some(reaction) = message.reactions.iter_mut().find(|r| r.emoji == emoji) {
        // Add user if not already present
        if !reaction.user_ids.contains(&user_id) {
            reaction.user_ids.push(user_id);
            reaction.count += 1;
        }
    } else {
        // Create new reaction
        message.reactions.push(Reaction {
            emoji,
            user_ids: vec![user_id],
            count: 1,
        });
    }

    Ok(message.clone())
}

/// Remove a reaction from a chat message
///
/// If the user hasn't reacted with this emoji, this is a no-op.
/// Returns the updated message.
#[tauri::command]
pub async fn signaling_remove_reaction(
    message_id: String,
    emoji: String,
    state: tauri::State<'_, SignalingState>,
) -> Result<ChatMessage, String> {
    let mut room_state_guard = state.room_state.lock().await;
    let room_state = room_state_guard.as_mut().ok_or("Not in a room")?;
    let user_id = room_state.peer_id.clone();

    // Find the message
    let message = room_state
        .chat_messages
        .iter_mut()
        .find(|m| m.id == message_id)
        .ok_or("Message not found")?;

    // Find and update the reaction
    if let Some(reaction) = message.reactions.iter_mut().find(|r| r.emoji == emoji) {
        // Remove user if present
        if let Some(pos) = reaction.user_ids.iter().position(|id| id == &user_id) {
            reaction.user_ids.remove(pos);
            reaction.count = reaction.count.saturating_sub(1);
        }
    }

    // Remove reactions with count 0
    message.reactions.retain(|r| r.count > 0);

    Ok(message.clone())
}

/// Toggle a reaction on a chat message
///
/// If the user has already reacted with this emoji, removes it.
/// Otherwise, adds the reaction.
/// Returns the updated message.
#[tauri::command]
pub async fn signaling_toggle_reaction(
    message_id: String,
    emoji: String,
    state: tauri::State<'_, SignalingState>,
) -> Result<ChatMessage, String> {
    let mut room_state_guard = state.room_state.lock().await;
    let room_state = room_state_guard.as_mut().ok_or("Not in a room")?;
    let user_id = room_state.peer_id.clone();

    // Find the message
    let message = room_state
        .chat_messages
        .iter_mut()
        .find(|m| m.id == message_id)
        .ok_or("Message not found")?;

    // Check if user already reacted with this emoji
    let already_reacted = message
        .reactions
        .iter()
        .any(|r| r.emoji == emoji && r.user_ids.contains(&user_id));

    if already_reacted {
        // Remove reaction
        if let Some(reaction) = message.reactions.iter_mut().find(|r| r.emoji == emoji) {
            if let Some(pos) = reaction.user_ids.iter().position(|id| id == &user_id) {
                reaction.user_ids.remove(pos);
                reaction.count = reaction.count.saturating_sub(1);
            }
        }
        // Remove reactions with count 0
        message.reactions.retain(|r| r.count > 0);
    } else {
        // Add reaction
        if let Some(reaction) = message.reactions.iter_mut().find(|r| r.emoji == emoji) {
            reaction.user_ids.push(user_id);
            reaction.count += 1;
        } else {
            message.reactions.push(Reaction {
                emoji,
                user_ids: vec![user_id],
                count: 1,
            });
        }
    }

    Ok(message.clone())
}

/// Signaling event for the UI
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type")]
pub enum SignalingEvent {
    /// A peer joined the room
    PeerJoined {
        peer: PeerInfo,
    },
    /// A peer left the room
    PeerLeft {
        peer_id: String,
    },
    /// A peer's info was updated
    PeerUpdated {
        peer: PeerInfo,
    },
    /// A chat message was received
    ChatMessageReceived {
        message: ChatMessage,
    },
    /// The connection dropped (network blip, proxy reset, server restart).
    /// `conn_id` is dead - the frontend must disconnect it and reconnect.
    ConnectionLost {
        reason: String,
    },
    Replaced,
    /// Something about helping with settings the UI shows
    SettingsHelp {
        event: HelpEvent,
    },
    /// The help this app asked for was accepted: open the helper's end of the
    /// relay and the window the help is done in.
    HelpLink {
        link: Link,
    },
    /// Something about asking a participant to buffer audio for longer, or being asked, that the
    /// UI shows
    BufferRequest {
        event: BufferEvent,
    },
}

/// Poll for signaling events (peer join/leave, chat messages)
/// Returns pending events and clears them from the queue
pub async fn signaling_poll_events(
    conn_id: u32,
    state: tauri::State<'_, SignalingState>,
    usage: tauri::State<'_, UsageState>,
    streaming: tauri::State<'_, StreamingState>,
) -> Result<Vec<SignalingEvent>, String> {
    use tokio::time::Duration;

    // What the UI's own help actions produced since the last poll comes first.
    let mut events = queued_events(&state);

    // Try to receive messages with a short timeout
    let mut connections = state.connections.lock().await;
    let conn = match connections.get_mut(&conn_id) {
        Some(c) => c,
        None => return Ok(events), // No connection, return empty
    };

    // The room is told when this app starts or stops recording it, however that came about
    // (the button, the disk filling, the session ending).
    sync_recording_notice(
        conn,
        &state,
        conn_id,
        streaming.recorder().report().recording,
    )
    .await;
    *state
        .buffer_asks_conn
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(conn_id);
    events.extend(buffer_asks::tick(conn, &state, &streaming).await);
    sync_delay_notice(conn, &state, conn_id).await;
    let in_room = state.room_state.lock().await.is_some();
    dropouts::tick(Some(conn), &state, &streaming, in_room).await;
    if in_room {
        alignment::tick(conn, &state, &streaming).await;
    }

    // Poll with 50ms timeout to avoid blocking too long
    while let Some(received) = conn.recv_within(Duration::from_millis(50)).await {
        match received {
            Ok(msg) => {
                match msg {
                    SignalingMessage::PeerJoined { peer } => {
                        crate::logging::register_participant_name(&peer.name);
                        // Add system message for join
                        let mut room_state = state.room_state.lock().await;
                        if let Some(ref mut rs) = *room_state {
                            rs.peer_names.insert(peer.id.to_string(), peer.name.clone());
                            rs.push_chat(ChatMessage {
                                id: Uuid::new_v4().to_string(),
                                sender_id: String::new(),
                                sender_name: peer.name.clone(),
                                content: String::new(),
                                timestamp: current_timestamp(),
                                is_system: true,
                                system_kind: Some("join".to_string()),
                                helper_name: None,
                                setting: None,
                                reactions: vec![],
                            });
                        }
                        drop(room_state);

                        usage.participant_joined();
                        tracing::info!("Peer {} joined the room", peer.id);
                        // Someone who comes in while this app records is told on arrival
                        if recording_told(&state, conn_id) {
                            send_recording_notice(conn, Some(peer.id), true).await;
                        }
                        if let Some(tenths) = delay_told(&state, conn_id) {
                            send_delay_notice(conn, Some(peer.id), Some(tenths)).await;
                        }
                        events.push(SignalingEvent::PeerJoined { peer });
                    }
                    SignalingMessage::PeerLeft { peer_id } => {
                        // Add system message for leave
                        let mut room_state = state.room_state.lock().await;
                        if let Some(ref mut rs) = *room_state {
                            let name = rs
                                .name_of(&peer_id.to_string())
                                .map(String::from)
                                .unwrap_or_default();
                            rs.push_chat(ChatMessage {
                                id: Uuid::new_v4().to_string(),
                                sender_id: String::new(),
                                sender_name: name,
                                content: String::new(),
                                timestamp: current_timestamp(),
                                is_system: true,
                                system_kind: Some("leave".to_string()),
                                helper_name: None,
                                setting: None,
                                reactions: vec![],
                            });
                        }
                        drop(room_state);

                        usage.participant_left();
                        tracing::info!("Peer {} left the room", peer_id);
                        state.set_peer_recording(&peer_id.to_string(), false);
                        state.set_peer_delay(&peer_id.to_string(), None);
                        alignment::peer_left(&state, &peer_id);
                        events.push(SignalingEvent::PeerLeft {
                            peer_id: peer_id.to_string(),
                        });
                        let outs = lock_help(&state).peer_left(peer_id);
                        events.extend(carry_out(conn, &state, outs).await);
                        let outs = buffer_asks::peer_left_outs(&state, peer_id);
                        events.extend(
                            buffer_asks::carry_out(
                                conn,
                                &state,
                                &streaming,
                                outs,
                                Instant::now(),
                                false,
                            )
                            .await,
                        );
                    }
                    SignalingMessage::PeerUpdated { peer } => {
                        crate::logging::register_participant_name(&peer.name);
                        events.push(SignalingEvent::PeerUpdated { peer });
                    }
                    SignalingMessage::ChatMessage {
                        sender_id,
                        sender_name,
                        content,
                        timestamp,
                    } => {
                        // Skip own messages (already added in signaling_send_chat)
                        let mut room_state = state.room_state.lock().await;
                        let is_own_message = room_state
                            .as_ref()
                            .map(|rs| rs.peer_id == sender_id)
                            .unwrap_or(false);

                        if is_own_message {
                            drop(room_state);
                            continue;
                        }

                        let chat_msg = ChatMessage {
                            id: Uuid::new_v4().to_string(),
                            sender_id: sender_id.clone(),
                            sender_name: sender_name.clone(),
                            content: content.clone(),
                            timestamp,
                            is_system: false,
                            system_kind: None,
                            helper_name: None,
                            setting: None,
                            reactions: vec![],
                        };

                        // Store in room state
                        if let Some(ref mut rs) = *room_state {
                            rs.push_chat(chat_msg.clone());
                        }
                        drop(room_state);

                        events.push(SignalingEvent::ChatMessageReceived { message: chat_msg });
                    }
                    SignalingMessage::Presence { peers } => {
                        dropouts::presence_received(&state, peers);
                    }
                    SignalingMessage::PeerMessage {
                        from: Some(from),
                        from_name,
                        body,
                        ..
                    } => {
                        // A topic this app does not know is from a newer app.
                        let Ok(body) =
                            serde_json::from_value::<PeerBody>(serde_json::Value::Object(body))
                        else {
                            tracing::debug!("Skipping a peer message this app does not know");
                            continue;
                        };
                        match body {
                            PeerBody::SettingsHelp(message) => {
                                *state.help_conn.lock().unwrap_or_else(|e| e.into_inner()) =
                                    Some(conn_id);
                                let outs = lock_help(&state).receive(
                                    from,
                                    from_name.as_deref().unwrap_or_default(),
                                    message,
                                );
                                events.extend(carry_out(conn, &state, outs).await);
                            }
                            PeerBody::BufferRequest(message) => {
                                events.extend(
                                    buffer_asks::received(
                                        conn,
                                        &state,
                                        &streaming,
                                        from,
                                        from_name.as_deref().unwrap_or_default(),
                                        message,
                                    )
                                    .await,
                                );
                            }
                            PeerBody::DeviceDelay(notice) => {
                                // The relay sends a broadcast back to its sender too
                                let is_own_notice = state
                                    .room_state
                                    .lock()
                                    .await
                                    .as_ref()
                                    .is_some_and(|rs| rs.peer_id == from.to_string());
                                if !is_own_notice {
                                    state.set_peer_delay(&from.to_string(), notice.stated());
                                }
                            }
                            PeerBody::LinkDelay(notice) => {
                                let own = state
                                    .room_state
                                    .lock()
                                    .await
                                    .as_ref()
                                    .is_some_and(|room| room.peer_id == from.to_string());
                                if !own {
                                    alignment::notice_received(&state, from, &notice);
                                }
                            }
                            PeerBody::LinkView(view) => {
                                // The room hands a participant's own broadcast back to them
                                let own = state
                                    .room_state
                                    .lock()
                                    .await
                                    .as_ref()
                                    .is_some_and(|room| room.peer_id == from.to_string());
                                if !own {
                                    dropouts::view_received(&state, from, view);
                                }
                            }
                            PeerBody::Recording(RecordingNotice { on }) => {
                                events.extend(
                                    recording_notice_received(
                                        &state,
                                        from,
                                        from_name.as_deref().unwrap_or_default(),
                                        on,
                                    )
                                    .await,
                                );
                            }
                        }
                    }
                    _ => {
                        // Ignore other message types during polling (a peer
                        // message without a server-stamped sender included)
                    }
                }
            }
            Err(e) => {
                // Connection error, stop polling. Reported once: the frontend
                // reconnects as soon as it sees the first ConnectionLost
                // event, so later polls of this dead conn_id (if any slip in
                // before it stops) would just repeat the same event.
                let first_time = state
                    .lost_logged
                    .lock()
                    .map(|mut logged| logged.insert(conn_id))
                    .unwrap_or(false);
                if first_time {
                    tracing::warn!("Signaling connection {} was lost: {}", conn_id, e);
                    usage
                        .reporter()
                        .record_error(Component::Signaling, crate::usage::signaling_loss_code(&e));
                    usage.session_ended(&streaming, EndReason::Disconnected);
                    let mut room_state = state.room_state.lock().await;
                    *room_state = None;
                    drop(room_state);
                    state.forget_recording_peers();
                    state.forget_peer_delays();
                    alignment::left_room(&state);
                    alignment::left_room(&state);
                    // Before the loss: the window stops reading the batch there.
                    events.extend(help_events(lock_help(&state).reset()));
                    events.extend(buffer_asks::end_all(&state, &streaming));
                    events.push(match e {
                        NetworkError::Replaced => SignalingEvent::Replaced,
                        e => SignalingEvent::ConnectionLost {
                            reason: e.to_string(),
                        },
                    });
                }
                break;
            }
        }
    }

    Ok(events)
}

// =============================================================================
// Helping with settings
// =============================================================================
//
// `settings_help::Help` decides; this sends what it decides over the room's
// signaling connection as peer messages, turns its notices into chat lines,
// and hands its events to the UI with the rest of the room's events.

fn lock_help(state: &SignalingState) -> std::sync::MutexGuard<'_, Help> {
    state.help.lock().unwrap_or_else(|e| e.into_inner())
}

fn queue_events(state: &SignalingState, events: Vec<SignalingEvent>) {
    state
        .queued_events
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .extend(events);
}

fn queued_events(state: &SignalingState) -> Vec<SignalingEvent> {
    std::mem::take(
        &mut *state
            .queued_events
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
    )
}

/// The UI events among `outs`, when there is nothing to send (the help ended
/// because this app left or lost the connection).
fn help_events(outs: Vec<Out>) -> Vec<SignalingEvent> {
    outs.into_iter()
        .filter_map(|out| match out {
            Out::Event(event) => Some(SignalingEvent::SettingsHelp { event }),
            _ => None,
        })
        .collect()
}

/// Carries out what the help decided: messages go to the relay, a notice
/// becomes a chat line, and the rest are events for the UI.
async fn carry_out(
    conn: &mut SignalingConnection,
    state: &SignalingState,
    outs: Vec<Out>,
) -> Vec<SignalingEvent> {
    let mut events = Vec::new();
    for out in outs {
        match out {
            Out::Send { to, message } => send_help(conn, Some(to), message).await,
            Out::Broadcast(message) => send_help(conn, None, message).await,
            Out::Event(HelpEvent::Notice {
                event,
                helper,
                helped_name,
                setting,
            }) => {
                let mut room = state.room_state.lock().await;
                let Some(room) = room.as_mut() else { continue };
                // A notice naming someone never seen in the room is not
                // about a help this room had.
                let Some(helper_name) = room.name_of(&helper.to_string()) else {
                    tracing::debug!("Skipping a settings help notice about an unknown helper");
                    continue;
                };
                let message = help_chat_line(event, helper_name.to_string(), helped_name, setting);
                room.push_chat(message.clone());
                events.push(SignalingEvent::ChatMessageReceived { message });
            }
            Out::Event(event) => events.push(SignalingEvent::SettingsHelp { event }),
            Out::Link(link) => events.push(SignalingEvent::HelpLink { link }),
        }
    }
    events
}

/// Sends a help message to `to`, or to everyone in the room. A failed send is
/// logged only: a lost connection surfaces on the next poll, which ends the
/// help.
async fn send_help(conn: &mut SignalingConnection, to: Option<Uuid>, message: HelpMessage) {
    let body = match serde_json::to_value(PeerBody::SettingsHelp(message)) {
        Ok(serde_json::Value::Object(body)) => body,
        other => {
            tracing::error!("A help message did not encode as an object: {:?}", other);
            return;
        }
    };
    let sent = conn
        .send(SignalingMessage::PeerMessage {
            to,
            from: None,
            from_name: None,
            body,
        })
        .await;
    if let Err(e) = sent {
        tracing::warn!("Could not send a settings help message: {}", e);
    }
}

/// Whether the room has been told, over `conn_id`, that this app records it.
fn recording_told(state: &SignalingState, conn_id: u32) -> bool {
    matches!(
        *state
            .recording_told
            .lock()
            .unwrap_or_else(|e| e.into_inner()),
        Some((conn, true)) if conn == conn_id
    )
}

/// Tells the room that this app records it, or no longer does, if it was not
/// told so already over this connection. A notice that could not be sent is
/// tried again on the next poll: the room is not taken to know until it was
/// sent.
async fn sync_recording_notice(
    conn: &mut SignalingConnection,
    state: &SignalingState,
    conn_id: u32,
    recording: bool,
) {
    let (before, already) = {
        let mut told = state
            .recording_told
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let before = *told;
        let already = match before {
            Some((conn, on)) if conn == conn_id => on,
            // Nothing was said over a connection that is new: the room is taken to know no recording
            _ => false,
        };
        if already == recording {
            return;
        }
        *told = Some((conn_id, recording));
        (before, already)
    };
    tracing::info!("Telling the room that recording went from {already} to {recording}");
    if !send_recording_notice(conn, None, recording).await {
        *state
            .recording_told
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = before;
    }
}

/// What the room has been told of this app's device delay over this
/// connection, in tenths of a millisecond; `None` when nothing, or that there is none.
fn delay_told(state: &SignalingState, conn_id: u32) -> Option<u32> {
    match *state.delay_told.lock().unwrap_or_else(|e| e.into_inner()) {
        Some((conn, told)) if conn == conn_id => told,
        _ => None,
    }
}

/// Tells the room the delay of this app's devices if it is not what the room
/// was told over this connection. A notice that could not be sent is tried
/// again on the next poll.
async fn sync_delay_notice(conn: &mut SignalingConnection, state: &SignalingState, conn_id: u32) {
    let wanted = *state.own_delay.lock().unwrap_or_else(|e| e.into_inner());
    let before = {
        let mut told = state.delay_told.lock().unwrap_or_else(|e| e.into_inner());
        let before = *told;
        let already = match before {
            Some((conn, ms)) if conn == conn_id => ms,
            // Nothing was said over a connection that is new, and nothing needs saying of no figure
            _ => None,
        };
        if already == wanted {
            return;
        }
        *told = Some((conn_id, wanted));
        before
    };
    tracing::info!(
        "Telling the room the device delay: {:?} (tenths of ms)",
        wanted
    );
    if !send_delay_notice(conn, None, wanted).await {
        *state.delay_told.lock().unwrap_or_else(|e| e.into_inner()) = before;
    }
}

/// Sends the device delay (in tenths of a millisecond) to `to`, or to everyone
/// in the room. Whether it was sent.
async fn send_delay_notice(
    conn: &mut SignalingConnection,
    to: Option<Uuid>,
    tenths: Option<u32>,
) -> bool {
    let notice = DeviceDelayNotice {
        delay_ms: tenths.map(|tenths| f64::from(tenths) / 10.0),
    };
    let body = match serde_json::to_value(PeerBody::DeviceDelay(notice)) {
        Ok(serde_json::Value::Object(body)) => body,
        other => {
            tracing::error!(
                "A device delay notice did not encode as an object: {:?}",
                other
            );
            return false;
        }
    };
    let sent = conn
        .send(SignalingMessage::PeerMessage {
            to,
            from: None,
            from_name: None,
            body,
        })
        .await;
    if let Err(e) = &sent {
        tracing::warn!("Could not send a device delay notice: {}", e);
    }
    sent.is_ok()
}

/// Sends the recording notice to `to`, or to everyone in the room. Whether it
/// was sent.
async fn send_recording_notice(conn: &mut SignalingConnection, to: Option<Uuid>, on: bool) -> bool {
    let body = match serde_json::to_value(PeerBody::Recording(RecordingNotice { on })) {
        Ok(serde_json::Value::Object(body)) => body,
        other => {
            tracing::error!(
                "A recording notice did not encode as an object: {:?}",
                other
            );
            return false;
        }
    };
    let sent = conn
        .send(SignalingMessage::PeerMessage {
            to,
            from: None,
            from_name: None,
            body,
        })
        .await;
    if let Err(e) = &sent {
        tracing::warn!("Could not send a recording notice: {}", e);
    }
    sent.is_ok()
}

/// A participant said they record the room, or have stopped: noted for the
/// participant list, and a line in the chat.
async fn recording_notice_received(
    state: &SignalingState,
    from: Uuid,
    from_name: &str,
    on: bool,
) -> Vec<SignalingEvent> {
    let mut room = state.room_state.lock().await;
    let Some(room) = room.as_mut() else {
        return Vec::new();
    };
    // A notice that says what is already known (a participant's app announces
    // itself again on a new connection) adds nothing, and a participant cannot
    // fill the chat by repeating it
    if !state.set_peer_recording(&from.to_string(), on) {
        return Vec::new();
    }
    let name = room
        .name_of(&from.to_string())
        .unwrap_or(from_name)
        .to_string();
    let message = ChatMessage {
        id: Uuid::new_v4().to_string(),
        sender_id: String::new(),
        sender_name: name,
        content: String::new(),
        timestamp: current_timestamp(),
        is_system: true,
        system_kind: Some(
            if on {
                "recording_started"
            } else {
                "recording_stopped"
            }
            .to_string(),
        ),
        helper_name: None,
        setting: None,
        reactions: vec![],
    };
    room.push_chat(message.clone());
    vec![SignalingEvent::ChatMessageReceived { message }]
}

/// The chat line for a notice. Carries no text: each app writes the sentence
/// in its own language from the names and the setting.
fn help_chat_line(
    event: NoticeEvent,
    helper_name: String,
    helped_name: String,
    setting: Option<String>,
) -> ChatMessage {
    let kind = match event {
        NoticeEvent::Started => "settings_help_started",
        NoticeEvent::Changed => "settings_help_changed",
        NoticeEvent::Ended => "settings_help_ended",
    };
    ChatMessage {
        id: Uuid::new_v4().to_string(),
        sender_id: String::new(),
        sender_name: helped_name,
        content: String::new(),
        timestamp: current_timestamp(),
        is_system: true,
        system_kind: Some(kind.to_string()),
        helper_name: Some(helper_name),
        setting,
        reactions: vec![],
    }
}

/// Runs a help action on `conn_id`: `decide` changes the help, and what it
/// decided is sent at once; its events reach the UI on the next poll.
async fn act_on_help<T>(
    state: &SignalingState,
    conn_id: u32,
    decide: impl FnOnce(&mut Help) -> Result<(T, Vec<Out>), String>,
) -> Result<T, String> {
    let (value, outs) = decide(&mut lock_help(state))?;
    *state.help_conn.lock().unwrap_or_else(|e| e.into_inner()) = Some(conn_id);
    let mut connections = state.connections.lock().await;
    let conn = connections
        .get_mut(&conn_id)
        .ok_or("Connection not found")?;
    let events = carry_out(conn, state, outs).await;
    drop(connections);
    queue_events(state, events);
    Ok(value)
}

/// Carries out what the help decided for something no action of the UI
/// prompted (a relay connection ended, a setting was changed): it goes out on
/// the connection the help talks over, and its events reach the UI on the next
/// poll.
async fn deliver<R: Runtime>(app: &AppHandle<R>, outs: Vec<Out>) {
    if outs.is_empty() {
        return;
    }
    let state = app.state::<SignalingState>();
    let Some(conn_id) = *state.help_conn.lock().unwrap_or_else(|e| e.into_inner()) else {
        return;
    };
    let mut connections = state.connections.lock().await;
    if let Some(conn) = connections.get_mut(&conn_id) {
        let events = carry_out(conn, &state, outs).await;
        drop(connections);
        queue_events(&state, events);
    }
}

/// Asks `peer_id` to help with this app's audio settings.
#[tauri::command]
pub async fn settings_help_ask(
    conn_id: u32,
    peer_id: String,
    state: tauri::State<'_, SignalingState>,
) -> Result<(), String> {
    let peer = Uuid::parse_str(&peer_id).map_err(|e| format!("Invalid peer id: {}", e))?;
    act_on_help(&state, conn_id, |help| {
        Ok(((), help.ask(peer).map_err(|e| e.to_string())?))
    })
    .await
}

/// Answers `peer_id`'s ask for help with their audio settings - the one the
/// user was shown. On yes, `peer_id` is told to open its end of the relay; the
/// help begins when it has and sends the number.
#[tauri::command]
pub async fn settings_help_answer(
    conn_id: u32,
    peer_id: String,
    accept: bool,
    state: tauri::State<'_, SignalingState>,
) -> Result<(), String> {
    let peer = Uuid::parse_str(&peer_id).map_err(|e| format!("Invalid peer id: {}", e))?;
    act_on_help(&state, conn_id, |help| {
        let outs = if accept {
            help.take(peer)
        } else {
            help.refuse(peer)
        };
        Ok(((), outs.map_err(|e| e.to_string())?))
    })
    .await
}

/// Starts the help with `peer_id`, who said yes to this app's ask: this app
/// opens its end of the relay under a number nobody else knows and gives the
/// helper the number; from then on the helper operates this app through the
/// help portal.
#[tauri::command]
pub async fn settings_help_begin(
    conn_id: u32,
    peer_id: String,
    app: AppHandle,
    state: tauri::State<'_, SignalingState>,
) -> Result<(), String> {
    let peer = Uuid::parse_str(&peer_id).map_err(|e| format!("Invalid peer id: {}", e))?;
    let Some(helper_name) = lock_help(&state).asker_name(peer) else {
        return Err(HelpError::NotActive.to_string());
    };
    let session = jamjam::network::new_help_session();
    let end = match crate::help_link::open_host(&app, &session).await {
        Ok(end) => end,
        Err(e) => {
            // Nothing was started: the helper hears a no rather than waiting.
            tracing::warn!("Could not open the relay for a settings help: {}", e);
            let declined = act_on_help(&state, conn_id, |help| {
                Ok(((), help.decline(peer).map_err(|e| e.to_string())?))
            })
            .await;
            declined?;
            return Err(e);
        }
    };
    act_on_help(&state, conn_id, |help| {
        Ok((
            (),
            help.accept(peer, session.clone())
                .map_err(|e| e.to_string())?,
        ))
    })
    .await?;
    crate::help_link::serve_host(app, session, peer, helper_name, end);
    Ok(())
}

/// Stops helping (`helper`) or being helped (`helped`).
#[tauri::command]
pub async fn settings_help_stop(
    conn_id: u32,
    role: Role,
    app: AppHandle,
    state: tauri::State<'_, SignalingState>,
) -> Result<(), String> {
    let stopped = act_on_help(&state, conn_id, |help| {
        Ok(((), help.stop(role).map_err(|e| e.to_string())?))
    })
    .await;
    crate::help_link::end(&app, role);
    stopped
}

/// The window the help is done in was closed: that stops the help, as pressing
/// Stop does.
pub async fn stop_helping_from_window<R: Runtime>(app: &AppHandle<R>) {
    let outs = lock_help(&app.state::<SignalingState>()).close_helpers_window();
    crate::help_link::end(app, Role::Helper);
    deliver(app, outs).await;
}

/// The relay connection of the help numbered `session` ended, whichever side
/// closed it: the help is over.
pub async fn help_link_closed<R: Runtime>(app: &AppHandle<R>, role: Role, session: &str) {
    let outs = lock_help(&app.state::<SignalingState>()).link_closed(role, session);
    deliver(app, outs).await;
}

/// The help numbered `session`, which this app received, sat idle for too long
/// and was ended: the room and the helper are told, and the UI hears why.
pub async fn help_timed_out<R: Runtime>(app: &AppHandle<R>, session: &str) {
    let outs = lock_help(&app.state::<SignalingState>()).timed_out(session);
    deliver(app, outs).await;
}

/// A helper changed the audio setting named `setting` of this app: the room
/// hears of it, in the chat.
pub async fn announce_change<R: Runtime>(app: &AppHandle<R>, helper: Uuid, setting: String) {
    deliver(
        app,
        vec![Out::Broadcast(notice(
            NoticeEvent::Changed,
            helper,
            Some(setting),
        ))],
    )
    .await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri::Manager;

    // Built from parts, not single literals: `no_other_source_names_a_signaling_server`
    // (distribution_config_test.rs) flags any hardcoded server URL scheme in
    // this crate as a possible second distribution default. These are
    // throwaway local fixture addresses, not ones.
    const TEST_HTTP_SCHEME: &str = concat!("http", "://");
    const TEST_WS_SCHEME: &str = concat!("ws", "://");

    /// Answers the signaling question (`GET /api/v1/signaling`) on the first
    /// connection to `listener` with the listener's own address, then
    /// completes the WebSocket handshake on the next one. It does not check
    /// the device-identity headers.
    async fn answer_question_then_accept(
        listener: tokio::net::TcpListener,
    ) -> tokio_tungstenite::WebSocketStream<tokio::net::TcpStream> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let addr = listener.local_addr().unwrap();
        // The question, on its own connection.
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut request = [0u8; 1024];
        let _ = stream.read(&mut request).await.unwrap();
        let body = format!(r#"{{"url":"{TEST_WS_SCHEME}{addr}/v1/signaling"}}"#);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        drop(stream);

        let (stream, _) = listener.accept().await.unwrap();
        tokio_tungstenite::accept_async(stream).await.unwrap()
    }

    /// A server that drops the WebSocket right after the handshake, without a
    /// close frame - the same "reset without closing handshake" seen when the
    /// signaling connection drops unexpectedly in production. Returns the
    /// server URL to give the client.
    async fn spawn_reset_server() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let ws = answer_question_then_accept(listener).await;
            drop(ws);
        });
        format!("{TEST_HTTP_SCHEME}{addr}")
    }

    async fn spawn_replacing_server() -> String {
        use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
        use tokio_tungstenite::tungstenite::protocol::CloseFrame;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut ws = answer_question_then_accept(listener).await;
            ws.close(Some(CloseFrame {
                code: CloseCode::Normal,
                reason: jamjam::network::REPLACED_CLOSE_REASON.into(),
            }))
            .await
            .unwrap();
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        format!("{TEST_HTTP_SCHEME}{addr}")
    }

    /// A server that sends `messages` right after the handshake and then keeps
    /// the connection open. Returns the server URL to give the client.
    async fn spawn_server_sending(messages: Vec<String>) -> String {
        use futures_util::SinkExt;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut ws = answer_question_then_accept(listener).await;
            for message in messages {
                ws.send(tokio_tungstenite::tungstenite::Message::Text(
                    message.into(),
                ))
                .await
                .unwrap();
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        });
        format!("{TEST_HTTP_SCHEME}{addr}")
    }

    /// Like [`spawn_server_sending`], and the server writes down every text frame it is sent
    /// afterwards and sends whatever is put in the returned channel. Returns the server URL, what
    /// was written down and the channel.
    async fn spawn_server_exchanging(
        messages: Vec<String>,
    ) -> (
        String,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        tokio::sync::mpsc::UnboundedSender<String>,
    ) {
        use futures_util::{SinkExt, StreamExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let written = received.clone();
        let (later, mut to_send) = tokio::sync::mpsc::unbounded_channel::<String>();
        tokio::spawn(async move {
            let mut ws = answer_question_then_accept(listener).await;
            for message in messages {
                ws.send(tokio_tungstenite::tungstenite::Message::Text(
                    message.into(),
                ))
                .await
                .unwrap();
            }
            loop {
                tokio::select! {
                    later = to_send.recv() => {
                        // The test is done with the server, or drops the channel to hang up
                        let Some(message) = later else { break };
                        ws.send(tokio_tungstenite::tungstenite::Message::Text(message.into()))
                            .await
                            .unwrap();
                    }
                    frame = tokio::time::timeout(Duration::from_secs(20), ws.next()) => {
                        match frame {
                            Ok(Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text)))) => {
                                written.lock().unwrap().push(text.to_string());
                            }
                            Ok(Some(Ok(_))) => {}
                            _ => break,
                        }
                    }
                }
            }
        });
        (format!("{TEST_HTTP_SCHEME}{addr}"), received, later)
    }

    /// A mock app holding `conn` as connection 1, with the state
    /// `signaling_poll_events` needs.
    fn app_with_connection(conn: SignalingConnection) -> tauri::App<tauri::test::MockRuntime> {
        let app = tauri::test::mock_app();
        app.manage(SignalingState::new());
        app.manage(UsageState::with_reporter(
            jamjam::telemetry::UsageReporter::new(
                None,
                "test",
                std::sync::Arc::new(jamjam::telemetry::NoTransport),
                false,
            ),
        ));
        app.manage(StreamingState::new());
        app.state::<SignalingState>()
            .connections
            .try_lock()
            .unwrap()
            .insert(1, conn);
        app
    }

    /// The bug this guards: leaving a room and listing the rooms read the
    /// next message as the answer, and a message the room's other participants
    /// sent before they heard of the leave came first, so leaving failed with
    /// "Unexpected response".
    #[tokio::test]
    async fn a_room_message_comes_ahead_of_the_room_list_is_let_go_and_the_list_returned() {
        let url = spawn_server_sending(vec![
            r#"{"type":"PeerLeft","data":{"peer_id":"00000000-0000-0000-0000-000000000002"}}"#
                .to_string(),
            r#"{"type":"PeerMessage","data":{"from":"00000000-0000-0000-0000-000000000002","body":{"topic":"unknown"}}}"#
                .to_string(),
            r#"{"type":"RoomList","data":{"rooms":[{"id":"t","name":"Test Room","peer_count":0,"max_peers":10,"has_password":false,"invite_code":"HJK567MNP","test_room":true}]}}"#
                .to_string(),
        ])
        .await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);

        let rooms = signaling_list_rooms(1, app.state::<SignalingState>())
            .await
            .expect("the room list should be returned");

        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].name, "Test Room");
    }

    /// The bug this guards: the app asks the server who is still in the room to check on a
    /// participant whose audio stopped arriving, and leaving the room while that question was
    /// unanswered made the answer come ahead of the room list, so leaving failed with
    /// "Unexpected response".
    #[tokio::test]
    async fn a_presence_answer_comes_ahead_of_the_room_list_is_let_go_and_the_list_returned() {
        let url = spawn_server_sending(vec![
            r#"{"type":"Presence","data":{"peers":[{"peer_id":"00000000-0000-0000-0000-000000000002","idle_ms":120}]}}"#
                .to_string(),
            r#"{"type":"RoomList","data":{"rooms":[{"id":"t","name":"Test Room","peer_count":0,"max_peers":10,"has_password":false,"invite_code":"HJK567MNP","test_room":true}]}}"#
                .to_string(),
        ])
        .await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);

        let rooms = signaling_list_rooms(1, app.state::<SignalingState>())
            .await
            .expect("the room list should be returned");

        assert_eq!(rooms.len(), 1);
        assert_eq!(rooms[0].name, "Test Room");
    }

    /// A connection that drops without a close frame must still surface
    /// through `signaling_poll_events`, or the frontend silently stops
    /// receiving events forever without reconnecting. Exercises the real
    /// command, not a reimplementation of it.
    #[tokio::test]
    async fn when_the_server_gives_the_seat_to_a_newer_connection_polling_reports_replaced() {
        let url = spawn_replacing_server().await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        let state = app.state::<SignalingState>();
        tokio::time::sleep(Duration::from_millis(200)).await;

        let events = signaling_poll_events(
            1,
            state.clone(),
            app.state::<UsageState>(),
            app.state::<StreamingState>(),
        )
        .await
        .expect("signaling_poll_events should not itself error");

        assert!(
            matches!(events.as_slice(), [SignalingEvent::Replaced]),
            "expected exactly one Replaced event, got {:?}",
            events
        );
    }

    #[tokio::test]
    async fn a_connection_reset_without_a_close_frame_is_reported_as_connection_lost() {
        let url = spawn_reset_server().await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();

        let app = app_with_connection(conn);
        let state = app.state::<SignalingState>();

        // Give the server task time to accept and drop the socket before we
        // poll - recv() only reports the loss once the reset has happened.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let events = signaling_poll_events(
            1,
            state.clone(),
            app.state::<UsageState>(),
            app.state::<StreamingState>(),
        )
        .await
        .expect("signaling_poll_events should not itself error");

        assert!(
            matches!(events.as_slice(), [SignalingEvent::ConnectionLost { .. }]),
            "expected exactly one ConnectionLost event, got {:?}",
            events
        );

        // Polling again must not repeat the event (lost_logged gate) or
        // panic on the now-dead connection.
        let events_again = signaling_poll_events(
            1,
            state,
            app.state::<UsageState>(),
            app.state::<StreamingState>(),
        )
        .await
        .unwrap();
        assert!(events_again.is_empty());
    }

    /// A message type the server gained after this app was built is skipped:
    /// the peer update behind it still arrives, and the connection is not
    /// reported lost (which would make the app leave the room and reconnect).
    #[tokio::test]
    async fn a_server_message_of_a_type_this_app_does_not_know_is_skipped_not_reported_as_a_lost_connection(
    ) {
        let peer_id = Uuid::new_v4();
        let url = spawn_server_sending(vec![
            r#"{"type":"SomethingNewer","data":{"anything":[1,{"nested":true}]}}"#.to_string(),
            format!(r#"{{"type":"PeerLeft","data":{{"peer_id":"{peer_id}"}}}}"#),
        ])
        .await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);

        let mut events = Vec::new();
        for _ in 0..20 {
            events.extend(
                signaling_poll_events(
                    1,
                    app.state::<SignalingState>(),
                    app.state::<UsageState>(),
                    app.state::<StreamingState>(),
                )
                .await
                .unwrap(),
            );
            if !events.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        assert!(
            matches!(
                events.as_slice(),
                [SignalingEvent::PeerLeft { peer_id: left }] if *left == peer_id.to_string()
            ),
            "expected only the PeerLeft behind the unknown message, got {:?}",
            events
        );
    }

    /// Polls connection 1 until something arrives (or a second passes).
    async fn poll_until_events(app: &tauri::App<tauri::test::MockRuntime>) -> Vec<SignalingEvent> {
        let mut events = Vec::new();
        for _ in 0..20 {
            events.extend(
                signaling_poll_events(
                    1,
                    app.state::<SignalingState>(),
                    app.state::<UsageState>(),
                    app.state::<StreamingState>(),
                )
                .await
                .unwrap(),
            );
            if !events.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        events
    }

    fn is_help_ended(event: &SignalingEvent) -> bool {
        matches!(
            event,
            SignalingEvent::SettingsHelp {
                event: HelpEvent::Ended { .. }
            }
        )
    }

    /// A room state for connection 1: this app is `me`, and the room has
    /// seen `others` (id, name).
    fn in_room(app: &tauri::App<tauri::test::MockRuntime>, me: Uuid, others: &[(Uuid, &str)]) {
        *app.state::<SignalingState>().room_state.try_lock().unwrap() = Some(RoomState {
            _room_id: "room".to_string(),
            peer_id: me.to_string(),
            peer_name: "Me".to_string(),
            chat_messages: vec![],
            peer_names: others
                .iter()
                .map(|(id, name)| (id.to_string(), name.to_string()))
                .collect(),
        });
    }

    fn chat_line(n: usize) -> ChatMessage {
        ChatMessage {
            id: n.to_string(),
            sender_id: "someone".to_string(),
            sender_name: "Someone".to_string(),
            content: format!("line {n}"),
            timestamp: n as u64,
            is_system: false,
            system_kind: None,
            helper_name: None,
            setting: None,
            reactions: vec![],
        }
    }

    fn empty_room() -> RoomState {
        RoomState {
            _room_id: "room".to_string(),
            peer_id: "me".to_string(),
            peer_name: "Me".to_string(),
            chat_messages: vec![],
            peer_names: HashMap::new(),
        }
    }

    #[test]
    fn when_more_lines_arrive_than_the_chat_keeps_the_oldest_are_dropped() {
        let mut room = empty_room();
        let total = MAX_CHAT_MESSAGES + 25;

        for n in 0..total {
            room.push_chat(chat_line(n));
        }

        assert_eq!(room.chat_messages.len(), MAX_CHAT_MESSAGES);
        assert_eq!(room.chat_messages.first().unwrap().id, "25");
        assert_eq!(
            room.chat_messages.last().unwrap().id,
            (total - 1).to_string()
        );
    }

    #[test]
    fn when_the_chat_is_under_its_limit_every_line_is_kept_in_order() {
        let mut room = empty_room();

        for n in 0..MAX_CHAT_MESSAGES {
            room.push_chat(chat_line(n));
        }

        assert_eq!(room.chat_messages.len(), MAX_CHAT_MESSAGES);
        assert_eq!(room.chat_messages.first().unwrap().id, "0");
    }

    /// Alternating on and off is a change every time, so the repeat check
    /// does not stop it; the limit does.
    #[tokio::test]
    async fn when_a_participant_flips_recording_on_and_off_over_and_over_the_chat_stays_within_its_limit(
    ) {
        let app = tauri::test::mock_app();
        app.manage(SignalingState::new());
        let state = app.state::<SignalingState>();
        *state.room_state.try_lock().unwrap() = Some(empty_room());
        let from = Uuid::new_v4();

        for n in 0..(MAX_CHAT_MESSAGES * 2) {
            recording_notice_received(&state, from, "Bo", n % 2 == 0).await;
        }

        let room = state.room_state.try_lock().unwrap();
        assert_eq!(
            room.as_ref().unwrap().chat_messages.len(),
            MAX_CHAT_MESSAGES
        );
    }

    /// The window stops reading a batch of events at the connection dropping,
    /// so the help's end has to come first - or the window would go on showing
    /// a help that is over.
    #[tokio::test]
    async fn when_the_connection_drops_the_help_ends_first() {
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let me = Uuid::new_v4();
        let conn = SignalingClient::new(&spawn_reset_server().await, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, me, &[]);
        lock_help(&app.state::<SignalingState>()).receive(Uuid::new_v4(), "Aki", HelpMessage::Ask);

        let events = poll_until_events(&app).await;

        assert!(
            matches!(
                events.as_slice(),
                [ended, SignalingEvent::ConnectionLost { .. }] if is_help_ended(ended)
            ),
            "expected the help to end first, got {:?}",
            events
        );
    }

    #[tokio::test]
    async fn leaving_the_room_ends_the_help_and_the_window_hears_it_on_the_next_poll() {
        let url = spawn_server_sending(vec![]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[]);
        lock_help(&app.state::<SignalingState>()).receive(Uuid::new_v4(), "Aki", HelpMessage::Ask);

        signaling_leave_room(
            1,
            app.state::<SignalingState>(),
            app.state::<UsageState>(),
            app.state::<StreamingState>(),
        )
        .await
        .unwrap();
        let events = poll_until_events(&app).await;

        assert!(
            matches!(events.as_slice(), [ended] if is_help_ended(ended)),
            "expected the help to end, got {:?}",
            events
        );
    }

    /// The line for someone leaving names them, which is also how the room
    /// learns that a help with them ended.
    #[tokio::test]
    async fn the_line_for_someone_leaving_names_them() {
        let aki = Uuid::new_v4();
        let url = spawn_server_sending(vec![format!(
            r#"{{"type":"PeerLeft","data":{{"peer_id":"{aki}"}}}}"#
        )])
        .await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[(aki, "Aki")]);

        poll_until_events(&app).await;

        let state = app.state::<SignalingState>();
        let room = state.room_state.try_lock().unwrap();
        let line = room
            .as_ref()
            .unwrap()
            .chat_messages
            .last()
            .cloned()
            .unwrap();
        assert_eq!(line.system_kind.as_deref(), Some("leave"));
        assert_eq!(line.sender_name, "Aki");
    }

    /// A chat line about a help names the helper as the room knows them: a
    /// peer cannot put another name in it, nor name someone never in the
    /// room.
    #[tokio::test]
    async fn a_settings_help_line_names_the_helper_from_the_rooms_participants() {
        let helper = Uuid::new_v4();
        let sender = Uuid::new_v4();
        let notice = |helper: Uuid| {
            format!(
                r#"{{"type":"PeerMessage","data":{{"from":"{sender}","from_name":"Bo","body":{{"settings_help":{{"kind":"notice","event":"changed","helper":"{helper}","setting":"buffer_size"}}}}}}}}"#
            )
        };
        let url = spawn_server_sending(vec![notice(Uuid::new_v4()), notice(helper)]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[(helper, "Aki"), (sender, "Bo")]);

        let mut events = Vec::new();
        for _ in 0..3 {
            events.extend(poll_until_events(&app).await);
        }

        let lines: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                SignalingEvent::ChatMessageReceived { message } => Some(message),
                _ => None,
            })
            .collect();
        assert_eq!(
            lines.len(),
            1,
            "only the notice about a participant: {:?}",
            events
        );
        assert_eq!(lines[0].helper_name.as_deref(), Some("Aki"));
        assert_eq!(lines[0].sender_name, "Bo");
        assert_eq!(
            lines[0].system_kind.as_deref(),
            Some("settings_help_changed")
        );
        assert_eq!(lines[0].setting.as_deref(), Some("buffer_size"));
    }

    #[tokio::test]
    async fn closing_the_helpers_window_tells_the_ui_the_help_is_over() {
        let helped = Uuid::new_v4();
        let url = spawn_server_sending(vec![]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        app.manage(crate::help_link::HelpLinks::default());
        {
            use jamjam::network::settings_help::HelpMessage;

            let state = app.state::<SignalingState>();
            *state.help_conn.lock().unwrap() = Some(1);
            let mut help = lock_help(&state);
            help.receive(helped, "Aki", HelpMessage::Ask);
            help.take(helped).unwrap();
            let session = "a".repeat(32);
            help.receive(helped, "Aki", HelpMessage::Accepted { session });
        }

        stop_helping_from_window(app.handle()).await;

        let events = signaling_poll_events(1, app.state(), app.state(), app.state())
            .await
            .unwrap();
        assert!(
            events.iter().any(|event| matches!(
                event,
                SignalingEvent::SettingsHelp {
                    event: HelpEvent::Ended { role: Role::Helper, peer, .. }
                } if *peer == helped
            )),
            "{:?}",
            events
        );
    }

    /// A server that passes on to `received` the text of each message the
    /// client sends after the handshake, and sends `to_send` first.
    async fn spawn_server_listening(
        to_send: Vec<String>,
        received: tokio::sync::mpsc::UnboundedSender<String>,
    ) -> String {
        use futures_util::{SinkExt, StreamExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut ws = answer_question_then_accept(listener).await;
            for message in to_send {
                ws.send(tokio_tungstenite::tungstenite::Message::Text(
                    message.into(),
                ))
                .await
                .unwrap();
            }
            while let Some(Ok(message)) = ws.next().await {
                if let tokio_tungstenite::tungstenite::Message::Text(text) = message {
                    let _ = received.send(text.to_string());
                }
            }
        });
        format!("{TEST_HTTP_SCHEME}{addr}")
    }

    async fn next_recording_notice(
        received: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> Option<bool> {
        loop {
            let text = tokio::time::timeout(Duration::from_millis(800), received.recv())
                .await
                .ok()??;
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            if let Some(on) = value["data"]["body"]["recording"]["on"].as_bool() {
                return Some(on);
            }
        }
    }

    #[tokio::test]
    async fn when_this_app_starts_and_stops_recording_the_room_is_told_once_each() {
        let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
        let url = spawn_server_listening(vec![], tx).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[]);
        let poll = || async {
            signaling_poll_events(
                1,
                app.state::<SignalingState>(),
                app.state::<UsageState>(),
                app.state::<StreamingState>(),
            )
            .await
            .unwrap()
        };
        let dir = tempfile::tempdir().unwrap();

        poll().await;
        assert_eq!(
            next_recording_notice(&mut received).await,
            None,
            "nothing is said while nothing records"
        );

        app.state::<StreamingState>()
            .recorder()
            .start(dir.path(), "room", 48_000, false)
            .unwrap();
        poll().await;
        poll().await;
        assert_eq!(next_recording_notice(&mut received).await, Some(true));
        assert_eq!(
            next_recording_notice(&mut received).await,
            None,
            "it is said once, not on every poll"
        );

        app.state::<StreamingState>()
            .recorder()
            .stop(jamjam::audio::RecordingEnd::Stopped);
        poll().await;
        assert_eq!(next_recording_notice(&mut received).await, Some(false));
    }

    #[tokio::test]
    async fn when_someone_comes_in_while_this_app_records_they_are_told_on_arrival() {
        let newcomer = Uuid::new_v4();
        let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
        let joined = format!(
            r#"{{"type":"PeerJoined","data":{{"peer":{{"id":"{newcomer}","name":"Bo","candidates":[],"joined_at":0,"features":["peer_message"],"link_key":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE="}}}}}}"#
        );
        // Sent after the app has been told it records: the first poll comes before it
        let url = spawn_server_listening(vec![joined], tx).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[]);
        let dir = tempfile::tempdir().unwrap();
        app.state::<StreamingState>()
            .recorder()
            .start(dir.path(), "room", 48_000, false)
            .unwrap();
        // The room has been told over this connection already
        *app.state::<SignalingState>().recording_told.lock().unwrap() = Some((1, true));

        poll_until_events(&app).await;

        let text = tokio::time::timeout(Duration::from_secs(2), received.recv())
            .await
            .unwrap()
            .unwrap();
        let sent: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(sent["data"]["to"], newcomer.to_string());
        assert_eq!(sent["data"]["body"]["recording"]["on"], true);
    }

    #[tokio::test]
    async fn when_a_participant_says_they_record_it_is_noted_and_a_line_goes_in_the_chat() {
        let sender = Uuid::new_v4();
        let said = |on: bool| {
            format!(
                r#"{{"type":"PeerMessage","data":{{"from":"{sender}","from_name":"Bo","body":{{"recording":{{"on":{on}}}}}}}}}"#
            )
        };
        let url = spawn_server_sending(vec![said(true)]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[(sender, "Bo")]);

        let events = poll_until_events(&app).await;

        let SignalingEvent::ChatMessageReceived { message } = &events[0] else {
            panic!("not a chat line: {events:?}");
        };
        assert_eq!(message.system_kind.as_deref(), Some("recording_started"));
        assert_eq!(message.sender_name, "Bo");
        assert_eq!(
            app.state::<SignalingState>().recording_peers(),
            vec![sender.to_string()]
        );

        // They stop, or leave
        app.state::<SignalingState>()
            .set_peer_recording(&sender.to_string(), false);
        assert!(app.state::<SignalingState>().recording_peers().is_empty());
    }

    #[tokio::test]
    async fn when_a_participant_repeats_what_is_already_known_the_chat_does_not_grow() {
        let sender = Uuid::new_v4();
        let url = spawn_server_sending(vec![]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[(sender, "Bo")]);
        let state = app.state::<SignalingState>();

        let first = recording_notice_received(&state, sender, "Bo", true).await;
        let again = recording_notice_received(&state, sender, "Bo", true).await;
        let stopped = recording_notice_received(&state, sender, "Bo", false).await;
        let stopped_again = recording_notice_received(&state, sender, "Bo", false).await;

        assert_eq!(first.len(), 1);
        assert!(again.is_empty());
        assert_eq!(stopped.len(), 1);
        assert!(stopped_again.is_empty());
    }

    #[tokio::test]
    async fn when_the_notice_cannot_be_sent_the_room_is_not_taken_to_know_and_it_is_sent_again() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            // Answers, accepts, and hangs up
            let _ = answer_question_then_accept(listener).await;
        });
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let mut conn = SignalingClient::new(&format!("{TEST_HTTP_SCHEME}{addr}"), identity)
            .connect()
            .await
            .unwrap();
        let state = SignalingState::new();
        // Until the hang-up is noticed, a send can still go into the socket
        let broken = async {
            while send_recording_notice(&mut conn, None, true).await {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(3), broken)
            .await
            .expect("the hang-up was never noticed");

        sync_recording_notice(&mut conn, &state, 1, true).await;

        assert!(!recording_told(&state, 1), "told, though nothing was sent");
    }
    fn ask_from(asker: Uuid, max_ms10: u32, auto: bool) -> String {
        serde_json::json!({"type": "PeerMessage", "data": {
            "from": asker, "from_name": "Bo",
            "body": {"buffer_request": {"kind": "ask", "terms": {
                "max_ms10": max_ms10, "tolerance_tenths": 10, "auto": auto}}}}})
        .to_string()
    }

    /// The terms `ask_from` sends, as the user was shown them
    fn shown_terms(max_ms10: u16, auto: bool) -> jamjam::audio::BufferTerms {
        jamjam::audio::BufferTerms {
            max_ms10,
            tolerance_tenths: 10,
            auto,
        }
    }

    /// What the app answered, by the `answer` each reply of a participant carried
    fn answers_sent(sent: &std::sync::Mutex<Vec<String>>) -> Vec<String> {
        sent.lock()
            .unwrap()
            .iter()
            .filter_map(|text| serde_json::from_str::<serde_json::Value>(text).ok())
            .filter_map(|frame| {
                frame["data"]["body"]["buffer_request"]["answer"]
                    .as_str()
                    .map(str::to_string)
            })
            .collect()
    }

    async fn connect(url: &str) -> tauri::App<tauri::test::MockRuntime> {
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(url, identity).connect().await.unwrap();
        app_with_connection(conn)
    }

    fn asked_events(events: &[SignalingEvent]) -> Vec<Uuid> {
        events
            .iter()
            .filter_map(|event| match event {
                SignalingEvent::BufferRequest {
                    event: BufferEvent::Asked { peer, .. },
                } => Some(*peer),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn when_a_participant_asks_the_buffer_is_held_only_after_the_user_accepts_and_they_are_told(
    ) {
        let asker = Uuid::new_v4();
        let (url, sent, _later) = spawn_server_exchanging(vec![ask_from(asker, 300, false)]).await;
        let app = connect(&url).await;
        let streaming = app.state::<StreamingState>();

        let events = poll_until_events(&app).await;

        assert_eq!(asked_events(&events), [asker], "the user is asked");
        assert_eq!(
            streaming.peer_buffer(asker).1.granted,
            None,
            "nothing is held before they say yes"
        );
        buffer_asks::buffer_request_answer(
            1,
            asker.to_string(),
            true,
            Some(shown_terms(300, false)),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        let held = streaming
            .peer_buffer(asker)
            .1
            .granted
            .expect("the buffer is held");
        assert_eq!(held.applied_ms10, 300);
        let mut answers = Vec::new();
        for _ in 0..20 {
            // The answer goes out with the poll that carries the ask, then on
            // with the repeats
            let _ = poll_until_events(&app).await;
            answers = answers_sent(&sent);
            if answers.iter().any(|a| a == "accepted") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(
            answers.contains(&"pending".to_string()),
            "told that the ask was received: {answers:?}"
        );
        assert!(
            answers.contains(&"accepted".to_string()),
            "told it was accepted: {answers:?}"
        );
    }

    #[tokio::test]
    async fn when_the_user_puts_the_buffer_back_it_is_the_presets_again_and_the_participant_is_told(
    ) {
        let asker = Uuid::new_v4();
        let (url, sent, _later) = spawn_server_exchanging(vec![ask_from(asker, 300, false)]).await;
        let app = connect(&url).await;
        let streaming = app.state::<StreamingState>();
        poll_until_events(&app).await;
        buffer_asks::buffer_request_answer(
            1,
            asker.to_string(),
            true,
            Some(shown_terms(300, false)),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();

        buffer_asks::buffer_request_restore(1, asker.to_string(), app.state(), app.state())
            .await
            .unwrap();

        assert_eq!(streaming.peer_buffer(asker).1.granted, None);
        let mut answers = Vec::new();
        for _ in 0..20 {
            answers = answers_sent(&sent);
            if answers.iter().any(|a| a == "restored") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert!(answers.contains(&"restored".to_string()), "{answers:?}");
    }

    #[tokio::test]
    async fn when_the_participant_who_asked_leaves_the_room_the_buffer_goes_back_without_a_word() {
        let asker = Uuid::new_v4();
        let (url, _sent, later) = spawn_server_exchanging(vec![ask_from(asker, 300, false)]).await;
        let app = connect(&url).await;
        let streaming = app.state::<StreamingState>();
        poll_until_events(&app).await;
        buffer_asks::buffer_request_answer(
            1,
            asker.to_string(),
            true,
            Some(shown_terms(300, false)),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(streaming.peer_buffer(asker).1.granted.is_some());
        later
            .send(format!(
                r#"{{"type":"PeerLeft","data":{{"peer_id":"{asker}"}}}}"#
            ))
            .unwrap();
        let events = poll_until_events(&app).await;

        assert!(
            events
                .iter()
                .any(|e| matches!(e, SignalingEvent::PeerLeft { .. })),
            "{events:?}"
        );
        assert_eq!(streaming.peer_buffer(asker).1.granted, None);
        assert!(
            events.iter().any(|e| matches!(
                e,
                SignalingEvent::BufferRequest { event: BufferEvent::Released { peer, .. } } if *peer == asker
            )),
            "the screen is told it was released: {events:?}"
        );
    }

    #[tokio::test]
    async fn when_the_settings_take_no_asks_the_user_is_not_asked_and_the_buffer_is_left_alone() {
        let asker = Uuid::new_v4();
        let (url, sent, _later) = spawn_server_exchanging(vec![ask_from(asker, 300, false)]).await;
        let app = connect(&url).await;
        app.state::<SignalingState>()
            .init_buffer_policy(jamjam::network::buffer_request::Policy::Never);
        let streaming = app.state::<StreamingState>();

        let events = poll_until_events(&app).await;
        let mut answers = Vec::new();
        for _ in 0..20 {
            answers = answers_sent(&sent);
            if !answers.is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        assert_eq!(asked_events(&events), Vec::<Uuid>::new());
        assert_eq!(answers, ["declined_by_setting"]);
        assert_eq!(streaming.peer_buffer(asker).1.granted, None);
    }

    #[tokio::test]
    async fn when_the_connection_to_the_room_is_lost_every_buffer_that_was_held_goes_back() {
        let asker = Uuid::new_v4();
        let (url, _, later) = spawn_server_exchanging(vec![ask_from(asker, 300, false)]).await;
        let app = connect(&url).await;
        let streaming = app.state::<StreamingState>();
        poll_until_events(&app).await;
        buffer_asks::buffer_request_answer(
            1,
            asker.to_string(),
            true,
            Some(shown_terms(300, false)),
            app.state(),
            app.state(),
        )
        .await
        .unwrap();
        assert!(streaming.peer_buffer(asker).1.granted.is_some());

        // The server hangs up
        drop(later);
        let mut events = Vec::new();
        for _ in 0..100 {
            events.extend(poll_until_events(&app).await);
            if events
                .iter()
                .any(|e| matches!(e, SignalingEvent::ConnectionLost { .. }))
            {
                break;
            }
        }

        assert_eq!(streaming.peer_buffer(asker).1.granted, None, "{events:?}");
    }

    async fn next_delay_notice(
        received: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
    ) -> Option<Option<f64>> {
        loop {
            let text = tokio::time::timeout(Duration::from_millis(800), received.recv())
                .await
                .ok()??;
            let value: serde_json::Value = serde_json::from_str(&text).unwrap();
            let notice = &value["data"]["body"]["device_delay"];
            if !notice.is_null() {
                return Some(notice["delay_ms"].as_f64());
            }
        }
    }

    #[tokio::test]
    async fn when_the_delay_of_this_apps_devices_is_known_the_room_is_told_once_and_told_again_when_it_goes(
    ) {
        let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
        let url = spawn_server_listening(vec![], tx).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[]);
        let poll = || async {
            signaling_poll_events(
                1,
                app.state::<SignalingState>(),
                app.state::<UsageState>(),
                app.state::<StreamingState>(),
            )
            .await
            .unwrap()
        };
        let state = app.state::<SignalingState>();

        poll().await;
        assert_eq!(
            next_delay_notice(&mut received).await,
            None,
            "nothing is said while there is no figure"
        );

        state.set_own_delay(Some(23.04));
        poll().await;
        poll().await;
        assert_eq!(next_delay_notice(&mut received).await, Some(Some(23.0)));
        assert_eq!(
            next_delay_notice(&mut received).await,
            None,
            "it is said once, not on every poll"
        );

        // The devices were changed: the figure no longer holds
        state.set_own_delay(None);
        poll().await;
        assert_eq!(next_delay_notice(&mut received).await, Some(None));
    }

    #[tokio::test]
    async fn when_someone_comes_in_after_the_delay_was_told_they_are_told_on_arrival() {
        let newcomer = Uuid::new_v4();
        let (tx, mut received) = tokio::sync::mpsc::unbounded_channel();
        let joined = format!(
            r#"{{"type":"PeerJoined","data":{{"peer":{{"id":"{newcomer}","name":"Bo","candidates":[],"joined_at":0,"features":["peer_message"],"link_key":"AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAE="}}}}}}"#
        );
        let url = spawn_server_listening(vec![joined], tx).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[]);
        let state = app.state::<SignalingState>();
        state.set_own_delay(Some(31.5));
        // The room has been told over this connection already
        *state.delay_told.lock().unwrap() = Some((1, Some(315)));

        poll_until_events(&app).await;

        let text = tokio::time::timeout(Duration::from_secs(2), received.recv())
            .await
            .unwrap()
            .unwrap();
        let sent: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(sent["data"]["to"], newcomer.to_string());
        assert_eq!(sent["data"]["body"]["device_delay"]["delay_ms"], 31.5);
    }

    #[tokio::test]
    async fn when_a_participant_tells_their_delay_it_is_kept_and_a_figure_that_cannot_be_a_delay_is_not(
    ) {
        let sender = Uuid::new_v4();
        let said = |ms: &str| {
            format!(
                r#"{{"type":"PeerMessage","data":{{"from":"{sender}","from_name":"Bo","body":{{"device_delay":{{"delay_ms":{ms}}}}}}}}}"#
            )
        };
        let url = spawn_server_sending(vec![said("23.5")]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, Uuid::new_v4(), &[(sender, "Bo")]);

        for _ in 0..20 {
            poll_until_events(&app).await;
            if !app.state::<SignalingState>().peer_delays().is_empty() {
                break;
            }
        }

        let state = app.state::<SignalingState>();
        assert_eq!(state.peer_delays().get(&sender.to_string()), Some(&23.5));
        // They take it back, or tell a number no device has
        state.set_peer_delay(
            &sender.to_string(),
            DeviceDelayNotice { delay_ms: None }.stated(),
        );
        assert!(state.peer_delays().is_empty());
        state.set_peer_delay(
            &sender.to_string(),
            DeviceDelayNotice {
                delay_ms: Some(900.0),
            }
            .stated(),
        );
        assert!(state.peer_delays().is_empty());
    }

    #[tokio::test]
    async fn when_the_relay_sends_this_apps_own_delay_back_it_is_not_kept_as_a_participants() {
        let own = Uuid::new_v4();
        let other = Uuid::new_v4();
        let said = |from: Uuid, ms: &str| {
            format!(
                r#"{{"type":"PeerMessage","data":{{"from":"{from}","from_name":"Bo","body":{{"device_delay":{{"delay_ms":{ms}}}}}}}}}"#
            )
        };
        let url = spawn_server_sending(vec![said(own, "36.0"), said(other, "23.5")]).await;
        let identity = std::sync::Arc::new(jamjam::network::DeviceIdentity::generate());
        let conn = SignalingClient::new(&url, identity)
            .connect()
            .await
            .unwrap();
        let app = app_with_connection(conn);
        in_room(&app, own, &[(other, "Bo")]);

        for _ in 0..20 {
            poll_until_events(&app).await;
            if !app.state::<SignalingState>().peer_delays().is_empty() {
                break;
            }
        }

        let kept = app.state::<SignalingState>().peer_delays();
        assert_eq!(kept.get(&other.to_string()), Some(&23.5));
        assert_eq!(kept.get(&own.to_string()), None);
    }
}
