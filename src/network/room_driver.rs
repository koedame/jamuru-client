//! The steps that carry a participant through the room procedure: connecting to the signaling
//! server, listing its rooms, creating, joining and leaving one, opening an audio link to
//! everyone who publishes an address, and connecting again when the connection is lost.
//! The app and the CLI run the same [`Driver`]; they differ in the [`Backend`]
//! they give it.
//!
//! Deciding about the session is [`State`]'s and about the peers [`Roster`](super::Roster)'s, both
//! without I/O; this is the part that talks to the server and the audio engine through the
//! backend, one step at a time, and keeps the state. A step can be ended by another: each runs for
//! an epoch of the state, and stops, leaving the session alone, when it finds the epoch changed.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use uuid::Uuid;

use super::dropout::SERVER_PING_EVERY;
use super::encryption::LinkClaim;
use super::refusal::{EntryFailure, RefusalCode};
use super::room_entry::Entered;
use super::room_session::{Reconnect, Snapshot, State};
use super::roster::{Audio, LinkHealth};
use super::signaling::{PeerInfo, RoomInfo};
use super::NetworkError;

/// How many times to reach the signaling server again after it is lost before giving up and
/// leaving the retry to the person.
const MAX_RECONNECT_ATTEMPTS: u32 = 5;

/// What a create or a join returns when the step was cancelled before the server answered. No
/// screen shows it: the session says where things are.
const ENTRY_CANCELLED: &str = "Cancelled";

/// How long the driver waits between its steps
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// The wait before reconnect attempt N + 1 is N times this, so attempts back off.
    pub reconnect_base_delay: Duration,
    /// How often the server's time is looked at again while the computer's clock is what keeps
    /// the participant from connecting.
    pub clock_recheck_interval: Duration,
    /// How often the room's events are read.
    pub poll_interval: Duration,
    pub ping_interval: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            reconnect_base_delay: Duration::from_secs(2),
            clock_recheck_interval: Duration::from_secs(10),
            poll_interval: Duration::from_millis(500),
            ping_interval: SERVER_PING_EVERY,
        }
    }
}

/// What the room says, as far as the session follows it
#[derive(Debug, Clone)]
pub enum RoomEvent {
    PeerJoined(PeerInfo),
    PeerUpdated(PeerInfo),
    PeerLeft(Uuid),
    /// The connection dropped (a network blip, a proxy reset, a server restart): it is dead
    /// either way
    ConnectionLost(String),
    Replaced,
}

/// One thing the connection to the server brought: what the session follows, or something of
/// the backend's own (a chat line, say), which the backend is handed in order.
pub enum Polled<O> {
    Room(RoomEvent),
    Other(O),
}

/// What the driver steers: the connection to the server, the audio engine, and what is shown of
/// the session. Each connection to the server has a number, which the driver keeps with the
/// session to tell an event of a connection it let go of.
pub trait Backend: Send + Sync + 'static {
    /// What the connection brings besides the room's events
    type Other: Send + 'static;

    /// Connects to the server and makes the connection known by a number
    fn connect(&self) -> impl Future<Output = Result<u32, NetworkError>> + Send;
    fn disconnect(&self, conn: u32) -> impl Future<Output = Result<(), String>> + Send;
    fn list_rooms(&self, conn: u32) -> impl Future<Output = Result<Vec<RoomInfo>, String>> + Send;
    /// Makes a room and enters it as `peer_name`
    fn create_room(
        &self,
        conn: u32,
        peer_name: &str,
    ) -> impl Future<Output = Result<Entered, EntryFailure>> + Send;
    /// Enters the room `code` names as `peer_name`
    fn join_room(
        &self,
        conn: u32,
        code: &str,
        peer_name: &str,
    ) -> impl Future<Output = Result<Entered, EntryFailure>> + Send;
    fn leave_room(&self, conn: u32) -> impl Future<Output = Result<(), String>> + Send;
    fn keep_alive(
        &self,
        conn: u32,
        in_room: bool,
    ) -> impl Future<Output = Result<(), String>> + Send;
    /// What has come from the server since this was last asked, oldest first
    fn poll_events(
        &self,
        conn: u32,
    ) -> impl Future<Output = Result<Vec<Polled<Self::Other>>, String>> + Send;
    fn other_event(&self, event: Self::Other) -> impl Future<Output = ()> + Send;
    /// A room event, as it comes and before the session follows it
    fn room_event(&self, _event: &RoomEvent) {}
    /// The name the participant enters rooms with
    fn peer_name(&self) -> String;
    /// Whether the computer's clock agrees with the server's closely enough to connect
    fn clock_is_right(&self) -> impl Future<Output = bool> + Send;

    /// Ends the audio session: every link, the devices and the socket
    fn stop_audio(&self) -> impl Future<Output = ()> + Send;
    /// Whether the audio session runs, and how each of its links is doing
    fn audio_state(&self) -> (bool, Vec<(Uuid, LinkHealth)>);
    /// The room knows this participant by `id` now (it was just entered): the audio links tell
    /// the other ends so, over the links
    fn entered_as(&self, id: Uuid);
    /// For each audio link, by the participant it goes to, what their app claimed over the
    /// link about the id the room knows them by
    fn link_claims(&self) -> Vec<(Uuid, LinkClaim)>;
    /// Tells the room where to send audio
    fn advertise(&self, conn: u32) -> impl Future<Output = Result<(), String>> + Send;
    /// Whether the router gives the audio socket an address that the room was not told: STUN,
    /// asked again while a link heard nothing, saw one. The next `advertise` tells it,
    /// and this is false after.
    fn address_moved(&self) -> bool {
        false
    }
    /// Starts the audio session on the devices if none runs, with no link, so the microphone is
    /// heard while the participant is alone in the room
    fn open_audio(&self) -> impl Future<Output = Result<(), String>> + Send;
    /// Opens an audio link to `peer`, racing `candidates` (best first), starting the audio
    /// session if none runs. `link_key` is the key the server gave for `peer`.
    /// `advertised_just_now` says this app told the room its address just before, so `peer`
    /// learns of it only now.
    fn link(
        &self,
        conn: u32,
        peer: Uuid,
        candidates: Vec<std::net::SocketAddr>,
        origins: crate::network::CandidateOrigins,
        link_key: String,
        advertised_just_now: bool,
    ) -> impl Future<Output = Result<(), String>> + Send;
    fn unlink(&self, peer: Uuid) -> impl Future<Output = Result<(), String>> + Send;
    /// The audio link to `from` goes on as the link to `to`, with whatever is kept of the
    /// participant (their fader, the record of their audio)
    fn relink(&self, from: Uuid, to: Uuid) -> impl Future<Output = Result<(), String>> + Send;

    fn carry(&self, _from: Uuid, _to: Uuid) {}

    /// The session changed to `snapshot`, which differs from what was last announced
    fn announce(&self, snapshot: &Snapshot);
}

/// The session: its state, and the lock the steps that talk to the server take turns with.
/// The app keeps one for its whole life and gives it to a [`Driver`] for each backend it runs.
pub struct RoomSession {
    timing: Timing,
    state: Mutex<State>,
    /// Held by a step that talks to the server, so two do not interleave their messages or
    /// their changes. A step that is to be ended does not wait on it: it raises the epoch
    /// first, and the step that holds it lets go at its next check.
    flow: tokio::sync::Mutex<()>,
}

impl RoomSession {
    pub fn new(timing: Timing) -> Self {
        Self {
            timing,
            state: Mutex::new(State::default()),
            flow: tokio::sync::Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The session as it is
    pub fn snapshot(&self) -> Snapshot {
        self.lock().view()
    }
}

/// The steps that change a session, run against a backend
pub struct Driver<B: Backend> {
    session: Arc<RoomSession>,
    backend: Arc<B>,
}

impl<B: Backend> Clone for Driver<B> {
    fn clone(&self) -> Self {
        Self {
            session: self.session.clone(),
            backend: self.backend.clone(),
        }
    }
}

impl<B: Backend> Driver<B> {
    pub fn new(session: Arc<RoomSession>, backend: Arc<B>) -> Self {
        Self { session, backend }
    }

    pub fn backend(&self) -> &B {
        &self.backend
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.session.lock()
    }

    /// The session as it is
    pub fn snapshot(&self) -> Snapshot {
        self.session.snapshot()
    }

    fn epoch(&self) -> u64 {
        self.lock().epoch()
    }

    /// Ends whatever step is running (it stops at its next check) and returns the number of the
    /// one that takes over.
    fn next_epoch(&self) -> u64 {
        self.lock().next_epoch()
    }

    /// Changes the session and, if that made a difference to what was last announced, announces
    /// it.
    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        let (value, announce) = {
            let mut state = self.lock();
            let value = change(&mut state);
            (value, state.announcement())
        };
        if let Some(snapshot) = announce {
            self.backend().announce(&snapshot);
        }
        value
    }

    fn change_audio(&self, change: impl FnOnce(&mut State) -> Vec<Audio>) -> Vec<Audio> {
        let (audio, announce) = {
            let mut state = self.lock();
            let audio = change(&mut state);
            (audio, state.announcement())
        };
        for step in &audio {
            if let Audio::Relink { from, to } = step {
                self.backend().carry(*from, *to);
            }
        }
        if let Some(snapshot) = announce {
            self.backend().announce(&snapshot);
        }
        audio
    }

    // =========================================================================
    // The steps a person asks for
    // =========================================================================

    /// Drops the connection there is and connects to the server again, from scratch. Returns
    /// when the connection is made or has failed.
    pub async fn connect_afresh(&self) -> Result<Snapshot, String> {
        let epoch = self.next_epoch();
        self.connect(epoch).await
    }

    /// Creates a room and enters it. A step that takes over while the server has not answered
    /// (the person cancelled) ends the wait, and this returns an error without entering.
    pub async fn create(&self) -> Result<Snapshot, String> {
        let epoch = self.epoch();
        let _flow = self.session.flow.lock().await;
        let conn = self.connection_to_enter()?;
        let name = self.backend().peer_name();
        self.change(|session| session.creating());

        let entered = match self
            .unless_ended(epoch, self.backend().create_room(conn, &name))
            .await
        {
            Some(Ok(entered)) => entered,
            Some(Err(e)) => return self.fail(e),
            None => return Err(ENTRY_CANCELLED.to_string()),
        };
        self.backend().entered_as(entered.peer_id);
        let audio = self.change(|session| session.entered(conn, entered, name));
        self.run_audio(conn, audio).await;
        Ok(self.snapshot())
    }

    /// Joins the room `code` names (an invite code, or a room id from a link).
    pub async fn join(&self, code: String) -> Result<Snapshot, String> {
        let epoch = self.epoch();
        let _flow = self.session.flow.lock().await;
        let conn = self.connection_to_enter()?;
        let name = self.backend().peer_name();
        self.change(|session| session.joining(code.clone()));

        let entered = match self
            .unless_ended(epoch, self.backend().join_room(conn, &code, &name))
            .await
        {
            Some(Ok(entered)) => entered,
            Some(Err(e)) => return self.fail(e),
            None => return Err(ENTRY_CANCELLED.to_string()),
        };
        self.backend().entered_as(entered.peer_id);
        let audio = self.change(|session| session.entered(conn, entered, name));
        self.run_audio(conn, audio).await;
        Ok(self.snapshot())
    }

    /// Leaves the room and goes back to the room list. With no connection to the server (it was
    /// lost and is being got back), ends that and connects from scratch instead.
    pub async fn leave(&self) -> Result<Snapshot, String> {
        if self.lock().connection_id().is_none() || self.lock().reconnect() != Reconnect::Idle {
            // The connection is gone and is being got back. The person no longer wants the
            // room: end that, and start from the server.
            return self.connect_afresh().await;
        }

        let flow = self.session.flow.lock().await;
        let Some(conn) = self.lock().connection_id() else {
            // Lost while waiting for a turn.
            drop(flow);
            return self.connect_afresh().await;
        };
        if !self.lock().in_room() {
            return Err("Not in a room".to_string());
        }

        self.backend().stop_audio().await;
        // Whatever the server answers, the person asked to leave: the participant is in no room
        // after this, and a connection lost from here on is not a reason to rejoin the one they
        // left.
        let left = self.backend().leave_room(conn).await;
        let listed = match left {
            Ok(()) => self.backend().list_rooms(conn).await,
            Err(e) => Err(e),
        };
        self.change(|session| session.left(&listed));
        listed.map(|_| self.snapshot())
    }

    /// Starts the audio session over in the room the participant is in, on the settings as saved
    /// now: the session ends, a new socket is bound and its address told to the room, and the
    /// links are opened again. For a setting the running session cannot take on (the frame size,
    /// the sample rate). The participant stays in the room, on the same connection - leaving it
    /// would end a room with nobody else in it. A no-op outside a room, and while the connection
    /// is being got back (the entry that follows starts from the saved settings).
    pub async fn restart_audio(&self) {
        let _flow = self.session.flow.lock().await;
        let conn = {
            let state = self.lock();
            if state.reconnect() != Reconnect::Idle {
                return;
            }
            state.connection_id()
        };
        let Some(conn) = conn else {
            return;
        };
        if !self.lock().is_in_room_of(conn) {
            return;
        }
        self.backend().stop_audio().await;
        let audio = self.change(|session| session.audio_restarting(conn));
        self.run_audio(conn, audio).await;
    }

    /// Tries again to get the connection back and rejoin the room, after every attempt failed.
    pub async fn retry_reconnect(&self) -> Result<Snapshot, String> {
        if self.lock().rejoin_code().is_none() {
            return Err("Not in a room".to_string());
        }
        let epoch = self.next_epoch();
        self.reconnect(epoch, true).await
    }

    /// Leaves the room, if in one, lets go of the connection and ends whatever step is running:
    /// the session is done with.
    pub async fn end(&self) {
        self.next_epoch();
        let _flow = self.session.flow.lock().await;
        let (conn, in_room) = {
            let session = self.lock();
            (session.connection_id(), session.in_room())
        };
        if let (Some(conn), true) = (conn, in_room) {
            if let Err(e) = self.backend().leave_room(conn).await {
                tracing::error!("Failed to leave the room: {}", e);
            }
        }
        self.drop_connection().await;
    }

    // =========================================================================
    // Steps
    // =========================================================================

    /// Ends the step with `failure` as what went wrong.
    fn fail(&self, failure: impl Into<EntryFailure>) -> Result<Snapshot, String> {
        let failure = failure.into();
        self.change(|session| session.failed(failure.clone()));
        Err(failure.message)
    }

    /// [`Driver::fail`], unless the step that failed was ended, in which case whatever ended it
    /// says where the session is.
    fn fail_unless_ended(
        &self,
        epoch: u64,
        failure: impl Into<EntryFailure>,
    ) -> Result<Snapshot, String> {
        if self.epoch() == epoch {
            self.fail(failure)
        } else {
            Ok(self.snapshot())
        }
    }

    async fn disconnect(&self, conn: u32) {
        if let Err(e) = self.backend().disconnect(conn).await {
            tracing::error!("Failed to disconnect: {}", e);
        }
    }

    /// Ends the connection there is: the audio, then the server connection. The state is left
    /// for the caller to change in the same breath.
    async fn drop_connection(&self) {
        self.drop_connection_keeping(false).await;
    }

    /// [`Driver::drop_connection`], with the audio left going if `keep_audio`.
    async fn drop_connection_keeping(&self, keep_audio: bool) {
        let (conn, in_room) = self.lock().dropping_the_connection(keep_audio);
        if in_room {
            self.backend().stop_audio().await;
        }
        if let Some(conn) = conn {
            self.disconnect(conn).await;
        }
    }

    /// Waits `total`, or until the step is ended, whichever is first.
    async fn pause(&self, epoch: u64, total: Duration) {
        let step = Duration::from_millis(100);
        let mut waited = Duration::ZERO;
        while waited < total && self.epoch() == epoch {
            tokio::time::sleep(step).await;
            waited += step;
        }
    }

    /// Runs `step` until it finishes or the step this belongs to is ended, whichever is first.
    /// None when it was ended: `step` is dropped unfinished, which is safe for the calls to the
    /// server made here. Each either completes its change or leaves none, except a room entry
    /// the server has acted on but not yet answered: the step that took over lets go of the
    /// connection, which takes the participant out of that room.
    async fn unless_ended<T>(&self, epoch: u64, step: impl Future<Output = T>) -> Option<T> {
        let mut step = std::pin::pin!(step);
        loop {
            match tokio::time::timeout(Duration::from_millis(100), &mut step).await {
                Ok(value) => return Some(value),
                Err(_) if self.epoch() != epoch => return None,
                Err(_) => {}
            }
        }
    }

    /// Connects to the server and lists its rooms, from nothing: whatever connection or room
    /// there was is dropped first.
    async fn connect(&self, epoch: u64) -> Result<Snapshot, String> {
        let _flow = self.session.flow.lock().await;
        if self.epoch() != epoch {
            return Ok(self.snapshot());
        }

        self.drop_connection().await;
        self.change(|session| session.connecting_server());

        let connected = self.unless_ended(epoch, self.backend().connect()).await;
        let conn = match connected {
            None => return Ok(self.snapshot()),
            Some(Ok(conn)) => conn,
            Some(Err(e)) => {
                let clock_is_off = matches!(e, NetworkError::ClockSkew { .. });
                let failed = self.fail_unless_ended(epoch, e.to_string());
                if clock_is_off && self.epoch() == epoch {
                    self.connect_again_when_the_clock_is_right(epoch);
                }
                return failed;
            }
        };
        if self.epoch() != epoch {
            self.disconnect(conn).await;
            return Ok(self.snapshot());
        }

        self.change(|session| session.connected(conn));
        self.spawn_pump(conn);
        // Ended before the list came: the step that ended this one drops the connection, since
        // it is the session's now.
        match self
            .unless_ended(epoch, self.backend().list_rooms(conn))
            .await
        {
            None => Ok(self.snapshot()),
            Some(Ok(rooms)) => {
                self.change(|session| session.listed(&rooms));
                Ok(self.snapshot())
            }
            Some(Err(e)) => self.fail_unless_ended(epoch, e),
        }
    }

    /// After the server refused the connection because this computer's clock is off, connects
    /// again once the clock agrees with the server's, so putting the clock right is all the
    /// person has to do. Ends when the step is ended (the person connected again by hand, or
    /// left), as `epoch` says.
    fn connect_again_when_the_clock_is_right(&self, epoch: u64) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                this.pause(epoch, this.session.timing.clock_recheck_interval)
                    .await;
                if this.epoch() != epoch {
                    return;
                }
                if this.backend().clock_is_right().await {
                    break;
                }
            }
            let _ = this.connect(epoch).await;
        });
    }

    /// The connection the room's operations use, if a room can be entered now.
    fn connection_to_enter(&self) -> Result<u32, String> {
        let session = self.lock();
        if session.in_room() {
            return Err("Already in a room".to_string());
        }
        session
            .connection_id()
            .ok_or_else(|| "Not connected to the signaling server".to_string())
    }

    /// Reaches the server again after the connection dropped, and rejoins the room the
    /// participant is in, if it is in one.
    ///
    /// Retries with a backoff. While a room is open its screen stays up and the reconnect
    /// reports progress; otherwise the phase is `connecting_server` and, on giving up, `error` -
    /// what a failed first connect looks like.
    ///
    /// The audio goes on meanwhile if `keep_audio`: it does not go through the server, so the
    /// server being gone is no reason to silence the room. It is not when the audio is what is
    /// being started over (see `Audio::Rejoin`).
    async fn reconnect(&self, epoch: u64, keep_audio: bool) -> Result<Snapshot, String> {
        let _flow = self.session.flow.lock().await;
        if self.epoch() != epoch {
            return Ok(self.snapshot());
        }
        // Read once it is this step's turn: the room the participant is in now is the one to
        // rejoin, not the one it was in when the connection was lost.
        let rejoin = self.lock().rejoin_code();

        self.drop_connection_keeping(keep_audio).await;
        let was_in_room = rejoin.is_some();
        self.change(|session| session.reconnecting(was_in_room));

        for attempt in 1..=MAX_RECONNECT_ATTEMPTS {
            if self.epoch() != epoch {
                return Ok(self.snapshot());
            }
            let outcome = self.try_reconnect(epoch, rejoin.as_deref()).await;
            let Err(e) = outcome else {
                return Ok(self.snapshot());
            };
            tracing::warn!(
                "Signaling reconnect attempt {}/{} failed: {}",
                attempt,
                MAX_RECONNECT_ATTEMPTS,
                e
            );
            if attempt == MAX_RECONNECT_ATTEMPTS || e.code.is_some_and(RefusalCode::is_final) {
                if was_in_room {
                    self.change(|session| session.reconnect_failed(e.clone()));
                    return Err(e.message);
                }
                return self.fail_unless_ended(epoch, e);
            }
            self.pause(epoch, self.session.timing.reconnect_base_delay * attempt)
                .await;
        }
        Ok(self.snapshot())
    }

    /// One attempt of [`Driver::reconnect`]. Ok also when the step was ended meanwhile.
    async fn try_reconnect(&self, epoch: u64, rejoin: Option<&str>) -> Result<(), EntryFailure> {
        let connected = self.unless_ended(epoch, self.backend().connect()).await;
        let conn = match connected {
            None => return Ok(()),
            Some(conn) => conn.map_err(|e| e.to_string())?,
        };
        if self.epoch() != epoch {
            self.disconnect(conn).await;
            return Ok(());
        }

        let entered = self
            .unless_ended(epoch, async {
                match rejoin {
                    Some(code) => {
                        let name = self.backend().peer_name();
                        let entered = self.backend().join_room(conn, code, &name).await?;
                        self.backend().entered_as(entered.peer_id);
                        let (running, healths) = self.backend().audio_state();
                        let healths = if running { healths } else { Vec::new() };
                        let audio = self.change_audio(|session| {
                            session.entered_again(conn, entered, name, &healths)
                        });
                        self.spawn_pump(conn);
                        self.run_audio(conn, audio).await;
                    }
                    None => {
                        let rooms = self.backend().list_rooms(conn).await?;
                        self.change(|session| session.reconnected(conn, &rooms));
                        self.spawn_pump(conn);
                    }
                }
                Ok::<(), EntryFailure>(())
            })
            .await;
        match entered {
            Some(Ok(())) => Ok(()),
            // Ended, or failed: either way the connection made for this attempt is no use to
            // anyone.
            Some(Err(e)) => {
                self.disconnect(conn).await;
                Err(e)
            }
            None => {
                self.disconnect(conn).await;
                Ok(())
            }
        }
    }

    // =========================================================================
    // The room's events
    // =========================================================================

    /// Reads the room's events from `conn` for as long as it is the session's connection. A drop
    /// while merely connected to the server (browsing the room list) needs the same detection as
    /// one in a room.
    fn spawn_pump(&self, conn: u32) {
        self.spawn_keep_alive(conn);
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(this.session.timing.poll_interval).await;
                if this.lock().connection_id() != Some(conn) {
                    return;
                }
                let events = match this.backend().poll_events(conn).await {
                    Ok(events) => events,
                    Err(e) => {
                        tracing::error!("Failed to poll signaling events: {}", e);
                        continue;
                    }
                };
                if !events.is_empty() && !this.handle_events(conn, events).await {
                    return;
                }
                this.follow_the_audio_links(conn).await;
            }
        });
    }

    fn spawn_keep_alive(&self, conn: u32) {
        let this = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(this.session.timing.ping_interval).await;
                let in_room = {
                    let session = this.lock();
                    if session.connection_id() != Some(conn) {
                        return;
                    }
                    session.in_room()
                };
                if let Err(e) = this.backend().keep_alive(conn, in_room).await {
                    tracing::debug!("Keep-alive ping for conn_id={} failed: {}", conn, e);
                    return;
                }
            }
        });
    }

    /// Tells the roster how each audio link is doing, and carries out what it then does about
    /// the audio. The server tells of a peer that left, not of one whose connection it has not
    /// yet found dead, so a link gone silent is the only sign that its peer is no longer there to
    /// hear it.
    async fn follow_the_audio_links(&self, conn: u32) {
        let _flow = self.session.flow.lock().await;
        // Read once it is this step's turn: a step that was opening links while this one waited
        // has opened them by now.
        let (running, healths) = self.backend().audio_state();
        let claims = self.backend().link_claims();
        let audio = self.change_audio(|session| {
            let mut audio = session.following_the_links(conn, running, healths);
            audio.extend(session.links_claimed(conn, claims));
            audio
        });
        self.run_audio(conn, audio).await;
        if self.backend().address_moved() {
            tracing::info!("The audio socket is at an address the room was not told: telling it");
            self.advertise(conn).await;
        }
    }

    /// Ends the connection `conn` and gets it back, rejoining the room the participant is in,
    /// unless `conn` is no longer the session's. The audio goes on meanwhile if `keep_audio`
    /// (see [`Driver::reconnect`]).
    fn get_connection_back(&self, conn: u32, keep_audio: bool) {
        let Some(epoch) = self.lock().next_epoch_of(conn) else {
            return;
        };
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.reconnect(epoch, keep_audio).await;
        });
    }

    fn give_up_the_room(&self, conn: u32) {
        let Some(epoch) = self.lock().next_epoch_of(conn) else {
            return;
        };
        let this = self.clone();
        tokio::spawn(async move {
            let _ = this.connect(epoch).await;
            let _ = this.fail_unless_ended(
                epoch,
                EntryFailure {
                    code: Some(RefusalCode::Replaced),
                    message: NetworkError::Replaced.to_string(),
                },
            );
        });
    }

    /// Handles one batch of events, in order. False when `conn` is finished with and the events
    /// after the one that ended it are not to be read.
    async fn handle_events(&self, conn: u32, events: Vec<Polled<B::Other>>) -> bool {
        for event in events {
            if let Polled::Room(event) = &event {
                self.backend().room_event(event);
            }
            match event {
                Polled::Other(event) => self.backend().other_event(event).await,
                Polled::Room(RoomEvent::PeerJoined(peer)) => {
                    let _flow = self.session.flow.lock().await;
                    self.change(|session| session.peer_joined(conn, peer));
                }
                Polled::Room(RoomEvent::PeerUpdated(peer)) => {
                    let _flow = self.session.flow.lock().await;
                    let audio = self.change_audio(|session| session.peer_updated(conn, peer));
                    self.run_audio(conn, audio).await;
                }
                Polled::Room(RoomEvent::PeerLeft(peer_id)) => {
                    let _flow = self.session.flow.lock().await;
                    let audio = self.change_audio(|session| session.peer_left(conn, peer_id));
                    self.run_audio(conn, audio).await;
                }
                Polled::Room(RoomEvent::Replaced) => {
                    tracing::warn!("{}", NetworkError::Replaced);
                    self.give_up_the_room(conn);
                    return false;
                }
                Polled::Room(RoomEvent::ConnectionLost(reason)) => {
                    // A network blip, a proxy reset or a server restart: the connection is dead
                    // either way.
                    tracing::warn!("Signaling connection lost: {}", reason);
                    self.get_connection_back(conn, true);
                    return false;
                }
            }
        }
        true
    }

    // =========================================================================
    // The audio
    // =========================================================================

    /// Carries out what the roster decided about the audio.
    async fn run_audio(&self, conn: u32, audio: Vec<Audio>) {
        // The links started after this app told the room its address are to peers who learn of it
        // only now
        let mut advertised = false;
        for step in audio {
            match step {
                Audio::Advertise => {
                    self.advertise(conn).await;
                    advertised = true;
                }
                Audio::Open => {
                    if let Err(e) = self.backend().open_audio().await {
                        tracing::error!("Failed to start the audio session: {}", e);
                    }
                }
                Audio::Rejoin => {
                    tracing::warn!(
                        "An audio link gave up and nobody is heard: entering the room again"
                    );
                    // Entering again is for telling the room a new audio address: the audio
                    // starts over with it
                    self.get_connection_back(conn, false);
                    // The rest is for a room this participant is on its way out of
                    return;
                }
                Audio::End { peer } => {
                    if let Err(e) = self.backend().unlink(peer).await {
                        tracing::error!("Failed to close an audio link: {}", e);
                    }
                }
                Audio::Relink { from, to } => {
                    if let Err(e) = self.backend().relink(from, to).await {
                        tracing::error!("Failed to carry an audio link over: {}", e);
                    }
                }
                Audio::Start {
                    peer,
                    candidates,
                    origins,
                    link_key,
                } => {
                    let candidate_count = candidates.len();
                    match self
                        .backend()
                        .link(conn, peer, candidates, origins, link_key, advertised)
                        .await
                    {
                        Ok(()) => tracing::info!(
                            "Audio link started ({} address candidate(s))",
                            candidate_count
                        ),
                        Err(e) => {
                            // Allow a later update to retry rather than leaving the participant
                            // permanently unheard.
                            self.change(|session| session.start_failed(peer));
                            tracing::error!("Failed to start an audio link: {}", e);
                        }
                    }
                }
            }
        }
    }

    /// Advertises this participant's audio address to the room.
    ///
    /// Not fatal for chat or the participant list, which go through the signaling server; only
    /// audio depends on this.
    async fn advertise(&self, conn: u32) {
        if let Err(e) = self.backend().advertise(conn).await {
            tracing::error!("Failed to publish our audio address: {}", e);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;
    use crate::network::room_session::Phase;
    use crate::network::signaling::InviteCode;
    use crate::network::LinkIdentity;

    /// A server that lets everyone in, and what it was asked, in order
    #[derive(Default)]
    struct FakeBackend {
        asked: Mutex<Vec<String>>,
        /// What each poll brings, oldest first; a poll with nothing left brings nothing
        polls: Mutex<VecDeque<Vec<Polled<()>>>>,
        /// How many connects fail before one is made
        refusing: Mutex<u32>,
        connections: Mutex<u32>,
        /// Who is in the room when it is entered
        peers: Mutex<Vec<PeerInfo>>,
        /// Whether audio runs, and how each link is doing
        audio: Mutex<(bool, Vec<(Uuid, LinkHealth)>)>,
        refused: Mutex<Option<EntryFailure>>,
        /// Whether the server leaves a room entry unanswered
        silent: std::sync::atomic::AtomicBool,
        /// The ids the far ends of the links say the room knows them by
        claims: Mutex<Vec<(Uuid, LinkClaim)>>,
        /// How many times the claims were read
        claim_reads: std::sync::atomic::AtomicU32,
        /// Whether STUN saw the audio socket at an address the room was not told; told, it is not
        moved: std::sync::atomic::AtomicBool,
        pings: Mutex<Vec<(u32, bool)>>,
    }

    impl FakeBackend {
        fn asked(&self, what: &str) -> usize {
            self.asked
                .lock()
                .unwrap()
                .iter()
                .filter(|asked| asked.as_str() == what)
                .count()
        }

        fn ask(&self, what: impl Into<String>) {
            self.asked.lock().unwrap().push(what.into());
        }

        async fn answer_entry(&self) {
            if self.silent.load(std::sync::atomic::Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
        }

        fn entered(&self) -> Entered {
            Entered {
                room_id: "room".to_string(),
                peer_id: Uuid::from_u128(1),
                invite_code: "ABC234XYZ".parse::<InviteCode>().unwrap(),
                peers: self.peers.lock().unwrap().clone(),
                created: false,
            }
        }
    }

    impl Backend for FakeBackend {
        type Other = ();

        async fn connect(&self) -> Result<u32, NetworkError> {
            self.ask("connect");
            let mut refusing = self.refusing.lock().unwrap();
            if *refusing > 0 {
                *refusing -= 1;
                return Err(NetworkError::ConnectionClosed);
            }
            let mut connections = self.connections.lock().unwrap();
            *connections += 1;
            Ok(*connections)
        }

        async fn disconnect(&self, _conn: u32) -> Result<(), String> {
            self.ask("disconnect");
            Ok(())
        }

        async fn list_rooms(&self, _conn: u32) -> Result<Vec<RoomInfo>, String> {
            self.ask("list_rooms");
            Ok(Vec::new())
        }

        async fn create_room(&self, _conn: u32, _peer_name: &str) -> Result<Entered, EntryFailure> {
            self.ask("create_room");
            self.answer_entry().await;
            Ok(self.entered())
        }

        async fn join_room(
            &self,
            _conn: u32,
            code: &str,
            _peer_name: &str,
        ) -> Result<Entered, EntryFailure> {
            self.ask(format!("join_room {code}"));
            self.answer_entry().await;
            match self.refused.lock().unwrap().clone() {
                Some(failure) => Err(failure),
                None => Ok(self.entered()),
            }
        }

        async fn leave_room(&self, _conn: u32) -> Result<(), String> {
            self.ask("leave_room");
            Ok(())
        }

        async fn keep_alive(&self, conn: u32, in_room: bool) -> Result<(), String> {
            self.pings.lock().unwrap().push((conn, in_room));
            Ok(())
        }

        async fn poll_events(&self, _conn: u32) -> Result<Vec<Polled<()>>, String> {
            Ok(self.polls.lock().unwrap().pop_front().unwrap_or_default())
        }

        async fn other_event(&self, _event: ()) {}

        fn peer_name(&self) -> String {
            "Aki".to_string()
        }

        async fn clock_is_right(&self) -> bool {
            true
        }

        async fn stop_audio(&self) {
            self.ask("stop_audio");
        }

        fn entered_as(&self, _id: Uuid) {}

        fn link_claims(&self) -> Vec<(Uuid, LinkClaim)> {
            self.claim_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            self.claims.lock().unwrap().clone()
        }

        fn audio_state(&self) -> (bool, Vec<(Uuid, LinkHealth)>) {
            self.audio.lock().unwrap().clone()
        }

        fn address_moved(&self) -> bool {
            self.moved.load(std::sync::atomic::Ordering::SeqCst)
        }

        async fn advertise(&self, _conn: u32) -> Result<(), String> {
            self.ask("advertise");
            self.moved.store(false, std::sync::atomic::Ordering::SeqCst);
            Ok(())
        }

        async fn open_audio(&self) -> Result<(), String> {
            self.ask("open_audio");
            Ok(())
        }

        async fn link(
            &self,
            _conn: u32,
            _peer: Uuid,
            _candidates: Vec<std::net::SocketAddr>,
            _origins: crate::network::CandidateOrigins,
            _link_key: String,
            advertised_just_now: bool,
        ) -> Result<(), String> {
            self.ask("link");
            if advertised_just_now {
                self.ask("link after advertising");
            }
            Ok(())
        }

        async fn unlink(&self, _peer: Uuid) -> Result<(), String> {
            self.ask("unlink");
            Ok(())
        }

        async fn relink(&self, from: Uuid, to: Uuid) -> Result<(), String> {
            self.ask(format!("relink {from} {to}"));
            Ok(())
        }

        fn carry(&self, from: Uuid, to: Uuid) {
            self.ask(format!("carry {from} {to}"));
        }

        fn announce(&self, snapshot: &Snapshot) {
            for participant in snapshot.room.iter().flat_map(|room| &room.participants) {
                self.ask(format!("announce {}", participant.id));
            }
        }
    }

    fn driver_over(backend: FakeBackend) -> Driver<FakeBackend> {
        let timing = Timing {
            reconnect_base_delay: Duration::from_millis(10),
            clock_recheck_interval: Duration::from_millis(100),
            poll_interval: Duration::from_millis(10),
            ping_interval: Duration::from_millis(10),
        };
        Driver::new(Arc::new(RoomSession::new(timing)), Arc::new(backend))
    }

    async fn until(driver: &Driver<FakeBackend>, wanted: impl Fn(&Snapshot) -> bool) -> Snapshot {
        for _ in 0..500 {
            let snapshot = driver.snapshot();
            if wanted(&snapshot) {
                return snapshot;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "the session never got there; it is at {:?}",
            driver.snapshot()
        );
    }

    async fn until_pinged(driver: &Driver<FakeBackend>, wanted: (u32, bool)) {
        for _ in 0..500 {
            if driver.backend().pings.lock().unwrap().contains(&wanted) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!(
            "no ping {:?}; there were {:?}",
            wanted,
            driver.backend().pings.lock().unwrap()
        );
    }

    #[tokio::test]
    async fn a_connected_participant_is_pinged_for_and_one_in_a_room_is_pinged_as_in_a_room() {
        let driver = driver_over(FakeBackend::default());

        driver.connect_afresh().await.unwrap();
        until_pinged(&driver, (1, false)).await;
        driver.create().await.unwrap();

        until_pinged(&driver, (1, true)).await;
    }

    #[tokio::test]
    async fn after_the_session_ended_its_connection_is_not_pinged_any_more() {
        let driver = driver_over(FakeBackend::default());
        driver.connect_afresh().await.unwrap();
        until_pinged(&driver, (1, false)).await;

        driver.end().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let pinged = driver.backend().pings.lock().unwrap().len();
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(driver.backend().pings.lock().unwrap().len(), pinged);
    }

    #[tokio::test]
    async fn a_room_is_created_after_connecting_lists_the_rooms_first_and_puts_the_participant_in_it(
    ) {
        let driver = driver_over(FakeBackend::default());

        driver.connect_afresh().await.unwrap();
        let snapshot = driver.create().await.unwrap();

        assert_eq!(snapshot.phase, Phase::Connected);
        assert_eq!(
            snapshot.room.map(|room| room.invite_code),
            Some("ABC234XYZ".to_string())
        );
        let asked = driver.backend().asked.lock().unwrap().clone();
        assert_eq!(
            asked,
            [
                "connect",
                "list_rooms",
                "create_room",
                "advertise",
                "open_audio"
            ]
        );
    }

    async fn cancelling_an_unanswered_entry(
        entry: impl FnOnce(Driver<FakeBackend>) -> tokio::task::JoinHandle<Result<Snapshot, String>>,
        asked: &str,
    ) {
        let driver = driver_over(FakeBackend::default());
        driver.connect_afresh().await.unwrap();
        driver
            .backend()
            .silent
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let entering = entry(driver.clone());
        until(&driver, |_| driver.backend().asked(asked) == 1).await;

        let snapshot = tokio::time::timeout(Duration::from_secs(5), driver.connect_afresh())
            .await
            .expect("the cancel waited for the unanswered entry")
            .unwrap();

        assert_eq!(snapshot.phase, Phase::ServerConnected);
        assert_eq!(snapshot.connection_id, Some(2));
        assert_eq!(entering.await.unwrap(), Err(ENTRY_CANCELLED.to_string()));
        assert_eq!(driver.backend().asked("disconnect"), 1);
    }

    #[tokio::test]
    async fn the_server_does_not_answer_a_join_and_the_person_cancels_it_connects_again() {
        cancelling_an_unanswered_entry(
            |driver| tokio::spawn(async move { driver.join("ABC234XYZ".to_string()).await }),
            "join_room ABC234XYZ",
        )
        .await;
    }

    #[tokio::test]
    async fn the_server_does_not_answer_a_create_and_the_person_cancels_it_connects_again() {
        cancelling_an_unanswered_entry(
            |driver| tokio::spawn(async move { driver.create().await }),
            "create_room",
        )
        .await;
    }

    #[tokio::test]
    async fn the_connection_is_lost_in_a_room_enters_the_same_room_again_over_a_new_connection() {
        let driver = driver_over(FakeBackend::default());
        driver.connect_afresh().await.unwrap();
        driver.create().await.unwrap();

        driver
            .backend()
            .polls
            .lock()
            .unwrap()
            .push_back(vec![Polled::Room(RoomEvent::ConnectionLost(
                "reset".to_string(),
            ))]);
        until(&driver, |_| {
            driver.backend().asked("join_room ABC234XYZ") == 1
        })
        .await;
        let snapshot = until(&driver, |s| {
            s.phase == Phase::Connected && s.connection_id == Some(2)
        })
        .await;

        assert!(snapshot.room.is_some());
        assert_eq!(driver.backend().asked("connect"), 2);
        assert_eq!(driver.backend().asked("disconnect"), 1);
    }

    #[tokio::test]
    async fn the_seat_is_given_to_a_newer_connection_of_the_same_device_leaves_the_room_and_does_not_enter_it_again(
    ) {
        let driver = driver_over(FakeBackend::default());
        driver.connect_afresh().await.unwrap();
        driver.create().await.unwrap();

        driver
            .backend()
            .polls
            .lock()
            .unwrap()
            .push_back(vec![Polled::Room(RoomEvent::Replaced)]);
        let snapshot = until(&driver, |s| s.phase == Phase::Error).await;
        tokio::time::sleep(Duration::from_millis(100)).await;

        assert_eq!(snapshot.error_code, Some(RefusalCode::Replaced));
        assert!(snapshot.room.is_none());
        assert_eq!(snapshot.connection_id, Some(2));
        assert_eq!(driver.backend().asked("stop_audio"), 1);
        assert_eq!(driver.backend().asked("join_room ABC234XYZ"), 0);
        assert_eq!(driver.backend().asked("connect"), 2);
    }

    #[tokio::test]
    async fn the_server_does_not_answer_the_first_attempts_to_get_the_connection_back_tries_again()
    {
        let driver = driver_over(FakeBackend::default());
        driver.connect_afresh().await.unwrap();
        driver.create().await.unwrap();
        *driver.backend().refusing.lock().unwrap() = 2;

        driver
            .backend()
            .polls
            .lock()
            .unwrap()
            .push_back(vec![Polled::Room(RoomEvent::ConnectionLost(
                "reset".to_string(),
            ))]);
        until(&driver, |_| {
            driver.backend().asked("join_room ABC234XYZ") == 1
        })
        .await;

        assert_eq!(driver.backend().asked("connect"), 4);
    }

    #[tokio::test]
    async fn the_participant_is_done_leaves_the_room_and_lets_go_of_the_connection_for_good() {
        let driver = driver_over(FakeBackend::default());
        driver.connect_afresh().await.unwrap();
        driver.create().await.unwrap();

        driver.end().await;
        // A connection that dropped after this is not a reason to connect again
        driver
            .backend()
            .polls
            .lock()
            .unwrap()
            .push_back(vec![Polled::Room(RoomEvent::ConnectionLost(
                "reset".to_string(),
            ))]);
        tokio::time::sleep(Duration::from_millis(200)).await;

        assert_eq!(driver.backend().asked("leave_room"), 1);
        assert_eq!(driver.backend().asked("disconnect"), 1);
        assert_eq!(driver.backend().asked("connect"), 1);
    }

    fn at(id: u128, name: &str, address: &str) -> PeerInfo {
        PeerInfo {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            candidates: vec![crate::network::AddressCandidate::host(
                address.parse().unwrap(),
            )],
            joined_at: 0,
            features: vec![],
            link_key: LinkIdentity::from_seed(id as u8).public_key(),
            audio: None,
        }
    }

    /// A room Aki created with Ben in it, heard on the audio link there is to him
    async fn room_with_ben_heard(ben: PeerInfo) -> Driver<FakeBackend> {
        let backend = FakeBackend::default();
        *backend.peers.lock().unwrap() = vec![ben.clone()];
        *backend.audio.lock().unwrap() = (true, vec![(ben.id, LinkHealth::Heard)]);
        let driver = driver_over(backend);
        driver.connect_afresh().await.unwrap();
        driver.create().await.unwrap();
        assert_eq!(driver.backend().asked("link"), 1);
        driver
    }

    #[tokio::test]
    async fn the_link_to_someone_in_the_room_on_entering_it_is_started_after_advertising_and_one_to_someone_who_tells_their_address_later_is_not(
    ) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        assert_eq!(driver.backend().asked("link after advertising"), 1);

        let cleo = at(3, "Cleo", "192.0.2.3:6000");
        driver.backend().polls.lock().unwrap().push_back(vec![
            Polled::Room(RoomEvent::PeerJoined(PeerInfo {
                candidates: vec![],
                ..cleo.clone()
            })),
            Polled::Room(RoomEvent::PeerUpdated(cleo)),
        ]);
        until(&driver, |_| driver.backend().asked("link") == 2).await;

        assert_eq!(driver.backend().asked("link after advertising"), 1);
    }

    async fn lose_the_connection_and_get_it_back(driver: &Driver<FakeBackend>) {
        driver
            .backend()
            .polls
            .lock()
            .unwrap()
            .push_back(vec![Polled::Room(RoomEvent::ConnectionLost(
                "reset".to_string(),
            ))]);
        until(driver, |_| {
            driver.backend().asked("join_room ABC234XYZ") == 1
        })
        .await;
        until(driver, |s| {
            s.phase == Phase::Connected && s.connection_id == Some(2)
        })
        .await;
    }

    #[tokio::test]
    async fn the_connection_is_lost_and_ben_comes_back_under_a_new_id_carries_him_over_before_the_new_id_is_announced(
    ) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().peers.lock().unwrap() = vec![at(3, "Ben", "192.0.2.2:5000")];
        *driver.backend().claims.lock().unwrap() = vec![(
            id(2),
            LinkClaim::made_by(&LinkIdentity::from_seed(3), id(3)),
        )];
        let reads = || {
            driver
                .backend()
                .claim_reads
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let asked_at = reads();
        until(&driver, |_| reads() >= asked_at + 2).await;

        lose_the_connection_and_get_it_back(&driver).await;

        let asked = driver.backend().asked.lock().unwrap().clone();
        let position = |what: String| asked.iter().position(|asked| *asked == what);
        let carried = position(format!("carry {} {}", id(2), id(3))).expect("Ben is carried over");
        let announced = position(format!("announce {}", id(3))).expect("his new id is announced");
        assert!(carried < announced, "{asked:?}");
    }

    #[tokio::test]
    async fn the_connection_is_lost_while_the_audio_is_heard_enters_the_room_again_without_stopping_the_audio(
    ) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;

        lose_the_connection_and_get_it_back(&driver).await;

        assert_eq!(driver.backend().asked("stop_audio"), 0);
        assert_eq!(driver.backend().asked("unlink"), 0);
        assert_eq!(driver.backend().asked("link"), 1);
        assert_eq!(driver.snapshot().streaming_peer_ids, [id_text(2)]);
    }

    #[tokio::test]
    async fn the_connection_is_lost_and_ben_is_listed_under_a_new_id_and_the_link_says_it_is_him_goes_on_with_the_audio_link_as_his_new_id(
    ) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().peers.lock().unwrap() = vec![at(3, "Ben", "192.0.2.2:5000")];
        *driver.backend().claims.lock().unwrap() = vec![(
            id(2),
            LinkClaim::made_by(&LinkIdentity::from_seed(3), id(3)),
        )];
        // The link has said so before the connection is lost: the roster has heard it
        let reads = || {
            driver
                .backend()
                .claim_reads
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let asked_at = reads();
        until(&driver, |_| reads() >= asked_at + 2).await;

        lose_the_connection_and_get_it_back(&driver).await;

        assert_eq!(driver.backend().asked("stop_audio"), 0);
        assert_eq!(driver.backend().asked("unlink"), 0);
        assert_eq!(driver.backend().asked("link"), 1);
        assert_eq!(
            driver.backend().asked(&format!(
                "relink {} {}",
                Uuid::from_u128(2),
                Uuid::from_u128(3)
            )),
            1
        );
        assert_eq!(driver.snapshot().streaming_peer_ids, [id_text(3)]);
    }

    #[tokio::test]
    async fn the_connection_is_lost_and_someone_is_listed_with_ben_s_name_and_addresses_and_the_link_does_not_say_it_is_them_opens_a_link_to_them_and_keeps_bens(
    ) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().peers.lock().unwrap() = vec![at(3, "Ben", "192.0.2.2:5000")];

        lose_the_connection_and_get_it_back(&driver).await;

        assert_eq!(driver.backend().asked("link"), 2);
        assert!(!driver
            .backend()
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|asked| asked.starts_with("relink")));
        assert_eq!(driver.backend().asked("unlink"), 0);
        assert_eq!(driver.snapshot().streaming_peer_ids, [id_text(3)]);
    }

    /// Someone else on the link names the id of an entry that has Ben's name and addresses, but
    /// cannot sign for it: the key listed for that entry is not theirs.
    #[tokio::test]
    async fn the_connection_is_lost_and_the_link_names_the_entry_with_ben_s_name_and_addresses_without_that_entry_s_key_opens_a_link_to_them_and_keeps_bens(
    ) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().peers.lock().unwrap() = vec![at(3, "Ben", "192.0.2.2:5000")];
        *driver.backend().claims.lock().unwrap() = vec![(
            id(2),
            LinkClaim::made_by(&LinkIdentity::from_seed(99), id(3)),
        )];
        let reads = || {
            driver
                .backend()
                .claim_reads
                .load(std::sync::atomic::Ordering::SeqCst)
        };
        let asked_at = reads();
        until(&driver, |_| reads() >= asked_at + 2).await;

        lose_the_connection_and_get_it_back(&driver).await;

        assert_eq!(driver.backend().asked("link"), 2);
        assert!(!driver
            .backend()
            .asked
            .lock()
            .unwrap()
            .iter()
            .any(|asked| asked.starts_with("relink")));
        assert_eq!(driver.snapshot().streaming_peer_ids, [id_text(3)]);
    }

    #[tokio::test]
    async fn the_connection_is_lost_and_ben_is_listed_at_another_address_opens_a_link_to_him_again()
    {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().peers.lock().unwrap() = vec![at(3, "Ben", "192.0.2.9:7000")];

        lose_the_connection_and_get_it_back(&driver).await;

        assert_eq!(driver.backend().asked("stop_audio"), 0);
        assert_eq!(driver.backend().asked("link"), 2);
        assert_eq!(driver.snapshot().streaming_peer_ids, [id_text(3)]);
    }

    /// Entering the room again is how a link that gave up and nobody is heard tells the room a
    /// new audio address: the audio starts over with it.
    #[tokio::test]
    async fn a_link_gives_up_and_nobody_is_heard_enters_the_room_again_with_the_audio_stopped() {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().audio.lock().unwrap() = (true, vec![(id(2), LinkHealth::Failed)]);

        until(&driver, |_| {
            driver.backend().asked("join_room ABC234XYZ") == 1
        })
        .await;

        assert_eq!(driver.backend().asked("stop_audio"), 1);
    }

    /// A router that gives the audio socket another address, and STUN sees it while a link has
    /// heard nothing: the room is told it, and only once.
    #[tokio::test]
    async fn the_audio_socket_is_seen_at_an_address_the_room_was_not_told_tells_the_room_once() {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        let told_before = driver.backend().asked("advertise");
        driver
            .backend()
            .moved
            .store(true, std::sync::atomic::Ordering::SeqCst);

        until(&driver, |_| {
            driver.backend().asked("advertise") == told_before + 1
        })
        .await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;

        assert_eq!(driver.backend().asked("advertise"), told_before + 1);
    }

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn id_text(n: u128) -> String {
        id(n).to_string()
    }

    async fn rejoin_refused_with(code: RefusalCode) -> (Driver<FakeBackend>, Snapshot) {
        let driver = room_with_ben_heard(at(2, "Ben", "192.0.2.2:5000")).await;
        *driver.backend().refused.lock().unwrap() = Some(EntryFailure {
            code: Some(code),
            message: "refused".to_string(),
        });
        driver
            .backend()
            .polls
            .lock()
            .unwrap()
            .push_back(vec![Polled::Room(RoomEvent::ConnectionLost(
                "reset".to_string(),
            ))]);
        let failed = until(&driver, |s| s.signaling_reconnect == Reconnect::Failed).await;
        (driver, failed)
    }

    #[tokio::test]
    async fn a_rejoin_refused_for_good_is_not_tried_again_and_the_audio_goes_on() {
        let (driver, failed) = rejoin_refused_with(RefusalCode::RoomNotFound).await;

        assert_eq!(driver.backend().asked("join_room ABC234XYZ"), 1);
        assert_eq!(driver.backend().asked("stop_audio"), 0);
        assert_eq!(
            failed.signaling_reconnect_error_code,
            Some(RefusalCode::RoomNotFound)
        );
    }

    #[tokio::test]
    async fn a_rejoin_refused_for_now_is_tried_the_whole_count() {
        let (driver, _) = rejoin_refused_with(RefusalCode::RoomFull).await;

        assert_eq!(
            driver.backend().asked("join_room ABC234XYZ"),
            MAX_RECONNECT_ATTEMPTS as usize
        );
    }
}
