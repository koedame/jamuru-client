//! A jamuru server on this machine, for tests that run the real CLI in a room.
//!
//! It answers `GET /api/v1/signaling` with its own WebSocket, takes the device identity headers
//! without checking them, and keeps rooms the way the real server does for what the CLI uses:
//! create, join, list (always empty), publish an address, chat, leave, and a ping, which it
//! answers. Whoever publishes an address is announced at `127.0.0.1` on the port of its audio
//! socket, so two CLIs reach each other on any machine, whatever interfaces it has.

#![allow(dead_code)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use futures_util::{SinkExt, StreamExt};
use jamjam::network::{
    AddressCandidate, AudioVersions, CandidateType, InviteCode, PeerInfo, SignalingMessage,
    DEVICE_ID_HEADER, PING_TEXT, PONG_TEXT, REPLACED_CLOSE_REASON,
};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc::{unbounded_channel, UnboundedSender};
use tokio_tungstenite::tungstenite::handshake::server::{
    Callback, ErrorResponse, Request, Response,
};
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;
use uuid::Uuid;

struct ReadDevice<'a>(&'a mut String);

impl Callback for ReadDevice<'_> {
    fn on_request(self, request: &Request, response: Response) -> Result<Response, ErrorResponse> {
        if let Some(value) = request.headers().get(DEVICE_ID_HEADER) {
            *self.0 = value.to_str().unwrap_or_default().to_string();
        }
        Ok(response)
    }
}

struct Member {
    info: PeerInfo,
    tx: UnboundedSender<SignalingMessage>,
    device: String,
    frames: UnboundedSender<Message>,
}

struct Room {
    id: String,
    invite_code: InviteCode,
    members: Vec<Member>,
}

#[derive(Default)]
struct State {
    rooms: Vec<Room>,
    /// In every room already: a peer that is not a connection to this server but a socket a test
    /// runs, such as one that echoes audio
    residents: Vec<PeerInfo>,
    /// The `data` of every `CreateRoom` and `JoinRoom` received, oldest first
    entering: Vec<serde_json::Value>,
    as_published: bool,
    pings_in_a_room: usize,
    entered: usize,
    deaf_below: usize,
}

/// The server. Runs until dropped.
pub struct FakeSignaling {
    url: String,
    runtime: Option<tokio::runtime::Runtime>,
    state: Arc<Mutex<State>>,
}

impl FakeSignaling {
    pub fn start() -> Self {
        Self::start_with_residents(Vec::new())
    }

    /// A server in whose every room the peer at `address` already is, with `link_key` to check
    /// its key exchange by (see `Peer::resident`). A room that does not exist is made when
    /// someone joins it, as the always-open room of an echo is
    pub fn start_with_resident_at(name: &str, address: SocketAddr, link_key: String) -> Self {
        Self::start_with_residents_at(&[(name, address, link_key)])
    }

    /// [`FakeSignaling::start_with_resident_at`] with several peers in every room, each at its
    /// own address
    pub fn start_with_residents_at(residents: &[(&str, SocketAddr, String)]) -> Self {
        Self::start_with_residents(
            residents
                .iter()
                .map(|(name, address, link_key)| {
                    let address = *address;
                    PeerInfo {
                        id: Uuid::new_v4(),
                        name: name.to_string(),
                        candidates: vec![AddressCandidate::host(address)],
                        joined_at: 0,
                        features: Vec::new(),
                        link_key: link_key.clone(),
                        audio: None,
                    }
                })
                .collect(),
        )
    }

    pub fn start_with_outdated_resident(name: &str) -> Self {
        Self::start_with_residents(vec![PeerInfo {
            id: Uuid::new_v4(),
            name: name.to_string(),
            candidates: Vec::new(),
            joined_at: 0,
            features: Vec::new(),
            link_key: String::new(),
            audio: Some(AudioVersions {
                version: 1,
                min_version: 1,
            }),
        }])
    }

    fn start_with_residents(residents: Vec<PeerInfo>) -> Self {
        Self::listen(SocketAddr::from(([127, 0, 0, 1], 0)), residents, false)
    }

    pub fn start_at(address: SocketAddr) -> Self {
        Self::listen(address, Vec::new(), true)
    }

    fn listen(address: SocketAddr, residents: Vec<PeerInfo>, as_published: bool) -> Self {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("runtime of the fake signaling server");
        let listener = std::net::TcpListener::bind(address).expect("bind the server");
        listener.set_nonblocking(true).expect("non-blocking");
        let addr = listener.local_addr().expect("server address");
        let state = Arc::new(Mutex::new(State {
            rooms: Vec::new(),
            residents,
            as_published,
            ..State::default()
        }));
        let serving = state.clone();
        runtime.spawn(async move {
            let listener = TcpListener::from_std(listener).expect("listener");
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, addr, serving.clone()));
            }
        });
        Self {
            url: format!("http://{}", addr),
            runtime: Some(runtime),
            state,
        }
    }

    /// The `data` of the `CreateRoom` and `JoinRoom` messages received so far, oldest first
    pub fn entering_messages(&self) -> Vec<serde_json::Value> {
        self.state.lock().unwrap().entering.clone()
    }

    pub fn pings_in_a_room(&self) -> usize {
        self.state.lock().unwrap().pings_in_a_room
    }

    pub fn stop_answering_the_connections_made_so_far(&self) {
        let mut state = self.state.lock().unwrap();
        state.deaf_below = state.entered + 1;
    }

    /// What `--server` takes
    pub fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for FakeSignaling {
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// One connection: the question of where the signaling is, or the WebSocket itself
async fn serve(mut stream: TcpStream, addr: SocketAddr, state: Arc<Mutex<State>>) {
    let mut head = [0u8; 256];
    let Ok(read) = stream.peek(&mut head).await else {
        return;
    };
    if String::from_utf8_lossy(&head[..read]).starts_with("GET /api/v1/signaling") {
        let body = format!(r#"{{"url":"ws://{}/v1/signaling"}}"#, addr);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        let _ = stream.write_all(response.as_bytes()).await;
        return;
    }

    let mut device = String::new();
    let Ok(ws) = tokio_tungstenite::accept_hdr_async(stream, ReadDevice(&mut device)).await else {
        return;
    };
    let (mut sink, mut incoming) = ws.split();
    let (tx, mut outgoing) = unbounded_channel::<SignalingMessage>();
    let (pong, mut pongs) = unbounded_channel::<Message>();
    let writer = tokio::spawn(async move {
        loop {
            let frame = tokio::select! {
                Some(message) = outgoing.recv() => {
                    Message::Text(serde_json::to_string(&message).expect("serialize").into())
                }
                Some(frame) = pongs.recv() => frame,
                else => break,
            };
            if sink.send(frame).await.is_err() {
                break;
            }
        }
    });

    let mut me: Option<(String, Uuid)> = None;
    let mut entry_number = 0;
    while let Some(Ok(frame)) = incoming.next().await {
        let Message::Text(text) = frame else {
            continue;
        };
        if text.as_str() == PING_TEXT {
            let mut state = state.lock().unwrap();
            if me.is_some() {
                state.pings_in_a_room += 1;
            }
            if entry_number == 0 || entry_number >= state.deaf_below {
                let _ = pong.send(Message::Text(PONG_TEXT.into()));
            }
            continue;
        }
        let Ok(message) = serde_json::from_str::<SignalingMessage>(&text) else {
            continue;
        };
        let mut state = state.lock().unwrap();
        if matches!(
            message,
            SignalingMessage::CreateRoom { .. } | SignalingMessage::JoinRoom { .. }
        ) {
            state.entered += 1;
            entry_number = state.entered;
            if let Ok(frame) = serde_json::from_str::<serde_json::Value>(&text) {
                state.entering.push(frame["data"].clone());
            }
        }
        match message {
            SignalingMessage::CreateRoom {
                peer_name,
                link_key,
                features,
                ..
            } => {
                let room_id = Uuid::new_v4().to_string();
                let invite_code = InviteCode::generate();
                let peer_id = Uuid::new_v4();
                state.rooms.push(Room {
                    id: room_id.clone(),
                    invite_code: invite_code.clone(),
                    members: vec![Member {
                        info: new_peer(peer_id, peer_name, link_key, features),
                        tx: tx.clone(),
                        device: device.clone(),
                        frames: pong.clone(),
                    }],
                });
                me = Some((room_id.clone(), peer_id));
                let _ = tx.send(SignalingMessage::RoomCreated {
                    room_id,
                    peer_id,
                    invite_code,
                });
            }
            SignalingMessage::JoinRoom {
                room_id,
                peer_name,
                link_key,
                features,
                ..
            } => {
                let residents = state.residents.clone();
                if !residents.is_empty() && !state.rooms.iter().any(|room| room.id == room_id) {
                    state.rooms.push(Room {
                        id: room_id.clone(),
                        invite_code: InviteCode::generate(),
                        members: Vec::new(),
                    });
                }
                let Some(room) = state
                    .rooms
                    .iter_mut()
                    .find(|room| room.id == room_id || room.invite_code.as_str() == room_id)
                else {
                    let _ = tx.send(SignalingMessage::Error {
                        message: "no such room".to_string(),
                        code: Some("room_not_found".to_string()),
                    });
                    continue;
                };
                replace_the_device(room, &device);
                let peer_id = Uuid::new_v4();
                let info = new_peer(peer_id, peer_name, link_key, features);
                let peers: Vec<PeerInfo> = room
                    .members
                    .iter()
                    .map(|member| member.info.clone())
                    .chain(residents)
                    .collect();
                for member in &room.members {
                    let _ = member
                        .tx
                        .send(SignalingMessage::PeerJoined { peer: info.clone() });
                }
                room.members.push(Member {
                    info,
                    tx: tx.clone(),
                    device: device.clone(),
                    frames: pong.clone(),
                });
                me = Some((room.id.clone(), peer_id));
                let _ = tx.send(SignalingMessage::RoomJoined {
                    room_id: room.id.clone(),
                    peer_id,
                    invite_code: room.invite_code.clone(),
                    peers,
                });
            }
            SignalingMessage::UpdatePeerInfo { candidates, .. } => {
                let Some((room_id, peer_id)) = &me else {
                    continue;
                };
                let announced = if state.as_published {
                    candidates
                } else {
                    // The app's own socket's port: its host candidate's
                    let Some(port) = candidates
                        .iter()
                        .find(|c| c.candidate_type == CandidateType::Host)
                        .or(candidates.first())
                        .map(|c| c.address.port())
                    else {
                        continue;
                    };
                    vec![AddressCandidate::host(SocketAddr::from((
                        [127, 0, 0, 1],
                        port,
                    )))]
                };
                let Some(room) = state.rooms.iter_mut().find(|room| &room.id == room_id) else {
                    continue;
                };
                let Some(updated) = room
                    .members
                    .iter_mut()
                    .find(|member| &member.info.id == peer_id)
                    .map(|member| {
                        member.info.candidates = announced;
                        member.info.clone()
                    })
                else {
                    continue;
                };
                tell_the_others(
                    room,
                    peer_id,
                    SignalingMessage::PeerUpdated { peer: updated },
                );
            }
            chat @ SignalingMessage::ChatMessage { .. } => {
                let Some((room_id, peer_id)) = &me else {
                    continue;
                };
                if let Some(room) = state.rooms.iter().find(|room| &room.id == room_id) {
                    tell_the_others(room, peer_id, chat);
                }
            }
            SignalingMessage::ListRooms => {
                let _ = tx.send(SignalingMessage::RoomList { rooms: Vec::new() });
            }
            SignalingMessage::LeaveRoom => break,
            _ => {}
        }
    }

    if let Some((room_id, peer_id)) = me {
        let mut state = state.lock().unwrap();
        if let Some(room) = state.rooms.iter_mut().find(|room| room.id == room_id) {
            let before = room.members.len();
            room.members.retain(|member| member.info.id != peer_id);
            if room.members.len() < before {
                tell_the_others(room, &peer_id, SignalingMessage::PeerLeft { peer_id });
            }
        }
    }
    writer.abort();
}

fn replace_the_device(room: &mut Room, device: &str) {
    let Some(index) = room.members.iter().position(|m| m.device == device) else {
        return;
    };
    let replaced = room.members.remove(index);
    let _ = replaced.frames.send(Message::Close(Some(CloseFrame {
        code: CloseCode::Normal,
        reason: REPLACED_CLOSE_REASON.into(),
    })));
    let peer_id = replaced.info.id;
    tell_the_others(room, &peer_id, SignalingMessage::PeerLeft { peer_id });
}

fn new_peer(id: Uuid, name: String, link_key: String, features: Vec<String>) -> PeerInfo {
    PeerInfo {
        id,
        name,
        candidates: Vec::new(),
        joined_at: 0,
        features,
        link_key,
        audio: None,
    }
}

fn tell_the_others(room: &Room, except: &Uuid, message: SignalingMessage) {
    for member in room
        .members
        .iter()
        .filter(|member| &member.info.id != except)
    {
        let _ = member.tx.send(message.clone());
    }
}
