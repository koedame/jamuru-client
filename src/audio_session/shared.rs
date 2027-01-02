//! What a running audio session publishes and takes, for whoever shows or steers it: the app's
//! IPC layer and the CLI's prompt.
//!
//! The audio thread writes the readings (levels, link reports, device problems, counters); the
//! controls (mute, volumes, pans) are written by the caller and read by the audio thread on
//! its next frame. Every field is an `Arc`, so a clone of [`Shared`] is the same session's.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};

use uuid::Uuid;

use crate::audio::{
    time_align::Alignment, DeviceProblem, FlightRecorder, PeerBufferControl, PeerGain, PeerMeter,
    PlayoutStats, RoomRecorder,
};
use crate::network::{
    BandwidthStatus, ConnectionStats, LinkClaim, LinkFacts, LinkHealth, LinkIdentity,
    PeerLatencyInfo, MAX_PEERS_PER_ROOM,
};

/// How many audio links a session holds at most: one to each of the others in a full room.
pub const MAX_LINKS: usize = MAX_PEERS_PER_ROOM - 1;

/// What the audio thread publishes about each link, by the participant the link is to, in the
/// order the links were opened
pub type LinkReports = RwLock<Vec<(Uuid, Arc<LinkReport>)>>;

/// How many ended links a running session keeps, the latest ones
const KEPT_ENDED_LINKS: usize = 32;

/// Connection state and, when it failed, why
type ConnectionStateSnapshot = Option<(String, Option<String>)>;

/// What the link carries versus what the preset needs
///
/// Bitrate adaptation would need a variable-rate codec, which no preset uses, so
/// this is a warning signal rather than an input to adaptation.
#[derive(Debug, Clone, Copy)]
pub struct BandwidthSnapshot {
    /// Measured throughput in bits per second
    pub measured_bps: f64,
    /// Bits per second the preset needs in one direction
    pub required_bps: f64,
    /// How the measurement compares with the requirement, or `None` when the
    /// interval carried zero bytes (nothing is arriving from the peer, which is
    /// not the same as a narrow link)
    pub status: Option<BandwidthStatus>,
}

/// What the audio thread publishes about the link to one participant
#[derive(Default)]
pub struct LinkReport {
    /// Connection statistics, once the link is up
    pub stats: RwLock<Option<ConnectionStats>>,
    /// Measured bandwidth against what the preset needs
    pub bandwidth: RwLock<Option<BandwidthSnapshot>>,
    /// Connection state
    connection_state: RwLock<ConnectionStateSnapshot>,
    /// Delay their play-out buffer holds, in microseconds
    ///
    /// Integer microseconds rather than a float, so it fits an atomic without
    /// bit-casting. Feeds the latency breakdown shown to the user.
    pub jitter_buffer_delay_us: AtomicU32,
    /// What their app told about its audio (`LatencyInfoMessage`)
    pub latency_info: RwLock<Option<PeerLatencyInfo>>,
    /// What went wrong with the audio received on the link, and when
    pub flight: OnceLock<Arc<FlightRecorder>>,
    /// What the mix measured of them
    pub meter: Arc<PeerMeter>,
    /// The address the link runs on, once it is up
    pub remote_addr: RwLock<Option<SocketAddr>>,
    /// What their play-out buffer did
    pub playout: RwLock<PlayoutStats>,
    /// The play-out delay in force, after any adaptation, in frames
    pub delay_frames: AtomicU32,
    /// How this link came up, once the connection exists
    pub link_facts: RwLock<Option<Arc<LinkFacts>>>,
    /// What their app claimed, over the encrypted link, about the id the room knows them by
    pub peer_claim: RwLock<Option<LinkClaim>>,
}

impl LinkReport {
    pub fn state(&self) -> ConnectionStateSnapshot {
        self.connection_state.read().ok().and_then(|c| c.clone())
    }

    pub fn set_state(&self, state: &str, error: Option<String>) {
        if let Ok(mut published) = self.connection_state.write() {
            *published = Some((state.to_string(), error));
        }
    }

    /// Whether nothing has come in from the peer yet, in whatever state the link is. A link that
    /// was "connected" on a guess and then declared lost for hearing nothing is still this.
    pub fn heard_nothing(&self) -> bool {
        self.stats
            .read()
            .ok()
            .and_then(|stats| stats.as_ref().map(|s| s.packets_received == 0))
            .unwrap_or(true)
    }

    pub fn health(&self) -> LinkHealth {
        let heard = self
            .stats
            .read()
            .ok()
            .and_then(|stats| stats.as_ref().map(|s| s.packets_received > 0))
            .unwrap_or(false);
        match self.state().as_ref().map(|(state, _)| state.as_str()) {
            Some("failed") => LinkHealth::Failed,
            Some("reconnecting") => LinkHealth::Silent,
            Some("connected") if heard => LinkHealth::Heard,
            _ => LinkHealth::Starting,
        }
    }
}

/// The state of one audio session, shared between the audio thread and whoever controls it
#[derive(Clone)]
pub struct Shared {
    /// Whether the audio thread runs. Cleared by it as the very last thing it does.
    pub is_active: Arc<AtomicBool>,
    /// The flag that tells the latest session to stop, until that session has cleared up after
    /// itself. A thread that is slow to end can outlive its session, so this is how it tells
    /// whether what is published here is still its own.
    current_session: Arc<Mutex<Option<Arc<AtomicBool>>>>,
    /// Whether the microphone is muted
    pub is_muted: Arc<AtomicBool>,
    /// Whether local monitoring is on
    pub is_monitoring: Arc<AtomicBool>,
    /// Current input audio level (0-100, RMS normalized)
    pub input_level: Arc<AtomicU32>,
    /// Current output audio level (0-100, for the master meter)
    pub output_level: Arc<AtomicU32>,
    /// The audio links of the running session, in the order they were opened, with what the
    /// audio thread publishes about each
    pub links: Arc<LinkReports>,
    /// The links that ended during this session, as they looked when they ended
    pub ended: Arc<LinkReports>,
    /// Where the fader and pan of each participant stand, whether or not there is a link to
    /// them yet. The output callback reads them as it mixes.
    pub peer_gains: Arc<RwLock<HashMap<Uuid, Arc<PeerGain>>>>,
    /// The receive buffer of each participant: the owner's choice and what a participant
    /// asked of it, whether or not there is a link to them yet
    pub peer_buffers: Arc<RwLock<HashMap<Uuid, Arc<PeerBufferControl>>>>,
    /// Devices the audio thread could not open, one per direction at most
    pub device_problems: Arc<RwLock<Vec<DeviceProblem>>>,
    /// Buffer underrun count (audio glitches due to CPU/scheduling)
    pub underrun_count: Arc<AtomicU64>,
    /// How many times adaptation has grown the play-out delay this session. A
    /// delay given back on a clean link is not counted: the user is told of
    /// the link getting worse, not of it settling
    pub delay_adjustments: Arc<AtomicU64>,
    /// The play-out delay, in microseconds, that the latest growth left the
    /// grown link with
    pub adjusted_delay_us: Arc<AtomicU32>,
    /// How many times a link dropped and began to reconnect, over every link
    pub reconnect_count: Arc<AtomicU64>,
    /// How many times an established link was given up for silence, over every link
    pub silence_giveups: Arc<AtomicU64>,
    /// How many links never came up: the check of the peer's addresses ended in an error or ended early
    pub link_failures: Arc<AtomicU64>,
    /// How the session's first link came up, once the audio thread has one
    pub link_facts: Arc<RwLock<Option<Arc<LinkFacts>>>>,
    /// How many frames the limiter on what is sent brought down this session
    pub input_limited_frames: Arc<AtomicU64>,
    /// How many frames the limiter on what is played brought down this session
    pub output_limited_frames: Arc<AtomicU64>,
    /// Master output volume (0-200, 100 = unity gain)
    pub master_volume: Arc<AtomicU32>,
    /// Local (microphone) input volume (0-200, 100 = unity gain)
    pub local_volume: Arc<AtomicU32>,
    /// Local (microphone) input pan (-100 = full left, 0 = centre, 100 = full right)
    pub local_pan: Arc<AtomicI32>,
    /// Records the room to files. It outlives a session: the session's callbacks are wired to it
    /// as they start, and the session's end ends the recording.
    pub recorder: RoomRecorder,
    /// Whether the recording and streaming path lines the voices up in time, and how long this
    /// app's own voice is held back. It outlives a session, as the delays of the voices do.
    pub alignment: Arc<Alignment>,
    /// The id the room knows this app by, and the key it entered with under that id. Each link
    /// tells it to the participant at its far end.
    pub own_id: Arc<RwLock<Option<(Uuid, LinkIdentity)>>>,
    /// The addresses STUN last saw the audio socket at, asked again while a link heard nothing.
    /// The room is told the ones it was not told.
    pub seen_mappings: Arc<RwLock<Vec<SocketAddr>>>,
    /// How many times STUN was asked again, and how many times it answered
    pub restun_asked: Arc<AtomicU32>,
    pub restun_answered: Arc<AtomicU32>,
}

impl Default for Shared {
    fn default() -> Self {
        Self::new()
    }
}

impl Shared {
    pub fn new() -> Self {
        Self {
            is_active: Arc::new(AtomicBool::new(false)),
            current_session: Arc::new(Mutex::new(None)),
            is_muted: Arc::new(AtomicBool::new(false)),
            is_monitoring: Arc::new(AtomicBool::new(false)),
            input_level: Arc::new(AtomicU32::new(0)),
            output_level: Arc::new(AtomicU32::new(0)),
            links: Arc::new(RwLock::new(Vec::new())),
            ended: Arc::new(RwLock::new(Vec::new())),
            peer_gains: Arc::new(RwLock::new(HashMap::new())),
            peer_buffers: Arc::new(RwLock::new(HashMap::new())),
            device_problems: Arc::new(RwLock::new(Vec::new())),
            underrun_count: Arc::new(AtomicU64::new(0)),
            delay_adjustments: Arc::new(AtomicU64::new(0)),
            adjusted_delay_us: Arc::new(AtomicU32::new(0)),
            reconnect_count: Arc::new(AtomicU64::new(0)),
            silence_giveups: Arc::new(AtomicU64::new(0)),
            link_failures: Arc::new(AtomicU64::new(0)),
            link_facts: Arc::new(RwLock::new(None)),
            input_limited_frames: Arc::new(AtomicU64::new(0)),
            output_limited_frames: Arc::new(AtomicU64::new(0)),
            master_volume: Arc::new(AtomicU32::new(100)), // 100 = unity gain
            local_volume: Arc::new(AtomicU32::new(100)),  // 100 = unity gain
            local_pan: Arc::new(AtomicI32::new(0)),       // 0 = centre
            recorder: RoomRecorder::new(),
            alignment: Alignment::new(),
            own_id: Arc::new(RwLock::new(None)),
            seen_mappings: Arc::new(RwLock::new(Vec::new())),
            restun_asked: Arc::new(AtomicU32::new(0)),
            restun_answered: Arc::new(AtomicU32::new(0)),
        }
    }

    /// Puts the readings and the controls of a session back to where a new one starts. The
    /// mute and the master volume are left alone: they last as long as the room, which may
    /// see its audio started over. The faders of the participants are the mixer's, which sets
    /// them as they change.
    pub fn start_over(&self) {
        // Off at the start of every session: with speakers, a monitored microphone can feed
        // back, so hearing yourself is something the user asks for.
        self.is_monitoring.store(false, Ordering::SeqCst);
        self.input_level.store(0, Ordering::SeqCst);
        self.output_level.store(0, Ordering::SeqCst);
        self.underrun_count.store(0, Ordering::SeqCst);
        self.input_limited_frames.store(0, Ordering::SeqCst);
        self.output_limited_frames.store(0, Ordering::SeqCst);
        self.delay_adjustments.store(0, Ordering::SeqCst);
        self.adjusted_delay_us.store(0, Ordering::SeqCst);
        self.reconnect_count.store(0, Ordering::SeqCst);
        self.silence_giveups.store(0, Ordering::SeqCst);
        self.link_failures.store(0, Ordering::SeqCst);
        if let Ok(mut facts) = self.link_facts.write() {
            *facts = None;
        }
        if let Ok(mut links) = self.links.write() {
            links.clear();
        }
        if let Ok(mut seen) = self.seen_mappings.write() {
            seen.clear();
        }
        if let Ok(mut ended) = self.ended.write() {
            ended.clear();
        }
        if let Ok(mut problems) = self.device_problems.write() {
            problems.clear();
        }
    }

    /// Makes a new session the one that runs, and returns the flag that tells it to stop. One
    /// that has not ended yet is told to stop, and what it left here is cleared for it.
    pub(crate) fn begin_session(&self) -> Arc<AtomicBool> {
        let mut current = self.current_session();
        let stop = Arc::new(AtomicBool::new(false));
        if let Some(previous) = current.replace(stop.clone()) {
            previous.store(true, Ordering::SeqCst);
            self.clear_session();
        }
        self.is_active.store(true, Ordering::SeqCst);
        stop
    }

    /// Tells the latest session to stop. Unlike [`Command::Stop`](super::Command::Stop), this
    /// reaches it while it is still waiting for a device, or for the person to answer the
    /// system's question about the microphone.
    pub fn stop_session(&self) {
        if let Some(stop) = self.current_session().as_ref() {
            stop.store(true, Ordering::SeqCst);
        }
    }

    /// Whether no session has begun since the one `stop` was made for
    pub(crate) fn is_current_session(&self, stop: &Arc<AtomicBool>) -> bool {
        self.current_session()
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, stop))
    }

    /// The last thing a session does: clears what it published, unless a newer one has begun
    pub(crate) fn end_session(&self, stop: &Arc<AtomicBool>) {
        let mut current = self.current_session();
        if current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, stop))
        {
            self.clear_session();
            self.is_active.store(false, Ordering::SeqCst);
            *current = None;
        }
    }

    fn current_session(&self) -> std::sync::MutexGuard<'_, Option<Arc<AtomicBool>>> {
        self.current_session
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// What ends with a session: what was heard in the room, and the links
    fn clear_session(&self) {
        self.recorder.session_ended();
        if let Ok(mut links) = self.links.write() {
            links.clear();
        }
    }

    /// The fader and pan of `peer`, made at unity gain and centre the first time they are
    /// asked for.
    pub fn gain_of(&self, peer: Uuid) -> Arc<PeerGain> {
        let mut gains = self.peer_gains.write().unwrap_or_else(|e| e.into_inner());
        gains.entry(peer).or_default().clone()
    }

    /// The receive buffer of `peer`, made as the preset has it the first time it is asked for.
    pub fn buffer_of(&self, peer: Uuid) -> Arc<PeerBufferControl> {
        let mut buffers = self.peer_buffers.write().unwrap_or_else(|e| e.into_inner());
        buffers.entry(peer).or_default().clone()
    }

    /// The participant `from` is now known as `to`: what is kept under their id (the link's
    /// report and the fader) is kept under the
    /// new one, `gain` being the fader the link plays them through.
    pub fn rename_peer(&self, from: Uuid, to: Uuid, gain: Arc<PeerGain>) {
        if let Ok(mut links) = self.links.write() {
            for (peer, _) in links.iter_mut().filter(|(peer, _)| *peer == from) {
                *peer = to;
            }
        }
        let mut gains = self.peer_gains.write().unwrap_or_else(|e| e.into_inner());
        gains.remove(&from);
        if let Some(chosen) = gains.get(&to) {
            gain.set_volume(chosen.volume());
            gain.set_pan(chosen.pan());
        }
        gains.insert(to, gain);
        let mut buffers = self.peer_buffers.write().unwrap_or_else(|e| e.into_inner());
        if let Some(buffer) = buffers.remove(&from) {
            buffers.insert(to, buffer);
        }
    }

    /// The links of the running session, in the order they were opened
    pub fn link_reports(&self) -> Vec<(Uuid, Arc<LinkReport>)> {
        self.links
            .read()
            .map(|links| links.clone())
            .unwrap_or_default()
    }

    /// The links that ended during this session, in the order they ended
    pub fn ended_reports(&self) -> Vec<(Uuid, Arc<LinkReport>)> {
        self.ended
            .read()
            .map(|links| links.clone())
            .unwrap_or_default()
    }

    pub(crate) fn link_ended(&self, peer: Uuid, report: Arc<LinkReport>) {
        if let Ok(mut ended) = self.ended.write() {
            ended.push((peer, report));
            let excess = ended.len().saturating_sub(KEPT_ENDED_LINKS);
            ended.drain(..excess);
        }
    }

    /// What went wrong with the audio of the links that ended, then of the running ones
    pub fn flight_records(&self) -> Vec<(Uuid, Arc<FlightRecorder>)> {
        let mut reports = self.ended_reports();
        for (peer, report) in self.link_reports() {
            if !reports.iter().any(|(_, seen)| Arc::ptr_eq(seen, &report)) {
                reports.push((peer, report));
            }
        }
        reports
            .into_iter()
            .filter_map(|(peer, report)| Some((peer, report.flight.get()?.clone())))
            .collect()
    }

    /// The room knows this app by `id`, under the key `identity` (it entered, or entered again
    /// as someone new): every link goes on to tell its far end so
    pub fn set_own_id(&self, id: Uuid, identity: LinkIdentity) {
        if let Ok(mut own) = self.own_id.write() {
            *own = Some((id, identity));
        }
    }

    /// The id the room knows this app by and the key it entered with, once it has entered
    pub fn own_id(&self) -> Option<(Uuid, LinkIdentity)> {
        self.own_id.read().ok().and_then(|own| own.clone())
    }

    /// For each link, by the participant it goes to, what their app claimed over the link about
    /// the id the room knows them by now. Links whose far end has not claimed are left out.
    pub fn link_claims(&self) -> Vec<(Uuid, LinkClaim)> {
        self.link_reports()
            .into_iter()
            .filter_map(|(peer, report)| {
                let claim = report
                    .peer_claim
                    .read()
                    .ok()
                    .and_then(|claim| claim.clone())?;
                Some((peer, claim))
            })
            .collect()
    }

    /// The addresses STUN saw the audio socket at, asked again while a link heard nothing, that
    /// are not among `told` (the ones the room was told)
    pub fn untold_mappings(&self, told: &[SocketAddr]) -> Vec<SocketAddr> {
        let seen = self
            .seen_mappings
            .read()
            .map(|seen| seen.clone())
            .unwrap_or_default();
        crate::network::untold(told, &seen)
    }

    /// How the audio link to each participant is doing, in the order the links were opened.
    pub fn link_healths(&self) -> Vec<(Uuid, LinkHealth)> {
        self.link_reports()
            .into_iter()
            .map(|(peer, report)| (peer, report.health()))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FlightRecorder;

    #[test]
    fn a_participant_is_known_by_a_new_id_the_report_the_flights_and_the_fader_follow_the_id() {
        let shared = Shared::new();
        let (from, to, other) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
        let report = Arc::new(LinkReport::default());
        let other_report = Arc::new(LinkReport::default());
        shared
            .links
            .write()
            .unwrap()
            .extend([(from, report.clone()), (other, other_report.clone())]);
        let flight = FlightRecorder::new();
        report.flight.set(flight.clone()).ok().unwrap();
        let fader = shared.gain_of(from);
        fader.set_volume(150);
        fader.set_pan(-30);
        shared.gain_of(other);
        let buffer = shared.buffer_of(from);
        buffer.set_own(crate::audio::OwnBuffer::Fixed { ms10: 200 });

        shared.rename_peer(from, to, fader.clone());

        let links = shared.link_reports();
        assert_eq!(links.len(), 2, "no link is added or lost");
        assert_eq!(links[0].0, to, "the link keeps its place in the order");
        assert!(Arc::ptr_eq(&links[0].1, &report), "and its report");
        assert_eq!(links[1].0, other, "another link is left as it was");
        let records = shared.flight_records();
        assert_eq!(records[0].0, to);
        assert!(Arc::ptr_eq(&records[0].1, &flight));
        let gains = shared.peer_gains.read().unwrap();
        assert!(!gains.contains_key(&from), "the old id has no fader left");
        let moved = &gains[&to];
        assert_eq!((moved.volume(), moved.pan()), (150, -30));
        assert!(gains.contains_key(&other));
        let buffers = shared.peer_buffers.read().unwrap();
        assert!(
            !buffers.contains_key(&from),
            "the old id has no buffer left"
        );
        assert!(
            Arc::ptr_eq(&buffers[&to], &buffer),
            "the buffer is the one they had"
        );
    }

    fn report_with_a_flight() -> Arc<LinkReport> {
        let report = Arc::new(LinkReport::default());
        report.flight.set(FlightRecorder::new()).ok().unwrap();
        report
    }

    fn ids_of<T>(records: &[(Uuid, T)]) -> Vec<Uuid> {
        records.iter().map(|(peer, _)| *peer).collect()
    }

    #[test]
    fn many_participants_come_and_go_only_the_latest_ended_links_and_their_flights_are_kept() {
        let shared = Shared::new();
        let left: Vec<Uuid> = (0..KEPT_ENDED_LINKS * 3).map(|_| Uuid::new_v4()).collect();
        let stayed = Uuid::new_v4();
        shared
            .links
            .write()
            .unwrap()
            .push((stayed, report_with_a_flight()));
        for peer in &left {
            shared.link_ended(*peer, report_with_a_flight());
        }

        let latest = &left[left.len() - KEPT_ENDED_LINKS..];
        assert_eq!(ids_of(&shared.ended_reports()), latest);
        let mut with_flights = latest.to_vec();
        with_flights.push(stayed);
        assert_eq!(ids_of(&shared.flight_records()), with_flights);
    }

    #[test]
    fn a_link_that_is_both_ended_and_still_listed_has_its_flight_told_once() {
        let shared = Shared::new();
        let peer = Uuid::new_v4();
        let report = report_with_a_flight();
        shared.links.write().unwrap().push((peer, report.clone()));
        shared.link_ended(peer, report);

        assert_eq!(ids_of(&shared.flight_records()), [peer]);
    }

    #[test]
    fn a_link_that_was_declared_lost_without_ever_hearing_the_peer_still_counts_as_hearing_nothing()
    {
        let report = LinkReport::default();
        assert!(report.heard_nothing(), "before any statistics");
        for state in ["connecting", "connected", "reconnecting", "failed"] {
            report.set_state(state, None);
            *report.stats.write().unwrap() = Some(ConnectionStats::default());
            assert!(report.heard_nothing(), "{state} with no packet received");
        }
        *report.stats.write().unwrap() = Some(ConnectionStats {
            packets_received: 1,
            ..ConnectionStats::default()
        });
        assert!(!report.heard_nothing(), "once a packet has come in");
    }
}
