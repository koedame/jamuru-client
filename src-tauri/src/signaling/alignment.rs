//! Lining up the voices of what is recorded and streamed: what is measured, what is told, and
//! how long each voice is held back.
//!
//! `jamjam::audio::time_align` does the arithmetic and the holding back. This keeps what it
//! needs: how long the sound of each participant takes to reach this app, what the others told
//! of the lines into them and of their devices, and what the person chose (whose beat, how much
//! headroom, corrections by hand). Once a second it works the delays out and hands them to the
//! output callback, and every few seconds it tells the room the lines into this app.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use jamjam::audio::time_align::{
    plan, Plan, Reference, Room, VoiceFacts, MAX_EXTRA_MS, MAX_MANUAL_MS,
};
use jamjam::network::link_delay::{LinkDelayNotice, OneWayEstimator, Reported, TELL_EVERY};
use jamjam::network::settings_help::PeerBody;
use serde::{Deserialize, Serialize};

use super::*;

/// How often the figures are taken from the links
const SAMPLE_EVERY: Duration = Duration::from_secs(1);

/// What the person chose
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Settings {
    pub on: bool,
    pub reference: Reference,
    pub extra_ms: f64,
    pub own_manual_ms: f64,
    pub manual_ms: HashMap<Uuid, f64>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            on: false,
            reference: Reference::Myself,
            extra_ms: 0.0,
            own_manual_ms: 0.0,
            manual_ms: HashMap::new(),
        }
    }
}

/// What the links say of how long a participant's sound takes to reach this app
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct LinkSample {
    pub peer: Uuid,
    /// The round trip of the link, if it has been measured
    pub round_trip_ms: Option<f64>,
    /// The delay their play-out buffer holds
    pub buffer_ms: f64,
}

/// Everything the alignment keeps. Never held across an await.
#[derive(Debug, Default)]
pub(super) struct Book {
    estimators: HashMap<Uuid, OneWayEstimator>,
    reported: Reported,
    pub settings: Settings,
    sampled_at: Option<Instant>,
    told_at: Option<Instant>,
    /// What the last working out found, for the screen
    last: Option<(Plan, HashMap<Uuid, VoiceView>)>,
}

/// What is known of one voice, for the screen
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub(crate) struct VoiceView {
    pub to_me_ms: Option<f64>,
    pub from_reference_ms: Option<f64>,
    pub device_ms: Option<f64>,
}

/// What the room is like to work the delays out of
pub(super) struct Inputs<'a> {
    pub now: Instant,
    /// This app's id in the room
    pub own: Option<Uuid>,
    pub own_device_ms: Option<f64>,
    /// The delays of the devices the participants told, by id
    pub peer_devices: &'a HashMap<String, f64>,
    pub links: &'a [LinkSample],
}

impl Book {
    /// Takes in what the links look like now, at most once a [`SAMPLE_EVERY`]. True when it did.
    fn sample(&mut self, inputs: &Inputs<'_>) -> bool {
        if self
            .sampled_at
            .is_some_and(|at| inputs.now.saturating_duration_since(at) < SAMPLE_EVERY)
        {
            return false;
        }
        self.sampled_at = Some(inputs.now);
        self.estimators
            .retain(|peer, _| inputs.links.iter().any(|link| link.peer == *peer));
        for link in inputs.links {
            if let Some(rtt) = link.round_trip_ms {
                self.estimators
                    .entry(link.peer)
                    .or_default()
                    .push(inputs.now, rtt, link.buffer_ms);
            }
        }
        true
    }

    /// How long the sound of each participant takes to reach this app, for the room
    fn figures(&self, now: Instant) -> Vec<(Uuid, f64)> {
        self.estimators
            .iter()
            .filter_map(|(peer, estimator)| Some((*peer, estimator.value(now)?)))
            .collect()
    }

    /// The notice for the room, when it is time to tell it and there is something to tell
    fn notice_due(&mut self, now: Instant) -> Option<LinkDelayNotice> {
        if self
            .told_at
            .is_some_and(|at| now.saturating_duration_since(at) < TELL_EVERY)
        {
            return None;
        }
        let notice = LinkDelayNotice::of(self.figures(now));
        if notice.links.is_empty() {
            return None;
        }
        self.told_at = Some(now);
        Some(notice)
    }

    /// How long each voice is held back, from what is known now
    fn work_out(&mut self, inputs: &Inputs<'_>) -> Plan {
        let reference_id = match self.settings.reference {
            Reference::Nobody => None,
            Reference::Myself => inputs.own,
            Reference::Peer(peer) => Some(peer),
        };
        let mut views = HashMap::new();
        let mut voices = HashMap::new();
        for link in inputs.links {
            let to_me = self
                .estimators
                .get(&link.peer)
                .and_then(|estimator| estimator.value(inputs.now));
            let from_reference = reference_id
                .filter(|reference| *reference != link.peer)
                .and_then(|reference| self.reported.between(inputs.now, reference, link.peer));
            let device = inputs.peer_devices.get(&link.peer.to_string()).copied();
            views.insert(
                link.peer,
                VoiceView {
                    to_me_ms: to_me,
                    from_reference_ms: from_reference,
                    device_ms: device,
                },
            );
            voices.insert(
                link.peer,
                VoiceFacts {
                    to_me_ms: to_me,
                    from_reference_ms: from_reference,
                    device_ms: device,
                    manual_ms: self
                        .settings
                        .manual_ms
                        .get(&link.peer)
                        .copied()
                        .unwrap_or_default(),
                },
            );
        }
        let plan = plan(&Room {
            reference: self.settings.reference,
            own_device_ms: inputs.own_device_ms,
            own_manual_ms: self.settings.own_manual_ms,
            extra_ms: self.settings.extra_ms,
            voices,
        });
        self.last = Some((plan.clone(), views));
        plan
    }

    pub(super) fn forget_room(&mut self) {
        self.estimators.clear();
        self.reported.clear();
        self.sampled_at = None;
        self.told_at = None;
        self.last = None;
        self.settings.manual_ms.clear();
        if matches!(self.settings.reference, Reference::Peer(_)) {
            self.settings.reference = Reference::Myself;
        }
    }
}

fn lock(state: &SignalingState) -> std::sync::MutexGuard<'_, Book> {
    state.alignment.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the screen shows
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Status {
    pub on: bool,
    /// `nobody`, `self` or `peer`
    pub reference: &'static str,
    /// Whose beat, for `peer`
    pub reference_peer: Option<String>,
    pub extra_ms: f64,
    pub own_manual_ms: f64,
    /// How long this app's own voice is held back
    pub own_delay_ms: Option<f64>,
    /// The time the latest voice takes to arrive, which the others are held back to
    pub latest_ms: Option<f64>,
    pub voices: Vec<VoiceStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VoiceStatus {
    pub peer: String,
    /// How long they are held back; `None` when they are left out of the lining up
    pub delay_ms: Option<f64>,
    pub to_me_ms: Option<f64>,
    pub from_reference_ms: Option<f64>,
    pub device_ms: Option<f64>,
    pub manual_ms: f64,
}

impl Book {
    fn status(&self) -> Status {
        let (reference, reference_peer) = match self.settings.reference {
            Reference::Nobody => ("nobody", None),
            Reference::Myself => ("self", None),
            Reference::Peer(peer) => ("peer", Some(peer.to_string())),
        };
        let mut voices: Vec<VoiceStatus> = self
            .last
            .as_ref()
            .map(|(plan, views)| {
                views
                    .iter()
                    .map(|(peer, view)| VoiceStatus {
                        peer: peer.to_string(),
                        delay_ms: plan.voices.get(peer).copied().flatten(),
                        to_me_ms: view.to_me_ms,
                        from_reference_ms: view.from_reference_ms,
                        device_ms: view.device_ms,
                        manual_ms: self
                            .settings
                            .manual_ms
                            .get(peer)
                            .copied()
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        voices.sort_by(|a, b| a.peer.cmp(&b.peer));
        Status {
            on: self.settings.on,
            reference,
            reference_peer,
            extra_ms: self.settings.extra_ms,
            own_manual_ms: self.settings.own_manual_ms,
            own_delay_ms: self.last.as_ref().and_then(|(plan, _)| plan.own_ms),
            latest_ms: self.last.as_ref().and_then(|(plan, _)| plan.latest_ms),
            voices,
        }
    }
}

/// This app's own id in the room, if it is in one
async fn own_id(state: &SignalingState) -> Option<Uuid> {
    state
        .room_state
        .lock()
        .await
        .as_ref()
        .and_then(|room| room.peer_id.parse().ok())
}

fn own_device_ms(state: &SignalingState) -> Option<f64> {
    state
        .own_delay
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|tenths| f64::from(tenths) / 10.0)
}

/// Works the delays out and hands them to the output callback. Cheap, so also run when the
/// person changes a choice.
async fn apply(state: &SignalingState, streaming: &StreamingState, now: Instant) {
    let own = own_id(state).await;
    let links = streaming.link_samples();
    let peer_devices = state.peer_delays();
    let own_device = own_device_ms(state);
    let inputs = Inputs {
        now,
        own,
        own_device_ms: own_device,
        peer_devices: &peer_devices,
        links: &links,
    };
    let (on, plan) = {
        let mut book = lock(state);
        let on = book.settings.on;
        let plan = on.then(|| book.work_out(&inputs));
        (on, plan)
    };
    streaming.set_alignment_on(on);
    if let Some(plan) = plan {
        streaming.apply_alignment(&plan, links.iter().map(|link| link.peer));
    }
}

/// Once a second: takes the figures from the links, tells the room now and then, and works the
/// delays out when they are wanted. Called on every poll of the connection of the room.
pub(super) async fn tick(
    conn: &mut SignalingConnection,
    state: &SignalingState,
    streaming: &StreamingState,
) {
    let now = Instant::now();
    let links = streaming.link_samples();
    let own = own_id(state).await;
    let peer_devices = state.peer_delays();
    let (sampled, notice) = {
        let mut book = lock(state);
        let sampled = book.sample(&Inputs {
            now,
            own,
            own_device_ms: own_device_ms(state),
            peer_devices: &peer_devices,
            links: &links,
        });
        let notice = if sampled { book.notice_due(now) } else { None };
        (sampled, notice)
    };
    if !sampled {
        return;
    }
    if let Some(notice) = notice {
        send_notice(conn, notice).await;
    }
    apply(state, streaming, now).await;
}

async fn send_notice(conn: &mut SignalingConnection, notice: LinkDelayNotice) {
    let body = match serde_json::to_value(PeerBody::LinkDelay(notice)) {
        Ok(serde_json::Value::Object(body)) => body,
        other => {
            tracing::error!(
                "A link delay notice did not encode as an object: {:?}",
                other
            );
            return;
        }
    };
    let sent = conn
        .send(SignalingMessage::PeerMessage {
            to: None,
            from: None,
            from_name: None,
            body,
        })
        .await;
    if let Err(e) = sent {
        tracing::warn!(
            "Could not tell the room how long its sound takes to arrive: {}",
            e
        );
    }
}

/// A participant told how long the sound of each takes to reach them.
pub(super) fn notice_received(state: &SignalingState, from: Uuid, notice: &LinkDelayNotice) {
    lock(state).reported.received(Instant::now(), from, notice);
}

/// A participant left the room.
pub(super) fn peer_left(state: &SignalingState, peer: &Uuid) {
    let mut book = lock(state);
    book.reported.forget(peer);
    book.settings.manual_ms.remove(peer);
    if book.settings.reference == Reference::Peer(*peer) {
        book.settings.reference = Reference::Myself;
    }
}

/// This app left the room, or the room was left to it.
pub(super) fn left_room(state: &SignalingState) {
    lock(state).forget_room();
}

/// Whose beat the others are lined up to, as the screen says it
#[derive(Debug, Clone, Deserialize)]
pub struct ReferenceChoice {
    /// `nobody`, `self` or `peer`
    pub kind: String,
    pub peer: Option<String>,
}

/// What the screen changes. What it leaves out stays.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Change {
    pub on: Option<bool>,
    pub reference: Option<ReferenceChoice>,
    pub extra_ms: Option<f64>,
    pub own_manual_ms: Option<f64>,
    /// A correction by hand for one participant: their id and the ms
    pub manual: Option<(String, f64)>,
}

fn reference_of(choice: &ReferenceChoice) -> Result<Reference, String> {
    match choice.kind.as_str() {
        "nobody" => Ok(Reference::Nobody),
        "self" => Ok(Reference::Myself),
        "peer" => choice
            .peer
            .as_deref()
            .and_then(|peer| peer.parse().ok())
            .map(Reference::Peer)
            .ok_or_else(|| "A participant is needed to line up to".to_string()),
        other => Err(format!("Not a way to line up: {other}")),
    }
}

impl Settings {
    fn changed(&mut self, change: &Change) -> Result<(), String> {
        let mut next = self.clone();
        if let Some(on) = change.on {
            next.on = on;
        }
        if let Some(reference) = &change.reference {
            next.reference = reference_of(reference)?;
        }
        if let Some(ms) = change.extra_ms {
            next.extra_ms = checked(ms, 0.0, MAX_EXTRA_MS)?;
        }
        if let Some(ms) = change.own_manual_ms {
            next.own_manual_ms = checked(ms, -MAX_MANUAL_MS, MAX_MANUAL_MS)?;
        }
        if let Some((peer, ms)) = &change.manual {
            let peer: Uuid = peer
                .parse()
                .map_err(|_| "That is not a participant".to_string())?;
            next.manual_ms
                .insert(peer, checked(*ms, -MAX_MANUAL_MS, MAX_MANUAL_MS)?);
        }
        *self = next;
        Ok(())
    }
}

fn checked(ms: f64, low: f64, high: f64) -> Result<f64, String> {
    if ms.is_finite() && (low..=high).contains(&ms) {
        Ok(ms)
    } else {
        Err(format!("{ms} ms is not between {low} and {high}"))
    }
}

/// Changes how the recorded and streamed voices are lined up in time.
#[tauri::command]
pub async fn alignment_set(
    change: Change,
    state: tauri::State<'_, SignalingState>,
    streaming: tauri::State<'_, StreamingState>,
) -> Result<Status, String> {
    lock(&state).settings.changed(&change)?;
    apply(&state, &streaming, Instant::now()).await;
    Ok(lock(&state).status())
}

/// How the voices are lined up now, and what that rests on.
#[tauri::command]
pub async fn alignment_status(state: tauri::State<'_, SignalingState>) -> Result<Status, String> {
    Ok(lock(&state).status())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn steady(book: &mut Book, base: Instant, links: &[LinkSample], seconds: u64) -> Instant {
        let devices = HashMap::new();
        let mut now = base;
        for _ in 0..seconds {
            now += Duration::from_secs(1);
            book.sample(&Inputs {
                now,
                own: Some(id(100)),
                own_device_ms: Some(0.0),
                peer_devices: &devices,
                links,
            });
        }
        now
    }

    fn link(n: u128, round_trip_ms: f64, buffer_ms: f64) -> LinkSample {
        LinkSample {
            peer: id(n),
            round_trip_ms: Some(round_trip_ms),
            buffer_ms,
        }
    }

    #[test]
    fn when_the_links_are_steady_the_room_is_told_half_the_round_trip_and_the_buffer_of_each() {
        let mut book = Book::default();
        let links = [link(1, 40.0, 5.0), link(2, 10.0, 5.0)];
        let now = steady(&mut book, Instant::now(), &links, 5);

        let notice = book.notice_due(now).expect("it is time to tell");

        let told: HashMap<Uuid, f64> = notice.links.iter().map(|l| (l.peer, l.ms)).collect();
        assert_eq!(told[&id(1)], 25.0);
        assert_eq!(told[&id(2)], 10.0);
    }

    #[test]
    fn when_the_room_was_told_a_moment_ago_it_is_not_told_again_until_the_interval_has_passed() {
        let mut book = Book::default();
        let links = [link(1, 40.0, 5.0)];
        let now = steady(&mut book, Instant::now(), &links, 5);
        assert!(book.notice_due(now).is_some());

        assert!(book.notice_due(now + Duration::from_secs(1)).is_none());
        assert!(book.notice_due(now + TELL_EVERY).is_some());
    }

    #[test]
    fn when_a_link_has_no_round_trip_yet_there_is_nothing_to_tell() {
        let mut book = Book::default();
        let links = [LinkSample {
            peer: id(1),
            round_trip_ms: None,
            buffer_ms: 5.0,
        }];
        let now = steady(&mut book, Instant::now(), &links, 5);

        assert!(book.notice_due(now).is_none());
    }

    #[test]
    fn when_the_others_have_told_their_lines_the_delays_come_out_of_what_each_arrives_by() {
        let mut book = Book::default();
        book.settings.on = true;
        // This app is 100. Lines into it: from 1 → 12 ms, from 2 → 28 ms
        let links = [link(1, 14.0, 5.0), link(2, 46.0, 5.0)];
        let now = steady(&mut book, Instant::now(), &links, 5);
        // 1 and 2 told how long the sound of 100 takes to reach each of them: 10 and 30
        book.reported
            .received(now, id(1), &LinkDelayNotice::of([(id(100), 10.0)]));
        book.reported
            .received(now, id(2), &LinkDelayNotice::of([(id(100), 30.0)]));
        let devices = HashMap::from([(id(1).to_string(), 20.0), (id(2).to_string(), 5.0)]);

        let plan = book.work_out(&Inputs {
            now,
            own: Some(id(100)),
            own_device_ms: Some(8.0),
            peer_devices: &devices,
            links: &links,
        });

        // 1: 10 + 20 + 12 = 42. 2: 30 + 5 + 28 = 63. Mine: 8.
        assert_eq!(plan.latest_ms, Some(63.0));
        assert_eq!(plan.voices[&id(2)], Some(0.0));
        assert_eq!(plan.voices[&id(1)], Some(21.0));
        assert_eq!(plan.own_ms, Some(55.0));
        let status = book.status();
        assert_eq!(status.voices.len(), 2);
        assert_eq!(status.latest_ms, Some(63.0));
    }

    #[test]
    fn when_a_participant_has_not_told_their_line_their_voice_is_left_out() {
        let mut book = Book::default();
        let links = [link(1, 14.0, 5.0)];
        let now = steady(&mut book, Instant::now(), &links, 5);
        let devices = HashMap::from([(id(1).to_string(), 20.0)]);

        let plan = book.work_out(&Inputs {
            now,
            own: Some(id(100)),
            own_device_ms: Some(8.0),
            peer_devices: &devices,
            links: &links,
        });

        assert_eq!(plan.voices[&id(1)], None);
        assert_eq!(book.status().voices[0].delay_ms, None);
    }

    #[test]
    fn when_the_person_picks_a_participant_who_leaves_the_beat_goes_back_to_this_app() {
        let state = SignalingState::new();
        lock(&state).settings.reference = Reference::Peer(id(1));

        peer_left(&state, &id(2));
        assert_eq!(lock(&state).settings.reference, Reference::Peer(id(1)));

        peer_left(&state, &id(1));
        assert_eq!(lock(&state).settings.reference, Reference::Myself);
    }

    #[test]
    fn when_a_correction_is_out_of_range_the_choices_stay_as_they_were() {
        let mut settings = Settings::default();

        let refused = settings.changed(&Change {
            on: Some(true),
            extra_ms: Some(9999.0),
            ..Change::default()
        });

        assert!(refused.is_err());
        assert!(!settings.on, "nothing was half applied");
    }

    #[test]
    fn when_the_person_chooses_a_participant_the_choice_is_read_from_their_id() {
        let mut settings = Settings::default();

        settings
            .changed(&Change {
                reference: Some(ReferenceChoice {
                    kind: "peer".into(),
                    peer: Some(id(3).to_string()),
                }),
                manual: Some((id(3).to_string(), -20.0)),
                ..Change::default()
            })
            .unwrap();

        assert_eq!(settings.reference, Reference::Peer(id(3)));
        assert_eq!(settings.manual_ms[&id(3)], -20.0);
        assert!(settings
            .changed(&Change {
                reference: Some(ReferenceChoice {
                    kind: "peer".into(),
                    peer: None
                }),
                ..Change::default()
            })
            .is_err());
    }
}
