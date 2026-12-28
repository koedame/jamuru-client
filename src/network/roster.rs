//! Who is in the room and which of them an audio link goes to.
//!
//! This decides; it does no I/O. [`Roster`] is told what the room and the
//! links did and answers with what to do to the audio, and whoever drives the
//! audio - the app's `session`, the CLI - carries that out. Kept apart, and in
//! the core, so that both decide the same way and the rules about the audio -
//! who gets a link, what happens when someone leaves or goes silent - are
//! tested without a server or a sound card.

use std::net::SocketAddr;

use uuid::Uuid;

use super::encryption::LinkClaim;
use super::{
    audio_mismatch, AudioVersions, CandidateOrigins, ConnectionState, PeerInfo, MAX_PEERS_PER_ROOM,
};

/// How the audio link to one participant is doing, as far as deciding what to
/// do about it goes
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkHealth {
    /// Nothing has been heard from them yet: the link is being set up, or it
    /// is up on an address that has not answered
    Starting,
    /// Their packets arrive
    Heard,
    /// Their packets stopped arriving; the link is still trying
    Silent,
    /// The link gave up on them. It is taken up again if they are heard.
    Failed,
}

impl LinkHealth {
    /// The health of a link whose connection is in `state` and which has
    /// received `packets_received` packets so far. "Heard" is a packet
    /// arriving, not the connection coming up: it comes up on the first
    /// address even if nobody answers there.
    pub fn of(state: ConnectionState, packets_received: u64) -> Self {
        match state {
            ConnectionState::Failed => Self::Failed,
            ConnectionState::Reconnecting => Self::Silent,
            ConnectionState::Connected if packets_received > 0 => Self::Heard,
            _ => Self::Starting,
        }
    }
}

/// One thing to do to the audio, in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Audio {
    /// Bind the audio socket and tell the room where to send audio.
    ///
    /// Nothing can send this app audio until it does: the port is chosen when
    /// the socket is bound, and peers learn it only from this.
    Advertise,
    /// Start the audio session on the devices, with no link yet, if none
    /// runs. Done on entering the room, so the microphone is heard (the meter
    /// moves) while the participant is alone in it; the links are opened on
    /// the session that is there.
    Open,
    /// Open an audio link to `peer`, racing `candidates` (best first).
    Start {
        peer: Uuid,
        candidates: Vec<SocketAddr>,
        /// How each of those came to be published: what the link's address is said to rest on
        origins: CandidateOrigins,
        /// The key the server gave for `peer`, which its key exchange is checked against
        link_key: String,
    },
    /// Close the audio link to `peer`. The audio with the others goes on, on
    /// the address the room already has.
    End { peer: Uuid },
    /// The audio link to `from` goes on as the link to `to`: the room knows them under
    /// another id since they entered it again, and they are at the address the link is on.
    /// The audio does not stop.
    Relink { from: Uuid, to: Uuid },
    /// Leave the room and enter it again, as a new participant with a new
    /// audio address.
    ///
    /// For when a link gave up and nobody is heard: whatever broke the audio
    /// (an address that changed on either side, a path that is gone) is not
    /// something the two ends can tell each other, but a fresh entry tells
    /// the room the address to use.
    Rejoin,
}

/// How many links there are at most: one to each of the others in a full room.
const MAX_LINKS: usize = MAX_PEERS_PER_ROOM - 1;

/// How many times in a row the room is entered again because a link gave up,
/// before the roster leaves it be. A participant who is really gone would
/// otherwise have the app leaving and entering the room for as long as the
/// server lists them.
const MAX_REJOINS: u32 = 3;

/// How many times in a row a link that is not heard is started over because its peer published
/// other addresses, before the roster keeps the link it has. Each start probes the addresses
/// and, for a peer that answers the key exchange, guesses ports; a peer that published again
/// and again would otherwise have that go on for as long as it likes, and not only once as
/// the link would on its own. Five is what a peer that is not heard publishes at most in good
/// faith: the address STUN saw again up to four times while nothing is heard, and
/// the one the router opened. A link that gives up is dealt with by entering the room again
/// (see [`MAX_REJOINS`]), which starts the count over.
const MAX_RESTARTS: u32 = 5;

/// How many times a link that is heard again gets its count of [`MAX_RESTARTS`] started over:
/// a link is opened again at most `MAX_RESTARTS * (MAX_RESTART_RESETS + 1)` times for as long
/// as it goes on, however often it is heard in between. The address of a peer moves now and
/// then (a router starts over, the network is changed), which is what the starting over is for.
const MAX_RESTART_RESETS: u32 = 5;

/// The audio link to one participant.
#[derive(Debug)]
struct Link {
    peer: Uuid,
    /// Their name when the link was started
    name: String,
    /// The addresses the link was started with.
    started_with: Vec<SocketAddr>,
    health: LinkHealth,
    /// How many times the link was started over at other addresses since its count was last started over (see [`MAX_RESTART_RESETS`])
    restarts: u32,
    /// How many times `restarts` was started over because the link was heard. A peer that is
    /// heard and silent by turns would otherwise get the count started over for good.
    restart_resets: u32,
    /// The room no longer lists them (they left it, or entered it again as someone new) but
    /// their audio still arrives. The link is kept for as long as it is heard: it goes on as
    /// the link to whoever their far end says it is now, and ends when their audio stops.
    departed: bool,
    /// What the participant at the far end claimed, over the link, about the id the room knows
    /// them by. It came sealed with the link's keys, so it is from the end the link goes to, and
    /// it is signed with the key the room lists for that id, so it is from that participant.
    claimed: Option<LinkClaim>,
}

impl Link {
    /// Whether `peer` is who this link goes to under another id: of the same name, at the
    /// addresses the link was started with
    fn is_at(&self, peer: &PeerInfo) -> bool {
        let candidates = peer.get_sorted_candidates();
        !candidates.is_empty() && peer.name == self.name && candidates == self.started_with
    }

    /// Whether the far end of this link claimed to be `peer`, with a signature by the key the
    /// room lists for `peer`, and `peer` is at the place and under the name the link was started
    /// with. A name and addresses alone are not enough: the room hands both to everyone, so they
    /// say nothing of who is at the far end of the link. Nor is the id alone: it is listed for
    /// everyone too, while the key's private half is only its participant's.
    fn is_said_to_be(&self, peer: &PeerInfo) -> bool {
        self.claimed
            .as_ref()
            .is_some_and(|claim| claim.id() == peer.id && claim.is_signed_by(&peer.link_key))
            && self.is_at(peer)
    }
}

/// The other participants in the room, and whom there is an audio link to.
#[derive(Debug, Default)]
pub struct Roster {
    peers: Vec<PeerInfo>,
    /// The links that run (or are being started), in the order they were
    /// opened: one to each participant who has published an address, as far
    /// as there is room.
    links: Vec<Link>,
    /// The ids this app has had in the room. A connection the server has not
    /// noticed is gone keeps its entry in the room after the app comes back as
    /// someone new, so the room lists the app as one of its own peers.
    own_ids: Vec<Uuid>,
    /// How many times the room was entered again because a link gave up, since
    /// anyone was last heard.
    rejoins: u32,
    /// Set from asking to enter the room again until it is entered, so that
    /// the links that give up meanwhile do not ask again.
    rejoining: bool,
}

impl Roster {
    pub fn peers(&self) -> &[PeerInfo] {
        &self.peers
    }

    /// The participants there is an audio link to, in the order the links
    /// were opened.
    pub fn linked(&self) -> Vec<Uuid> {
        self.links
            .iter()
            .filter(|link| !link.departed)
            .map(|link| link.peer)
            .collect()
    }

    /// The participants the room no longer lists but whose audio still arrives, with the name
    /// they had: the person can still hear them, so the screen keeps them where it can be
    /// turned down.
    pub fn departed(&self) -> Vec<(Uuid, String)> {
        self.links
            .iter()
            .filter(|link| link.departed)
            .map(|link| (link.peer, link.name.clone()))
            .collect()
    }

    /// This app, as `own`, is in a room with `peers` (it just created, joined
    /// or rejoined it). Whichever side comes second finds the other's address
    /// already there; whichever comes first learns it from [`Roster::updated`].
    ///
    /// Entries of this app's earlier ids are not peers: sending audio to one
    /// is sending it to an address nothing listens on.
    pub fn entered(&mut self, own: Uuid, peers: Vec<PeerInfo>) -> Vec<Audio> {
        self.entered_again(own, peers, &[])
    }

    /// [`Roster::entered`], for entering the room again after the connection to the server was
    /// lost while the audio went on. `healths` is how each audio link is doing now (none when no
    /// audio session runs).
    ///
    /// The server gives whoever enters a new id, so the room may list the participants an audio
    /// link goes to under other ids. A link whose audio is heard goes on, for the participant
    /// with its id, or else the one its far end said (see [`Roster::claimed`]) it now is, if
    /// that one has its name and is at the addresses it is on; it is kept for them if they are
    /// not listed yet (see [`Roster::updated`]). A participant who only has the name and
    /// the addresses is a new one. A
    /// link that is not heard is ended and opened again, as is every link when no audio runs.
    pub fn entered_again(
        &mut self,
        own: Uuid,
        peers: Vec<PeerInfo>,
        healths: &[(Uuid, LinkHealth)],
    ) -> Vec<Audio> {
        let kept = std::mem::take(&mut self.links);
        self.rejoining = false;
        if !self.own_ids.contains(&own) {
            self.own_ids.push(own);
        }
        self.peers = peers
            .into_iter()
            .filter(|p| !self.own_ids.contains(&p.id))
            .collect();

        let kept_ids: Vec<Uuid> = kept.iter().map(|link| link.peer).collect();
        let mut ended = Vec::new();
        let mut relinked = Vec::new();
        for mut link in kept {
            // What the audio session does not have is not there to carry on
            let Some((_, health)) = healths.iter().find(|(peer, _)| *peer == link.peer) else {
                continue;
            };
            link.health = *health;
            if link.health != LinkHealth::Heard {
                ended.push(Audio::End { peer: link.peer });
                continue;
            }
            let now = self.peers.iter().find(|p| p.id == link.peer).or_else(|| {
                self.peers.iter().find(|p| {
                    !kept_ids.contains(&p.id)
                        && !self.links.iter().any(|other| other.peer == p.id)
                        && link.is_said_to_be(p)
                })
            });
            match now.map(|p| p.id) {
                Some(id) => {
                    if id != link.peer {
                        relinked.push(Audio::Relink {
                            from: link.peer,
                            to: id,
                        });
                        link.peer = id;
                    }
                    link.departed = false;
                }
                None => link.departed = true,
            }
            self.links.push(link);
        }

        let mut audio = vec![Audio::Advertise, Audio::Open];
        audio.extend(ended);
        audio.extend(relinked);
        audio.extend(self.end_incompatible());
        audio.extend(self.open_links());
        audio
    }

    /// A peer joined. It has published no address yet.
    pub fn joined(&mut self, peer: PeerInfo) {
        if !self.peers.iter().any(|p| p.id == peer.id) {
            self.peers.push(peer);
        }
    }

    /// A peer published (or changed) its audio address. This is what lets
    /// whichever side entered first open its link: at that time the other
    /// had no address yet.
    ///
    /// A link to them that is not hearing them is opened again at what they
    /// published, if that is something else than it was started with: they
    /// are somewhere this app was not looking. A link whose far end said it is them goes on
    /// as the link to them (see [`Roster::claimed`]); otherwise they are linked to afresh.
    pub fn updated(&mut self, peer: PeerInfo) -> Vec<Audio> {
        let id = peer.id;
        match self.peers.iter_mut().find(|p| p.id == id) {
            Some(known) => *known = peer,
            None => return Vec::new(),
        }
        if self.links.iter().any(|link| link.peer == id) {
            let ended = self.end_incompatible();
            return if ended.is_empty() {
                self.follow(id)
            } else {
                ended
            };
        }
        let mut audio = self.carry_over();
        audio.extend(self.open_links());
        audio
    }

    /// The far end of the link to `link` says the room knows them as `id` now (the server gives
    /// whoever enters a new id). Said over the link itself, so it is theirs to say; the link goes
    /// on as the link to `id` once the room lists someone of that name at the addresses the
    /// link was started with, which may be already.
    pub fn claimed(&mut self, link: Uuid, claim: LinkClaim) -> Vec<Audio> {
        if let Some(link) = self.links.iter_mut().find(|l| l.peer == link) {
            link.claimed = Some(claim);
        }
        self.carry_over()
    }

    /// Moves the links to the ids their far ends said they have, where the room lists them so.
    ///
    /// The entry the link had is stale by then. A link already opened to the new id, because the
    /// room listed them before they said so, is given up if it is not heard yet, or else is the
    /// one that stays.
    fn carry_over(&mut self) -> Vec<Audio> {
        let moves: Vec<(Uuid, Uuid)> = self
            .links
            .iter()
            .filter_map(|link| {
                let to = link
                    .claimed
                    .as_ref()
                    .map(LinkClaim::id)
                    .filter(|to| *to != link.peer)?;
                self.peers
                    .iter()
                    .any(|p| p.id == to && link.is_said_to_be(p))
                    .then_some((link.peer, to))
            })
            .collect();
        let mut audio = Vec::new();
        let mut taken = Vec::new();
        for (from, to) in moves {
            if taken.contains(&to) {
                continue;
            }
            taken.push(to);
            self.peers.retain(|p| p.id != from);
            if let Some(opened) = self.links.iter().position(|link| link.peer == to) {
                if self.links[opened].health == LinkHealth::Heard {
                    self.links.retain(|link| link.peer != from);
                    audio.push(Audio::End { peer: from });
                    continue;
                }
                self.links.remove(opened);
                audio.push(Audio::End { peer: to });
            }
            if let Some(link) = self.links.iter_mut().find(|link| link.peer == from) {
                link.peer = to;
                link.departed = false;
                audio.push(Audio::Relink { from, to });
            }
        }
        audio.extend(self.end_incompatible());
        audio
    }

    fn is_incompatible(peer: &PeerInfo) -> bool {
        audio_mismatch(AudioVersions::OURS, peer.audio).is_some()
    }

    fn end_incompatible(&mut self) -> Vec<Audio> {
        let ended: Vec<Uuid> = self
            .peers
            .iter()
            .filter(|peer| Self::is_incompatible(peer))
            .map(|peer| peer.id)
            .filter(|id| self.links.iter().any(|link| link.peer == *id))
            .collect();
        self.links.retain(|link| !ended.contains(&link.peer));
        ended.into_iter().map(|peer| Audio::End { peer }).collect()
    }

    /// How the link to `peer` is doing now. Something is done about it only
    /// when that changed.
    ///
    /// A link that went silent or gave up is opened again where its peer has
    /// since published other addresses. Failing that, when a link gave up and
    /// nobody at all is heard, the room is entered again - as long as someone
    /// is heard the trouble is with the one link, and entering again would
    /// cut the audio that works.
    pub fn link_is(&mut self, peer: Uuid, health: LinkHealth) -> Vec<Audio> {
        let Some(link) = self.links.iter_mut().find(|link| link.peer == peer) else {
            return Vec::new();
        };
        if link.health == health {
            return Vec::new();
        }
        link.health = health;
        if link.departed {
            // Nobody in the room is on the other end: kept for as long as it is heard
            return match health {
                LinkHealth::Silent | LinkHealth::Failed => self.end_link(peer),
                LinkHealth::Starting | LinkHealth::Heard => Vec::new(),
            };
        }
        match health {
            LinkHealth::Starting => Vec::new(),
            LinkHealth::Heard => {
                if link.restart_resets < MAX_RESTART_RESETS {
                    link.restart_resets += 1;
                    link.restarts = 0;
                }
                self.rejoins = 0;
                Vec::new()
            }
            LinkHealth::Silent => self.follow(peer),
            LinkHealth::Failed => {
                let followed = self.follow(peer);
                if followed.is_empty() {
                    self.recover()
                } else {
                    followed
                }
            }
        }
    }

    /// A peer left. Their link goes on while their audio is heard: the server says someone
    /// left when it loses their connection, which says nothing of the audio, that goes
    /// between the two apps directly. Without that the link ends, and whoever had no link for
    /// want of room gets one. When that was the last link the audio session goes on with none,
    /// on the address the room has, so the microphone is still heard and whoever joins next
    /// finds the audio where it was.
    pub fn left(&mut self, peer_id: Uuid) -> Vec<Audio> {
        self.peers.retain(|p| p.id != peer_id);
        let Some(link) = self.links.iter_mut().find(|link| link.peer == peer_id) else {
            return Vec::new();
        };
        if link.health == LinkHealth::Heard {
            link.departed = true;
            return Vec::new();
        }
        self.end_link(peer_id)
    }

    /// Ends the link to `peer`, and opens the links whoever had none for want of room gets.
    fn end_link(&mut self, peer: Uuid) -> Vec<Audio> {
        self.links.retain(|link| link.peer != peer);
        let mut audio = vec![Audio::End { peer }];
        let opened = self.open_links();
        if opened.is_empty() {
            // Whoever is left may be someone the link gave up on
            audio.extend(self.recover());
        }
        audio.extend(opened);
        audio
    }

    /// The link to `peer` could not be started. The next thing that happens
    /// in the room tries again, rather than leaving them unheard for good.
    pub fn start_failed(&mut self, peer: Uuid) {
        self.links.retain(|link| link.peer != peer);
    }

    /// The audio session ended without the room changing (the connection to
    /// the server was lost, or the session could not go on).
    pub fn audio_ended(&mut self) {
        self.links.clear();
    }

    /// The audio session was ended to start over (new settings) while the room stays as it is.
    /// The links are gone with it; the others' addresses are still the ones they published, so
    /// they are linked again once this app has told the room its new address.
    pub fn audio_restarting(&mut self) -> Vec<Audio> {
        self.links.clear();
        self.rejoining = false;
        let mut audio = vec![Audio::Advertise, Audio::Open];
        audio.extend(self.open_links());
        audio
    }

    /// The room is gone.
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Opens a link to everyone who has published an address and has none,
    /// as far as there is room.
    fn open_links(&mut self) -> Vec<Audio> {
        let mut audio = Vec::new();
        for peer in &self.peers {
            if self.links.len() >= MAX_LINKS {
                break;
            }
            if self.links.iter().any(|link| link.peer == peer.id) {
                continue;
            }
            if Self::is_incompatible(peer) {
                continue;
            }
            let candidates = peer.get_sorted_candidates();
            if candidates.is_empty() {
                continue;
            }
            self.links.push(Link {
                peer: peer.id,
                name: peer.name.clone(),
                started_with: candidates.clone(),
                health: LinkHealth::Starting,
                restarts: 0,
                restart_resets: 0,
                departed: false,
                claimed: None,
            });
            audio.push(Audio::Start {
                peer: peer.id,
                candidates,
                origins: peer.candidate_origins(),
                link_key: peer.link_key.clone(),
            });
        }
        audio
    }

    /// Opens the link to `peer` again at the addresses they have published,
    /// when it is not hearing them and those are not the ones it was started
    /// with, up to [`MAX_RESTARTS`] times until they are heard. The address
    /// this app advertised is kept, so they find it where they already look.
    fn follow(&mut self, peer: Uuid) -> Vec<Audio> {
        let Some(info) = self.peers.iter().find(|p| p.id == peer) else {
            return Vec::new();
        };
        let candidates = info.get_sorted_candidates();
        let Some(link) = self.links.iter_mut().find(|link| link.peer == peer) else {
            return Vec::new();
        };
        if link.health == LinkHealth::Heard
            || candidates.is_empty()
            || candidates == link.started_with
            || link.restarts >= MAX_RESTARTS
        {
            return Vec::new();
        }
        link.restarts += 1;
        link.started_with = candidates.clone();
        link.health = LinkHealth::Starting;
        vec![
            Audio::End { peer },
            Audio::Start {
                peer,
                candidates,
                origins: info.candidate_origins(),
                link_key: info.link_key.clone(),
            },
        ]
    }

    /// Enters the room again when a link gave up and nobody is heard, a few
    /// times at most until someone is.
    fn recover(&mut self) -> Vec<Audio> {
        let gave_up = |link: &Link| link.health == LinkHealth::Failed;
        let heard = |link: &Link| link.health == LinkHealth::Heard;
        if self.rejoining
            || self.rejoins >= MAX_REJOINS
            || !self.links.iter().any(gave_up)
            || self.links.iter().any(heard)
        {
            return Vec::new();
        }
        self.rejoins += 1;
        self.rejoining = true;
        vec![Audio::Rejoin]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::network::{AddressCandidate, CandidateOrigin, LinkIdentity};

    fn me() -> Uuid {
        Uuid::from_u128(1)
    }

    fn id(id: u128) -> Uuid {
        Uuid::from_u128(id)
    }

    /// The key the room lists for the participant `id`
    fn key(id: u128) -> String {
        LinkIdentity::from_seed(id as u8).public_key()
    }

    /// What the far end of a link claims when it is the participant `id`: signed by `id`'s key
    fn says(id: u128) -> LinkClaim {
        LinkClaim::made_by(&LinkIdentity::from_seed(id as u8), Uuid::from_u128(id))
    }

    fn peer(id: u128, addr: Option<&str>) -> PeerInfo {
        named(id, &format!("peer-{id}"), addr)
    }

    fn named(id: u128, name: &str, addr: Option<&str>) -> PeerInfo {
        PeerInfo {
            id: Uuid::from_u128(id),
            name: name.to_string(),
            candidates: addr
                .map(|a| vec![AddressCandidate::host(a.parse().unwrap())])
                .unwrap_or_default(),
            joined_at: 0,
            features: vec![],
            link_key: key(id),
            audio: None,
        }
    }

    fn start(id: u128, addr: &str) -> Audio {
        Audio::Start {
            peer: Uuid::from_u128(id),
            candidates: vec![addr.parse().unwrap()],
            origins: vec![(addr.parse().unwrap(), CandidateOrigin::Host)],
            link_key: key(id),
        }
    }

    fn end(id: u128) -> Audio {
        Audio::End {
            peer: Uuid::from_u128(id),
        }
    }

    /// A room this app entered where `ids` have each published an address and
    /// are heard
    fn hearing(ids: &[u128]) -> Roster {
        let mut roster = Roster::default();
        roster.entered(
            me(),
            ids.iter()
                .map(|id| peer(*id, Some(&format!("192.0.2.{id}:5000"))))
                .collect(),
        );
        for peer in ids {
            assert_eq!(roster.link_is(id(*peer), LinkHealth::Heard), vec![]);
        }
        roster
    }

    /// A room this app entered where `ids` have each published an address, and nothing has
    /// been heard of them yet
    fn linked_to(ids: &[u128]) -> Roster {
        let mut roster = Roster::default();
        roster.entered(
            me(),
            ids.iter()
                .map(|id| peer(*id, Some(&format!("192.0.2.{id}:5000"))))
                .collect(),
        );
        roster
    }

    /// "Heard" is a packet arriving, not the connection coming up: it comes up on the first
    /// address even when nobody answers there, and counting that as heard would stop the
    /// roster from ever trying another address.
    #[test]
    fn a_connection_is_up_but_nothing_arrived_is_starting_and_is_heard_once_something_does() {
        assert_eq!(
            LinkHealth::of(ConnectionState::Connected, 0),
            LinkHealth::Starting
        );
        assert_eq!(
            LinkHealth::of(ConnectionState::Connected, 1),
            LinkHealth::Heard
        );
    }

    #[test]
    fn a_connection_is_setting_up_reconnecting_or_failed_has_the_health_the_roster_acts_on() {
        for setting_up in [
            ConnectionState::Disconnected,
            ConnectionState::Connecting,
            ConnectionState::GatheringCandidates,
            ConnectionState::CheckingConnectivity,
        ] {
            assert_eq!(LinkHealth::of(setting_up, 0), LinkHealth::Starting);
        }
        assert_eq!(
            LinkHealth::of(ConnectionState::Reconnecting, 100),
            LinkHealth::Silent
        );
        assert_eq!(
            LinkHealth::of(ConnectionState::Failed, 100),
            LinkHealth::Failed
        );
    }

    #[test]
    fn a_peer_in_the_room_has_already_published_an_address_when_entering_advertises_ours_and_starts_with_them(
    ) {
        let mut roster = Roster::default();

        let audio = roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(2, "192.0.2.2:5000")]
        );
        assert_eq!(roster.linked(), vec![id(2)]);
    }

    /// The bug this guards: the third to enter a room of two was linked to one
    /// of them only, who was already linked to the other, so the third heard
    /// no one and no one heard the third.
    #[test]
    fn two_peers_have_published_when_entering_opens_a_link_to_each() {
        let mut roster = Roster::default();

        let audio = roster.entered(
            me(),
            vec![
                peer(2, Some("192.0.2.2:5000")),
                peer(3, Some("192.0.2.3:6000")),
            ],
        );

        assert_eq!(
            audio,
            vec![
                Audio::Advertise,
                Audio::Open,
                start(2, "192.0.2.2:5000"),
                start(3, "192.0.2.3:6000")
            ]
        );
        assert_eq!(roster.linked(), vec![id(2), id(3)]);
    }

    #[test]
    fn nobody_has_published_an_address_when_entering_advertises_ours_and_opens_the_audio_alone() {
        let mut roster = Roster::default();

        let audio = roster.entered(me(), vec![peer(2, None)]);

        assert_eq!(audio, vec![Audio::Advertise, Audio::Open]);
        assert_eq!(roster.linked(), Vec::<Uuid>::new());
    }

    #[test]
    fn a_peer_publishes_after_we_entered_starts_the_audio_with_them() {
        let mut roster = Roster::default();
        roster.entered(me(), vec![]);
        roster.joined(peer(2, None));

        let audio = roster.updated(peer(2, Some("192.0.2.2:5000")));

        assert_eq!(audio, vec![start(2, "192.0.2.2:5000")]);
        assert_eq!(roster.peers()[0].candidates.len(), 1);
    }

    /// The bug this guards: with the audio "already with someone", a second
    /// participant who published an address was given no link, and was heard
    /// by no one.
    #[test]
    fn there_is_a_link_to_someone_when_another_peer_publishes_opens_a_second_link_and_keeps_the_first(
    ) {
        let mut roster = hearing(&[2]);
        roster.joined(peer(3, None));

        let audio = roster.updated(peer(3, Some("192.0.2.3:6000")));

        assert_eq!(audio, vec![start(3, "192.0.2.3:6000")]);
        assert_eq!(roster.linked(), vec![id(2), id(3)]);
    }

    #[test]
    fn a_peer_we_never_heard_join_publishes_does_not_add_them_to_the_room() {
        let mut roster = Roster::default();
        roster.entered(me(), vec![]);

        let audio = roster.updated(peer(9, Some("192.0.2.9:5000")));

        assert_eq!(audio, vec![]);
        assert!(roster.peers().is_empty());
    }

    #[test]
    fn a_peer_joins_twice_lists_them_once() {
        let mut roster = Roster::default();
        roster.entered(me(), vec![]);

        roster.joined(peer(2, None));
        roster.joined(peer(2, None));

        assert_eq!(roster.peers().len(), 1);
    }

    #[test]
    fn fifteen_others_are_in_a_full_room_opens_a_link_to_each_of_them() {
        let mut roster = Roster::default();
        let others: Vec<PeerInfo> = (2..=16)
            .map(|n| peer(n, Some(&format!("192.0.2.{n}:5000"))))
            .collect();

        let audio = roster.entered(me(), others);

        assert_eq!(audio.len(), 2 + 15);
        assert_eq!(roster.linked().len(), 15);
    }

    /// The room can list more than fifteen others for a while: entries of
    /// connections the server has not yet found dead are not counted against
    /// its sixteen. The session has fifteen places.
    #[test]
    fn more_than_fifteen_others_are_listed_links_the_first_fifteen_and_the_next_when_one_of_them_leaves(
    ) {
        let mut roster = Roster::default();
        let others: Vec<PeerInfo> = (2..=17)
            .map(|n| peer(n, Some(&format!("192.0.2.{n}:5000"))))
            .collect();
        roster.entered(me(), others);
        assert!(!roster.linked().contains(&id(17)));

        let audio = roster.left(id(5));

        assert_eq!(audio, vec![end(5), start(17, "192.0.2.17:5000")]);
        assert_eq!(roster.linked().len(), 15);
    }

    /// The microphone is heard in a room with no one else in it, so the audio
    /// session does not end with the last link: the meter keeps moving, and
    /// whoever joins next gets a link on the session that is there.
    #[test]
    fn the_only_peer_there_is_a_link_to_leaves_and_is_not_heard_ends_the_link_and_keeps_the_audio_session(
    ) {
        let mut roster = linked_to(&[2]);

        let audio = roster.left(id(2));

        assert_eq!(audio, vec![end(2)]);
        assert_eq!(roster.linked(), Vec::<Uuid>::new());
    }

    #[test]
    fn a_peer_publishes_after_the_only_one_linked_left_starts_the_audio_with_the_new_peer() {
        let mut roster = hearing(&[2]);
        roster.left(id(2));
        roster.joined(peer(3, None));

        let audio = roster.updated(peer(3, Some("192.0.2.3:6000")));

        assert_eq!(audio, vec![start(3, "192.0.2.3:6000")]);
    }

    /// The others go on hearing each other, on the address the room has: the
    /// socket they send to is the one the link that ended used too.
    #[test]
    fn one_of_two_linked_peers_leaves_and_is_not_heard_ends_the_link_to_them_and_touches_nothing_else(
    ) {
        let mut roster = linked_to(&[2, 3]);

        let audio = roster.left(id(2));

        assert_eq!(audio, vec![end(2)]);
        assert_eq!(roster.linked(), vec![id(3)]);
    }

    #[test]
    fn a_peer_there_is_no_link_to_leaves_does_not_touch_the_audio() {
        let mut roster = hearing(&[2]);
        roster.joined(peer(3, None));

        let audio = roster.left(id(3));

        assert_eq!(audio, vec![]);
        assert_eq!(roster.linked(), vec![id(2)]);
        assert_eq!(roster.peers().len(), 1);
    }

    #[test]
    fn starting_a_link_failed_lets_the_next_update_try_again() {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);

        roster.start_failed(id(2));
        let audio = roster.updated(peer(2, Some("192.0.2.2:5000")));

        assert_eq!(audio, vec![start(2, "192.0.2.2:5000")]);
    }

    #[test]
    fn the_audio_session_ended_on_its_own_lets_the_next_update_open_every_link_again() {
        let mut roster = hearing(&[2, 3]);

        roster.audio_ended();
        let audio = roster.updated(peer(3, Some("192.0.2.3:5000")));

        assert_eq!(
            audio,
            vec![start(2, "192.0.2.2:5000"), start(3, "192.0.2.3:5000")]
        );
    }

    #[test]
    fn the_audio_restarts_in_the_same_room_tells_the_new_address_and_links_everyone_again() {
        let mut roster = hearing(&[2, 3]);

        let audio = roster.audio_restarting();

        assert_eq!(
            audio,
            vec![
                Audio::Advertise,
                Audio::Open,
                start(2, "192.0.2.2:5000"),
                start(3, "192.0.2.3:5000")
            ]
        );
        assert_eq!(roster.linked(), vec![id(2), id(3)]);
    }

    #[test]
    fn entering_a_room_again_forgets_whom_there_were_links_to() {
        let mut roster = hearing(&[2]);

        let audio = roster.entered(me(), vec![peer(3, Some("192.0.2.3:6000"))]);

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(3, "192.0.2.3:6000")]
        );
        assert_eq!(roster.linked(), vec![id(3)]);
    }

    /// The bug this guards: the app came back to its room as a new peer while
    /// the server still listed its old entry, and started its audio with that
    /// entry - an address nothing listens on - instead of with the other peer.
    #[test]
    fn the_room_still_lists_our_own_old_entry_when_entering_again_starts_the_audio_with_the_other_peer(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![]);

        let audio = roster.entered(
            Uuid::from_u128(11),
            vec![
                named(1, "Aki", Some("192.0.2.1:5000")),
                named(2, "Ben", Some("192.0.2.2:5000")),
            ],
        );

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(2, "192.0.2.2:5000")]
        );
        assert_eq!(roster.peers().len(), 1);
        assert_eq!(roster.peers()[0].id, Uuid::from_u128(2));
    }

    #[test]
    fn the_room_still_lists_every_old_entry_of_ours_when_entering_a_third_time_lists_none_of_them()
    {
        let mut roster = Roster::default();
        roster.entered(me(), vec![]);
        roster.entered(Uuid::from_u128(11), vec![peer(1, Some("192.0.2.1:5000"))]);

        roster.entered(
            Uuid::from_u128(12),
            vec![
                peer(1, Some("192.0.2.1:5000")),
                peer(11, Some("192.0.2.11:5000")),
                peer(2, None),
            ],
        );

        let ids: Vec<_> = roster.peers().iter().map(|p| p.id).collect();
        assert_eq!(ids, vec![Uuid::from_u128(2)]);
    }

    #[test]
    fn the_room_is_left_and_another_entered_lists_a_peer_that_has_an_id_we_once_had() {
        let mut roster = Roster::default();
        roster.entered(me(), vec![]);
        roster.clear();

        roster.entered(Uuid::from_u128(7), vec![peer(1, None)]);

        assert_eq!(roster.peers().len(), 1);
    }

    /// The bug this guards: the other side of a rejoin kept sending audio to
    /// the old entry of the peer that came back, for ever, because the audio
    /// was "already with someone" and the server had not removed the entry.
    #[test]
    fn a_peer_comes_back_under_a_new_id_gets_a_link_at_once_and_ours_to_the_old_entry_is_left_to_the_room(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.joined(named(12, "Ben", None));

        let audio = roster.updated(named(12, "Ben", Some("192.0.2.2:6000")));

        assert_eq!(audio, vec![start(12, "192.0.2.2:6000")]);
        assert_eq!(roster.link_is(id(2), LinkHealth::Silent), vec![]);
        assert_eq!(roster.left(id(2)), vec![end(2)]);
        assert_eq!(roster.linked(), vec![id(12)]);
    }

    #[test]
    fn a_peer_publishes_other_addresses_while_the_link_to_them_is_silent_opens_it_again_there() {
        let mut roster = hearing(&[2, 3]);
        roster.link_is(id(2), LinkHealth::Silent);

        let audio = roster.updated(peer(2, Some("192.0.2.2:7000")));

        assert_eq!(audio, vec![end(2), start(2, "192.0.2.2:7000")]);
        assert_eq!(roster.linked(), vec![id(2), id(3)]);
    }

    #[test]
    fn a_peer_published_other_addresses_before_the_link_to_them_went_silent_opens_it_again_there_when_it_does(
    ) {
        let mut roster = hearing(&[2]);
        assert_eq!(roster.updated(peer(2, Some("192.0.2.2:7000"))), vec![]);

        let audio = roster.link_is(id(2), LinkHealth::Silent);

        assert_eq!(audio, vec![end(2), start(2, "192.0.2.2:7000")]);
    }

    /// A link that was started at an address nothing answers on has not heard
    /// its peer, so it need not wait to go silent to follow them.
    #[test]
    fn a_peer_publishes_other_addresses_before_the_link_to_them_has_heard_them_opens_it_again_there(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);

        let audio = roster.updated(peer(2, Some("192.0.2.2:7000")));

        assert_eq!(audio, vec![end(2), start(2, "192.0.2.2:7000")]);
    }

    /// The addresses of a peer, other every time: `n` of them in turn
    fn at_round(n: u32) -> PeerInfo {
        peer(2, Some(&format!("192.0.2.2:{}", 7000 + n % 2 * 1000)))
    }

    #[test]
    fn a_peer_not_heard_publishes_other_addresses_again_and_again_has_the_link_opened_again_only_a_few_times(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);

        let opened_again = (0..100)
            .filter(|round| !roster.updated(at_round(*round)).is_empty())
            .count();

        assert_eq!(opened_again, usize::try_from(MAX_RESTARTS).unwrap());
        assert_eq!(roster.linked(), vec![id(2)]);
    }

    #[test]
    fn a_peer_heard_and_then_silent_again_and_again_has_the_link_opened_again_only_a_bounded_number_of_times(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);

        let mut opened_again = 0;
        for round in 0..100 {
            if !roster.updated(at_round(round)).is_empty() {
                opened_again += 1;
            }
            roster.link_is(id(2), LinkHealth::Heard);
            if !roster.link_is(id(2), LinkHealth::Silent).is_empty() {
                opened_again += 1;
            }
        }

        assert!(
            opened_again <= usize::try_from(MAX_RESTARTS * (MAX_RESTART_RESETS + 1)).unwrap(),
            "opened again {opened_again} times"
        );
        assert_eq!(roster.linked(), vec![id(2)]);
    }

    #[test]
    fn a_link_that_is_heard_again_after_the_peer_moved_gets_its_count_started_over_a_few_times() {
        let mut roster = hearing(&[2]);

        for round in 0..MAX_RESTART_RESETS {
            roster.link_is(id(2), LinkHealth::Silent);
            assert!(
                !roster.updated(at_round(round)).is_empty(),
                "round {round}: the link is opened again"
            );
            roster.link_is(id(2), LinkHealth::Heard);
        }
    }

    #[test]
    fn a_peer_not_heard_publishes_the_addresses_the_stun_server_saw_as_often_as_it_asks_has_the_link_opened_again_each_time(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);

        // One address first, then one more each time the peer asked again
        for asked in 1..=4 {
            let candidates: Vec<String> = (0..=asked)
                .map(|i| format!("192.0.2.2:{}", 5000 + i))
                .collect();
            let mut info = peer(2, None);
            info.candidates = candidates
                .iter()
                .map(|a| crate::network::AddressCandidate::host(a.parse().unwrap()))
                .collect();
            let audio = roster.updated(info);
            assert_eq!(audio.len(), 2, "round {asked}: {audio:?}");
        }
    }

    #[test]
    fn a_link_is_heard_after_it_was_opened_again_to_its_limit_can_be_opened_again_when_it_goes_silent(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);
        for round in 0..100 {
            roster.updated(at_round(round));
        }
        assert_eq!(roster.updated(at_round(1001)), vec![]);

        assert_eq!(roster.link_is(id(2), LinkHealth::Heard), vec![]);
        let silent = roster.link_is(id(2), LinkHealth::Silent);

        assert_eq!(silent, vec![end(2), start(2, "192.0.2.2:8000")]);
    }

    #[test]
    fn a_link_opened_again_to_its_limit_gives_up_and_the_room_is_entered_again_opens_a_new_link_that_follows_again(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![peer(2, Some("192.0.2.2:5000"))]);
        for round in 0..100 {
            roster.updated(at_round(round));
        }

        assert_eq!(
            roster.link_is(id(2), LinkHealth::Failed),
            vec![Audio::Rejoin]
        );
        let published = at_round(1);
        let audio = roster.entered(Uuid::from_u128(100), vec![published.clone()]);
        assert_eq!(audio.len(), 3, "{audio:?}");
        let updated = roster.updated(at_round(0));

        assert_eq!(updated, vec![end(2), start(2, "192.0.2.2:7000")]);
    }

    #[test]
    fn a_peer_publishes_other_addresses_while_they_are_heard_leaves_the_link_as_it_is() {
        let mut roster = hearing(&[2]);

        let audio = roster.updated(peer(2, Some("192.0.2.2:7000")));

        assert_eq!(audio, vec![]);
    }

    #[test]
    fn a_peer_publishes_the_same_addresses_while_the_link_to_them_is_silent_changes_nothing() {
        let mut roster = hearing(&[2]);
        roster.link_is(id(2), LinkHealth::Silent);

        let audio = roster.updated(peer(2, Some("192.0.2.2:5000")));

        assert_eq!(audio, vec![]);
    }

    #[test]
    fn a_link_goes_silent_and_comes_back_does_nothing_to_it_or_to_the_others() {
        let mut roster = hearing(&[2, 3]);

        let silent = roster.link_is(id(2), LinkHealth::Silent);
        let back = roster.link_is(id(2), LinkHealth::Heard);

        assert_eq!((silent, back), (vec![], vec![]));
        assert_eq!(roster.linked(), vec![id(2), id(3)]);
    }

    /// Entering again takes this app out of the room for a few seconds, which
    /// cuts the audio with everyone. That is no way to treat a trouble with
    /// one participant while the others are heard.
    #[test]
    fn a_link_gives_up_while_someone_else_is_heard_stays_in_the_room() {
        let mut roster = hearing(&[2, 3]);
        roster.link_is(id(2), LinkHealth::Silent);

        let audio = roster.link_is(id(2), LinkHealth::Failed);

        assert_eq!(audio, vec![]);
        assert_eq!(roster.linked(), vec![id(2), id(3)]);
    }

    #[test]
    fn the_only_link_gives_up_enters_the_room_again() {
        let mut roster = hearing(&[2]);
        roster.link_is(id(2), LinkHealth::Silent);

        let audio = roster.link_is(id(2), LinkHealth::Failed);

        assert_eq!(audio, vec![Audio::Rejoin]);
    }

    #[test]
    fn every_link_gives_up_one_after_the_other_enters_the_room_again_once() {
        let mut roster = hearing(&[2, 3]);
        roster.link_is(id(2), LinkHealth::Silent);
        roster.link_is(id(3), LinkHealth::Silent);

        let first = roster.link_is(id(2), LinkHealth::Failed);
        let second = roster.link_is(id(3), LinkHealth::Failed);

        assert_eq!((first, second), (vec![Audio::Rejoin], vec![]));
    }

    #[test]
    fn the_heard_peer_stops_being_heard_after_leaving_and_the_one_left_is_one_the_link_gave_up_on_enters_the_room_again(
    ) {
        let mut roster = hearing(&[2, 3]);
        roster.link_is(id(2), LinkHealth::Failed);
        roster.left(id(3));

        let audio = roster.link_is(id(3), LinkHealth::Silent);

        assert_eq!(audio, vec![end(3), Audio::Rejoin]);
    }

    /// A link that comes up on an address that never answers reports itself
    /// as up and then gives up again. Only hearing the peer counts as the
    /// audio being back; anything less had the app entering the room again
    /// for as long as the server listed someone who was gone.
    #[test]
    fn nobody_is_heard_after_entering_the_room_again_enters_it_again_only_a_few_times() {
        let mut roster = Roster::default();
        let peers = vec![named(2, "Ben", Some("192.0.2.2:5000"))];
        roster.entered(me(), peers.clone());

        let mut entered_again = 0;
        for round in 0..10 {
            roster.link_is(id(2), LinkHealth::Silent);
            if roster.link_is(id(2), LinkHealth::Failed) == vec![Audio::Rejoin] {
                entered_again += 1;
            }
            roster.entered(Uuid::from_u128(100 + round), peers.clone());
        }

        assert_eq!(entered_again, 3);
    }

    #[test]
    fn someone_is_heard_after_entering_the_room_again_enters_it_again_when_a_link_next_gives_up() {
        let mut roster = Roster::default();
        let peers = vec![named(2, "Ben", Some("192.0.2.2:5000"))];
        roster.entered(me(), peers.clone());
        for round in 0..3 {
            assert_eq!(
                roster.link_is(id(2), LinkHealth::Failed),
                vec![Audio::Rejoin]
            );
            roster.entered(Uuid::from_u128(100 + round), peers.clone());
        }
        assert_eq!(roster.link_is(id(2), LinkHealth::Failed), vec![]);
        roster.link_is(id(2), LinkHealth::Heard);

        let audio = roster.link_is(id(2), LinkHealth::Failed);

        assert_eq!(audio, vec![Audio::Rejoin]);
    }

    fn addr(text: &str) -> SocketAddr {
        text.parse().unwrap()
    }

    fn started_with(roster: &mut Roster, peer: PeerInfo) -> Vec<SocketAddr> {
        match roster.entered(me(), vec![peer]).as_slice() {
            [Audio::Advertise, Audio::Open, Audio::Start { candidates, .. }] => candidates.clone(),
            other => panic!("expected the audio to start, got {other:?}"),
        }
    }

    #[test]
    fn a_peer_on_the_same_network_is_tried_on_its_lan_address_before_its_public_one() {
        let mut roster = Roster::default();
        let mut peer = peer(2, None);
        peer.candidates = vec![
            AddressCandidate::server_reflexive(addr("203.0.113.7:5000")),
            AddressCandidate::host(addr("192.168.1.20:5000")),
        ];

        let candidates = started_with(&mut roster, peer);

        assert_eq!(
            candidates,
            vec![addr("192.168.1.20:5000"), addr("203.0.113.7:5000")]
        );
    }

    // ---- The audio goes on without the server ----

    /// The server says someone left when it loses their connection, which says nothing of
    /// the audio: that goes between the two apps directly.
    #[test]
    fn a_peer_leaves_while_their_audio_is_heard_does_not_end_the_link() {
        let mut roster = hearing(&[2]);

        let audio = roster.left(id(2));

        assert_eq!(audio, vec![]);
        assert!(
            roster.peers().is_empty(),
            "they are not listed as in the room"
        );
    }

    #[test]
    fn a_peer_left_while_heard_is_still_reported_as_departed_with_their_name() {
        let mut roster = hearing(&[2, 3]);

        roster.left(id(2));

        assert_eq!(roster.departed(), vec![(id(2), "peer-2".to_string())]);
        assert_eq!(roster.linked(), vec![id(3)]);
    }

    #[test]
    fn a_peer_left_while_heard_and_their_audio_stops_is_no_longer_reported_as_departed() {
        let mut roster = hearing(&[2]);
        roster.left(id(2));

        roster.link_is(id(2), LinkHealth::Silent);

        assert_eq!(roster.departed(), vec![]);
    }

    #[test]
    fn a_peer_left_while_heard_and_the_link_says_it_is_the_same_name_at_the_same_addresses_under_a_new_id_is_no_longer_departed(
    ) {
        let mut roster = hearing(&[2]);
        roster.left(id(2));
        roster.claimed(id(2), says(12));
        let again = named(12, "peer-2", Some("192.0.2.2:5000"));

        roster.joined(again.clone());
        roster.updated(again);

        assert_eq!(roster.departed(), vec![]);
    }

    #[test]
    fn a_peer_left_while_heard_and_their_audio_stops_ends_the_link() {
        for stopped in [LinkHealth::Silent, LinkHealth::Failed] {
            let mut roster = hearing(&[2]);
            roster.left(id(2));

            let audio = roster.link_is(id(2), stopped);

            assert_eq!(audio, vec![end(2)], "{stopped:?}");
            assert_eq!(roster.linked(), Vec::<Uuid>::new());
        }
    }

    #[test]
    fn a_peer_left_while_heard_and_the_link_says_it_is_the_same_name_at_the_same_addresses_under_a_new_id_goes_on_with_the_link_as_the_new_id(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        assert_eq!(roster.claimed(id(2), says(12)), vec![]);
        roster.joined(named(12, "Ben", None));

        let audio = roster.updated(named(12, "Ben", Some("192.0.2.2:5000")));

        assert_eq!(
            audio,
            vec![Audio::Relink {
                from: id(2),
                to: id(12)
            }]
        );
        assert_eq!(roster.linked(), vec![id(12)]);
    }

    #[test]
    fn a_peer_left_while_heard_and_the_same_name_publishes_other_addresses_starts_a_link_to_them() {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        roster.joined(named(12, "Ben", None));

        let audio = roster.updated(named(12, "Ben", Some("192.0.2.2:6000")));

        assert_eq!(audio, vec![start(12, "192.0.2.2:6000")]);
    }

    #[test]
    fn a_peer_left_while_heard_and_another_name_publishes_the_same_addresses_starts_a_link_to_them()
    {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        roster.joined(named(12, "Cleo", None));

        let audio = roster.updated(named(12, "Cleo", Some("192.0.2.2:5000")));

        assert_eq!(audio, vec![start(12, "192.0.2.2:5000")]);
    }

    /// The room may list us again before the others have published: whoever the link goes to
    /// is found when they do.
    #[test]
    fn this_app_enters_again_while_the_audio_is_heard_and_the_peer_has_the_same_id_keeps_their_link(
    ) {
        let mut roster = hearing(&[2]);

        let audio = roster.entered_again(
            id(11),
            vec![peer(2, Some("192.0.2.2:5000"))],
            &[(id(2), LinkHealth::Heard)],
        );

        assert_eq!(audio, vec![Audio::Advertise, Audio::Open]);
        assert_eq!(roster.linked(), vec![id(2)]);
    }

    #[test]
    fn this_app_enters_again_while_the_audio_is_heard_and_the_link_says_it_is_the_peer_listed_as_a_new_id_with_their_name_and_addresses_goes_on_with_the_link_as_the_new_id(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.claimed(id(2), says(12));

        let audio = roster.entered_again(
            id(11),
            vec![named(12, "Ben", Some("192.0.2.2:5000"))],
            &[(id(2), LinkHealth::Heard)],
        );

        assert_eq!(
            audio,
            vec![
                Audio::Advertise,
                Audio::Open,
                Audio::Relink {
                    from: id(2),
                    to: id(12)
                }
            ]
        );
        assert_eq!(roster.linked(), vec![id(12)]);
    }

    #[test]
    fn this_app_enters_again_while_the_audio_is_heard_and_the_peer_is_listed_as_a_new_id_with_other_addresses_starts_a_link_to_them(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);

        let audio = roster.entered_again(
            id(11),
            vec![named(12, "Ben", Some("192.0.2.9:7000"))],
            &[(id(2), LinkHealth::Heard)],
        );

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(12, "192.0.2.9:7000")]
        );
    }

    #[test]
    fn this_app_enters_again_while_the_audio_is_heard_and_the_peer_is_listed_as_a_new_id_with_another_name_starts_a_link_to_them(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);

        let audio = roster.entered_again(
            id(11),
            vec![named(12, "Cleo", Some("192.0.2.2:5000"))],
            &[(id(2), LinkHealth::Heard)],
        );

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(12, "192.0.2.2:5000")]
        );
    }

    /// Their entry is not there yet (they have not published): the link waits for them, as it
    /// does for one who left.
    #[test]
    fn this_app_enters_again_while_the_audio_is_heard_and_the_link_says_it_is_the_peer_who_has_not_published_yet_goes_on_with_the_link_as_the_new_id_once_they_do(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.claimed(id(2), says(12));
        let audio = roster.entered_again(
            id(11),
            vec![named(12, "Ben", None)],
            &[(id(2), LinkHealth::Heard)],
        );
        assert_eq!(audio, vec![Audio::Advertise, Audio::Open]);

        let audio = roster.updated(named(12, "Ben", Some("192.0.2.2:5000")));

        assert_eq!(
            audio,
            vec![Audio::Relink {
                from: id(2),
                to: id(12)
            }]
        );
    }

    #[test]
    fn this_app_enters_again_while_the_audio_is_not_heard_ends_the_link_and_starts_it_again() {
        for health in [LinkHealth::Starting, LinkHealth::Silent, LinkHealth::Failed] {
            let mut roster = linked_to(&[2]);

            let audio = roster.entered_again(
                id(11),
                vec![peer(2, Some("192.0.2.2:5000"))],
                &[(id(2), health)],
            );

            assert_eq!(
                audio,
                vec![
                    Audio::Advertise,
                    Audio::Open,
                    end(2),
                    start(2, "192.0.2.2:5000")
                ],
                "{health:?}"
            );
        }
    }

    #[test]
    fn this_app_enters_again_and_no_audio_runs_starts_the_links_from_nothing() {
        let mut roster = hearing(&[2]);

        let audio = roster.entered_again(id(11), vec![peer(2, Some("192.0.2.2:5000"))], &[]);

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(2, "192.0.2.2:5000")]
        );
    }

    /// The name and the addresses are listed for everyone; only the far end of the link can say,
    /// over the link, who it is.
    #[test]
    fn a_peer_left_while_heard_and_another_participant_has_their_name_and_addresses_without_the_link_saying_so_starts_a_link_to_them_and_keeps_the_departed_one(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        roster.joined(named(66, "Ben", None));

        let audio = roster.updated(named(66, "Ben", Some("192.0.2.2:5000")));

        assert_eq!(audio, vec![start(66, "192.0.2.2:5000")]);
        assert_eq!(roster.linked(), vec![id(66)]);
        assert_eq!(roster.departed(), vec![(id(2), "Ben".to_string())]);
    }

    #[test]
    fn a_peer_left_while_heard_and_a_participant_already_linked_to_publishes_their_name_and_addresses_keeps_both_links(
    ) {
        let mut roster = Roster::default();
        roster.entered(
            me(),
            vec![
                named(2, "Ben", Some("192.0.2.2:5000")),
                named(3, "Cleo", Some("198.51.100.3:6000")),
            ],
        );
        roster.link_is(id(2), LinkHealth::Heard);
        roster.link_is(id(3), LinkHealth::Heard);
        roster.left(id(2));

        let audio = roster.updated(named(3, "Ben", Some("192.0.2.2:5000")));

        assert_eq!(audio, vec![]);
        assert_eq!(roster.linked(), vec![id(3)]);
        assert_eq!(roster.departed(), vec![(id(2), "Ben".to_string())]);
    }

    /// The id is listed for everyone, so naming it proves nothing: the claim has to be signed by
    /// the key the room lists for that id.
    #[test]
    fn a_peer_left_while_heard_and_the_link_names_an_entry_with_their_name_and_addresses_signed_by_another_key_starts_a_link_to_the_entry_and_keeps_the_departed_one(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        roster.joined(named(66, "Ben", None));
        roster.updated(named(66, "Ben", Some("192.0.2.2:5000")));
        let eve = LinkIdentity::from_seed(99);

        let audio = roster.claimed(id(2), LinkClaim::made_by(&eve, id(66)));

        assert_eq!(audio, vec![]);
        assert_eq!(roster.linked(), vec![id(66)]);
        assert_eq!(roster.departed(), vec![(id(2), "Ben".to_string())]);
    }

    #[test]
    fn a_peer_left_while_heard_and_two_entries_have_their_name_and_addresses_goes_on_with_the_link_as_the_one_the_link_says_it_is(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        roster.joined(named(66, "Ben", None));
        roster.updated(named(66, "Ben", Some("192.0.2.2:5000")));
        roster.joined(named(12, "Ben", None));
        roster.updated(named(12, "Ben", Some("192.0.2.2:5000")));

        let audio = roster.claimed(id(2), says(12));

        assert_eq!(
            audio,
            vec![
                end(12),
                Audio::Relink {
                    from: id(2),
                    to: id(12)
                }
            ]
        );
        assert_eq!(roster.linked(), vec![id(12), id(66)]);
        assert_eq!(roster.departed(), vec![]);
    }

    /// The room listed them with their new id before they said so, so a link to the new id was
    /// started: it gives way to the one that is heard.
    #[test]
    fn the_link_says_it_is_a_peer_a_link_was_already_started_to_and_not_heard_ends_that_one_and_goes_on_as_them(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.left(id(2));
        roster.joined(named(12, "Ben", None));
        assert_eq!(
            roster.updated(named(12, "Ben", Some("192.0.2.2:5000"))),
            vec![start(12, "192.0.2.2:5000")]
        );

        let audio = roster.claimed(id(2), says(12));

        assert_eq!(
            audio,
            vec![
                end(12),
                Audio::Relink {
                    from: id(2),
                    to: id(12)
                }
            ]
        );
        assert_eq!(roster.linked(), vec![id(12)]);
    }

    #[test]
    fn the_link_says_it_is_a_peer_who_is_already_heard_ends_the_old_link() {
        let mut roster = Roster::default();
        roster.entered(
            me(),
            vec![
                named(2, "Ben", Some("192.0.2.2:5000")),
                named(12, "Ben", Some("192.0.2.2:5000")),
            ],
        );
        roster.link_is(id(2), LinkHealth::Heard);
        roster.link_is(id(12), LinkHealth::Heard);

        let audio = roster.claimed(id(2), says(12));

        assert_eq!(audio, vec![end(2)]);
        assert_eq!(roster.linked(), vec![id(12)]);
    }

    /// The link is still there when the room lists them: the stale entry of the old id is not
    /// linked to again.
    #[test]
    fn the_link_says_it_is_a_peer_while_the_room_still_lists_the_old_id_goes_on_as_the_new_id_and_does_not_link_to_the_old_one_again(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
        roster.link_is(id(2), LinkHealth::Heard);
        roster.joined(named(12, "Ben", None));
        roster.updated(named(12, "Ben", Some("192.0.2.2:5000")));
        roster.link_is(id(12), LinkHealth::Heard);

        let audio = roster.claimed(id(2), says(12));
        let later = roster.left(id(2));

        assert_eq!(audio, vec![end(2)]);
        assert_eq!(later, vec![]);
        assert_eq!(roster.linked(), vec![id(12)]);
    }

    #[test]
    fn the_link_says_it_is_a_peer_of_another_name_or_other_addresses_does_not_go_on_as_them() {
        for (name, addr) in [("Cleo", "192.0.2.2:5000"), ("Ben", "192.0.2.9:7000")] {
            let mut roster = Roster::default();
            roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);
            roster.link_is(id(2), LinkHealth::Heard);
            roster.left(id(2));
            roster.joined(named(12, name, None));
            roster.claimed(id(2), says(12));

            let audio = roster.updated(named(12, name, Some(addr)));

            assert_eq!(audio, vec![start(12, addr)], "{name} {addr}");
            assert_eq!(roster.departed(), vec![(id(2), "Ben".to_string())]);
        }
    }

    #[test]
    fn this_app_enters_again_while_the_audio_is_heard_and_the_peer_is_listed_as_a_new_id_with_their_name_and_addresses_without_the_link_saying_so_starts_a_link_to_them(
    ) {
        let mut roster = Roster::default();
        roster.entered(me(), vec![named(2, "Ben", Some("192.0.2.2:5000"))]);

        let audio = roster.entered_again(
            id(11),
            vec![named(66, "Ben", Some("192.0.2.2:5000"))],
            &[(id(2), LinkHealth::Heard)],
        );

        assert_eq!(
            audio,
            vec![Audio::Advertise, Audio::Open, start(66, "192.0.2.2:5000")]
        );
        assert_eq!(roster.departed(), vec![(id(2), "Ben".to_string())]);
    }

    #[test]
    fn someone_whose_audio_versions_do_not_meet_ours_stays_listed_without_an_audio_link() {
        let mut roster = Roster::default();
        let older = PeerInfo {
            audio: Some(AudioVersions {
                version: 2,
                min_version: 2,
            }),
            ..peer(2, Some("192.0.2.2:5000"))
        };
        let same = PeerInfo {
            audio: Some(AudioVersions::OURS),
            ..peer(3, Some("192.0.2.3:6000"))
        };

        let audio = roster.entered(me(), vec![older, same]);

        assert_eq!(
            audio,
            [Audio::Advertise, Audio::Open, start(3, "192.0.2.3:6000")]
        );
        assert_eq!(roster.peers().len(), 2);
    }

    fn incompatible(id: u128, name: &str, addr: &str) -> PeerInfo {
        PeerInfo {
            audio: Some(AudioVersions {
                version: 2,
                min_version: 2,
            }),
            ..named(id, name, Some(addr))
        }
    }

    #[test]
    fn someone_claims_to_be_a_newcomer_whose_audio_versions_do_not_meet_ours_ends_their_link() {
        let mut roster = hearing(&[2]);
        roster.left(id(2));
        roster.joined(incompatible(3, "peer-2", "192.0.2.2:5000"));

        let audio = roster.claimed(id(2), says(3));

        assert_eq!(audio.last(), Some(&end(3)));
        assert!(roster.linked().is_empty());
    }

    #[test]
    fn entering_again_finds_a_heard_peer_back_with_audio_versions_that_do_not_meet_ours_ends_their_link(
    ) {
        let mut roster = hearing(&[2]);
        roster.claimed(id(2), says(3));

        let audio = roster.entered_again(
            id(11),
            vec![incompatible(3, "peer-2", "192.0.2.2:5000")],
            &[(id(2), LinkHealth::Heard)],
        );

        assert_eq!(audio.last(), Some(&end(3)));
        assert!(roster.linked().is_empty());
    }

    #[test]
    fn a_linked_peer_publishes_audio_versions_that_do_not_meet_ours_ends_the_link_to_them() {
        let mut roster = hearing(&[2]);

        let audio = roster.updated(incompatible(2, "peer-2", "192.0.2.2:5000"));

        assert_eq!(audio, vec![end(2)]);
        assert!(roster.linked().is_empty());
    }
}
