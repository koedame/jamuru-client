//! How long the sound of each participant takes to reach this app, and telling the room.
//!
//! Lining up the voices of a recording (`audio::time_align`) needs, for every pair of
//! participants, how long the sound of one takes to reach the other. Each app measures only the
//! lines into itself: [`OneWayEstimator`] turns what it sees of a link into that figure, and
//! [`LinkDelayNotice`] tells it to the others. What the others told is kept by [`Reported`].

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::audio::time_align::MAX_ARRIVAL_MS;

/// How many figures a median is taken of
const WINDOW: usize = 5;

/// A figure is not given before this many have been seen
const MIN_FIGURES: usize = 3;

/// How much of the way a figure that is higher than the one held is followed. A delay that grows
/// is believed quickly, so a voice is not held back too little.
const WEIGHT_UP: f64 = 0.55;

/// How much of the way a figure that is lower is followed. A delay that shrinks is believed
/// slowly, so one lucky round trip does not move the voice.
const WEIGHT_DOWN: f64 = 0.2;

/// A figure that has not been updated for this long is not given
pub const STALE_AFTER: Duration = Duration::from_secs(20);

/// What another app told is dropped after this long without a new telling
pub const REPORT_EXPIRES_AFTER: Duration = Duration::from_secs(15);

/// How often the figures are told to the room
pub const TELL_EVERY: Duration = Duration::from_secs(5);

/// The most links a notice may carry (one for each other participant of a room)
pub const MAX_LINKS: usize = 16;

/// How long the sound of one participant takes to reach this app: the line, and the buffer that
/// holds it before it is played.
///
/// Fed once a second or so with the round trip and the buffer: the line is half the round trip
/// and the buffer is as long as it holds the audio. The median of the last five figures, so that
/// one odd round trip does not count, followed more quickly upward than downward.
#[derive(Debug, Default)]
pub struct OneWayEstimator {
    recent: VecDeque<f64>,
    held: Option<f64>,
    updated_at: Option<Instant>,
}

impl OneWayEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Takes in what the link looks like now: its round trip and the delay its buffer holds,
    /// both in ms.
    pub fn push(&mut self, now: Instant, round_trip_ms: f64, buffer_ms: f64) {
        let figure = round_trip_ms / 2.0 + buffer_ms;
        if !figure.is_finite() || figure < 0.0 {
            return;
        }
        self.recent.push_back(figure);
        if self.recent.len() > WINDOW {
            self.recent.pop_front();
        }
        if self.recent.len() < MIN_FIGURES {
            return;
        }
        let mut sorted: Vec<f64> = self.recent.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let median = sorted[sorted.len() / 2];
        self.held = Some(match self.held {
            None => median,
            Some(held) if median > held => held + (median - held) * WEIGHT_UP,
            Some(held) => held + (median - held) * WEIGHT_DOWN,
        });
        self.updated_at = Some(now);
    }

    /// The figure, in ms. `None` before there are enough to give one, and when it has not been
    /// updated for [`STALE_AFTER`].
    pub fn value(&self, now: Instant) -> Option<f64> {
        let at = self.updated_at?;
        (now.saturating_duration_since(at) <= STALE_AFTER)
            .then_some(self.held)
            .flatten()
    }
}

/// What an app tells the room of the lines into it: for each participant, how long their sound
/// takes to reach it, in ms to a tenth.
///
/// Travels as the body of a peer message, under
/// [`super::settings_help::PeerBody::LinkDelay`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkDelayNotice {
    pub links: Vec<LinkDelay>,
}

/// One participant's line in a [`LinkDelayNotice`]
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LinkDelay {
    pub peer: Uuid,
    pub ms: f64,
}

impl LinkDelayNotice {
    /// The notice for the figures, each to a tenth of a millisecond. A figure that cannot be a
    /// delay is left out.
    pub fn of(figures: impl IntoIterator<Item = (Uuid, f64)>) -> Self {
        Self {
            links: figures
                .into_iter()
                .map(|(peer, ms)| LinkDelay {
                    peer,
                    ms: (ms * 10.0).round() / 10.0,
                })
                .filter(|link| link.ms.is_finite() && (0.0..=MAX_ARRIVAL_MS).contains(&link.ms))
                .take(MAX_LINKS)
                .collect(),
        }
    }
}

/// What the other participants told of the lines into them
#[derive(Debug, Default)]
pub struct Reported {
    told: HashMap<Uuid, Told>,
}

#[derive(Debug)]
struct Told {
    at: Instant,
    ms: HashMap<Uuid, f64>,
}

impl Reported {
    pub fn new() -> Self {
        Self::default()
    }

    /// `from` told the room the lines into them. A figure that cannot be a delay, and any past
    /// [`MAX_LINKS`], is dropped, as it comes from an app that lies or errs.
    pub fn received(&mut self, now: Instant, from: Uuid, notice: &LinkDelayNotice) {
        let ms = notice
            .links
            .iter()
            .take(MAX_LINKS)
            .filter(|link| link.ms.is_finite() && (0.0..=MAX_ARRIVAL_MS).contains(&link.ms))
            .map(|link| (link.peer, link.ms))
            .collect();
        self.told.insert(from, Told { at: now, ms });
    }

    /// How long the sound of `from` takes to reach `to`, as `to` told it
    pub fn between(&self, now: Instant, from: Uuid, to: Uuid) -> Option<f64> {
        let told = self.told.get(&to)?;
        (now.saturating_duration_since(told.at) <= REPORT_EXPIRES_AFTER)
            .then(|| told.ms.get(&from).copied())
            .flatten()
    }

    /// `peer` is no longer in the room
    pub fn forget(&mut self, peer: &Uuid) {
        self.told.remove(peer);
    }

    pub fn clear(&mut self) {
        self.told.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::super::settings_help::PeerBody;
    use super::*;

    fn at(secs: u64, base: Instant) -> Instant {
        base + Duration::from_secs(secs)
    }

    #[test]
    fn when_fewer_than_three_figures_have_come_in_there_is_no_figure() {
        let base = Instant::now();
        let mut estimator = OneWayEstimator::new();

        estimator.push(at(0, base), 20.0, 5.0);
        estimator.push(at(1, base), 20.0, 5.0);

        assert_eq!(estimator.value(at(1, base)), None);
    }

    #[test]
    fn when_the_link_is_steady_the_figure_is_half_the_round_trip_and_the_buffer() {
        let base = Instant::now();
        let mut estimator = OneWayEstimator::new();

        for second in 0..5 {
            estimator.push(at(second, base), 24.0, 6.0);
        }

        assert_eq!(estimator.value(at(5, base)), Some(18.0));
    }

    #[test]
    fn when_one_round_trip_is_far_off_the_figure_does_not_follow_it() {
        let base = Instant::now();
        let mut estimator = OneWayEstimator::new();
        for second in 0..4 {
            estimator.push(at(second, base), 24.0, 6.0);
        }

        estimator.push(at(4, base), 400.0, 6.0);

        assert_eq!(estimator.value(at(4, base)), Some(18.0));
    }

    #[test]
    fn when_the_delay_grows_the_figure_follows_faster_than_when_it_shrinks() {
        let base = Instant::now();
        let mut up = OneWayEstimator::new();
        let mut down = OneWayEstimator::new();
        for second in 0..5 {
            up.push(at(second, base), 20.0, 0.0);
            down.push(at(second, base), 60.0, 0.0);
        }
        // Both lines are now at the other figure for long enough for the median to be there
        for second in 5..10 {
            up.push(at(second, base), 60.0, 0.0);
            down.push(at(second, base), 20.0, 0.0);
        }

        let rose = up.value(at(10, base)).unwrap() - 10.0;
        let fell = 30.0 - down.value(at(10, base)).unwrap();
        assert!(rose > fell, "rose {rose}, fell {fell}");
    }

    #[test]
    fn when_nothing_came_in_for_twenty_seconds_the_figure_is_gone() {
        let base = Instant::now();
        let mut estimator = OneWayEstimator::new();
        for second in 0..5 {
            estimator.push(at(second, base), 24.0, 6.0);
        }

        assert_eq!(estimator.value(at(24, base)), Some(18.0));
        assert_eq!(estimator.value(at(25, base)), None);
    }

    #[test]
    fn when_the_notice_travels_it_is_a_peer_message_under_its_own_topic() {
        let peer = Uuid::from_u128(7);
        let body = serde_json::to_value(PeerBody::LinkDelay(LinkDelayNotice::of([(peer, 12.34)])))
            .unwrap();

        assert_eq!(
            body,
            serde_json::json!({"link_delay": {"links": [{"peer": peer, "ms": 12.3}]}})
        );
        let parsed: PeerBody = serde_json::from_value(body).unwrap();
        assert!(matches!(parsed, PeerBody::LinkDelay(_)));
    }

    #[test]
    fn when_a_figure_cannot_be_a_delay_the_notice_leaves_it_out() {
        let notice = LinkDelayNotice::of([
            (Uuid::from_u128(1), -1.0),
            (Uuid::from_u128(2), 9000.0),
            (Uuid::from_u128(3), f64::NAN),
            (Uuid::from_u128(4), 0.0),
        ]);

        assert_eq!(notice.links.len(), 1);
        assert_eq!(notice.links[0].peer, Uuid::from_u128(4));
    }

    #[test]
    fn when_another_app_told_its_lines_they_are_read_back_by_who_they_are_into_and_from() {
        let base = Instant::now();
        let (me, a, b) = (Uuid::from_u128(1), Uuid::from_u128(2), Uuid::from_u128(3));
        let mut reported = Reported::new();

        reported.received(base, a, &LinkDelayNotice::of([(me, 15.0), (b, 40.0)]));

        assert_eq!(reported.between(base, me, a), Some(15.0));
        assert_eq!(reported.between(base, b, a), Some(40.0));
        assert_eq!(reported.between(base, a, b), None, "b told nothing");
    }

    #[test]
    fn when_a_telling_is_older_than_fifteen_seconds_it_is_not_used() {
        let base = Instant::now();
        let (me, a) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut reported = Reported::new();
        reported.received(base, a, &LinkDelayNotice::of([(me, 15.0)]));

        assert_eq!(reported.between(at(15, base), me, a), Some(15.0));
        assert_eq!(reported.between(at(16, base), me, a), None);
    }

    #[test]
    fn when_an_app_lies_about_a_figure_it_is_not_taken() {
        let base = Instant::now();
        let (me, a) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut reported = Reported::new();
        let from_a_liar = LinkDelayNotice {
            links: vec![LinkDelay {
                peer: me,
                ms: 1.0e9,
            }],
        };

        reported.received(base, a, &from_a_liar);

        assert_eq!(reported.between(base, me, a), None);
    }
}
