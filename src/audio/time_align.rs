//! Lining up the voices of a recording or a stream in time.
//!
//! What a person hears of the others is played as it arrives, so that playing together stays as
//! quick as the line allows. Everyone's sound reaches a listener after a different delay, though:
//! the line to each of them, the buffer that holds each of them, and the devices each plays and
//! records with. Mixed as it arrives into one recording, a beat that was played together comes out
//! a few tens of milliseconds apart.
//!
//! The recording and streaming side therefore has a path of its own: each voice goes through a
//! [`AlignDelay`] that holds it back by how much earlier than the latest voice it arrives, and the
//! sum of the delayed voices is what is recorded. The monitor path is not touched.
//!
//! [`plan`] works out how long each voice is held back from what is known of the room: the delay
//! of every line, of every device, and which participant's beat the others are lined up to.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use uuid::Uuid;

use super::WIRE_CHANNELS;

/// A voice that reaches the listener later than this after the reference's beat is left out of
/// the lining up: it is a line that is failing, not a delay to line up to.
pub const MAX_ARRIVAL_MS: f64 = 1500.0;

/// The largest hand correction for one voice, either way.
pub const MAX_MANUAL_MS: f64 = 1000.0;

/// The most that can be added to every voice, as headroom.
pub const MAX_EXTRA_MS: f64 = 500.0;

/// The longest a voice is held back, whatever the plan asks for
pub const LONGEST_DELAY_MS: f64 = 2000.0;

/// A change of delay smaller than this is not followed (a figure that is only a little
/// different is the measurement moving, not the room).
pub const IGNORE_BELOW_MS: f64 = 2.0;

/// How fast the delay of a voice moves to a new figure: 1 ms for each second that passes. Slower
/// than this a person does not hear the pitch move; faster they might.
pub const SLEW_MS_PER_SECOND: f64 = 1.0;

/// A figure this much away from the delay in force is taken at once. A line that moves this much
/// has changed, and creeping to it would leave the voice out of line for minutes.
pub const JUMP_ABOVE_MS: f64 = 100.0;

/// A stereo delay line whose length can change without a click.
///
/// Audio goes in and comes out by the frame; what comes out is what went in `delay` ago. The
/// delay moves by [`SLEW_MS_PER_SECOND`] toward the target, reading between two stored frames, so
/// the sound is stretched or squeezed by a tenth of a percent rather than cut.
///
/// Allocates when made; [`AlignDelay::process`] allocates nothing and never waits, so it can run
/// on the output callback.
pub struct AlignDelay {
    /// Interleaved stereo frames, as a ring
    store: Vec<f32>,
    frames: usize,
    /// The frame the next one in is written to
    write: usize,
    /// The delay now, in frames
    delay: f64,
    /// The delay it is moving to, in frames
    target: f64,
    /// Whether a target has been set. The first one is taken at once.
    set: bool,
    /// How many frames have gone in since the line was made or restarted, up to its length
    filled: usize,
    /// The most the delay may be, in frames
    longest: f64,
    /// How far the delay moves in a frame, in frames
    slew_per_frame: f64,
    /// Below this the target does not move, in frames
    ignore_below: f64,
    /// Above this the delay is moved at once, in frames
    jump_above: f64,
}

impl AlignDelay {
    /// A line that holds back by up to `longest_ms`, in audio at `sample_rate`.
    pub fn new(sample_rate: u32, longest_ms: f64) -> Self {
        let rate = sample_rate.max(1) as f64;
        let longest = (longest_ms * rate / 1000.0).ceil().max(1.0);
        // Two spare frames: one for the frame that is being written and one for reading between
        let frames = longest as usize + 3;
        Self {
            store: vec![0.0; frames * WIRE_CHANNELS],
            frames,
            write: 0,
            delay: 0.0,
            target: 0.0,
            set: false,
            filled: 0,
            longest,
            slew_per_frame: SLEW_MS_PER_SECOND / 1000.0,
            ignore_below: IGNORE_BELOW_MS * rate / 1000.0,
            jump_above: JUMP_ABOVE_MS * rate / 1000.0,
        }
    }

    /// A line that holds back by up to the most [`plan`] can ask for.
    pub fn for_plan(sample_rate: u32) -> Self {
        Self::new(sample_rate, LONGEST_DELAY_MS)
    }

    /// Where the delay is to be, in milliseconds.
    ///
    /// The first figure is taken at once. A later one is followed only if it is [`IGNORE_BELOW_MS`]
    /// or more from the figure before, and then by [`SLEW_MS_PER_SECOND`], or at once when it is
    /// [`JUMP_ABOVE_MS`] or more away.
    pub fn set_target_ms(&mut self, sample_rate: u32, ms: f64) {
        self.set_target_frames(ms.max(0.0) * sample_rate as f64 / 1000.0);
    }

    /// Like [`AlignDelay::set_target_ms`], in frames
    pub fn set_target_frames(&mut self, frames: f64) {
        let wanted = frames.clamp(0.0, self.longest);
        if !self.set {
            self.set = true;
            self.delay = wanted;
            self.target = wanted;
            return;
        }
        // A figure close to the one the delay is moving to is the measurement moving
        if (wanted - self.target).abs() < self.ignore_below {
            return;
        }
        if (wanted - self.delay).abs() >= self.jump_above {
            self.delay = wanted;
        }
        self.target = wanted;
    }

    /// Forgets what is held and the figure the delay stood at, for a line that was not being fed
    /// and is to be again: the first figure is taken at once and nothing old is played.
    pub fn restart(&mut self) {
        self.set = false;
        self.filled = 0;
    }

    /// The delay in force, in milliseconds.
    pub fn delay_ms(&self, sample_rate: u32) -> f64 {
        self.delay * 1000.0 / sample_rate.max(1) as f64
    }

    /// Passes a run of interleaved stereo frames through: `out` gets what was `delay` ago.
    pub fn process(&mut self, input: &[f32], out: &mut [f32]) {
        let frames = (input.len().min(out.len())) / WIRE_CHANNELS;
        for frame in 0..frames {
            let base = self.write * WIRE_CHANNELS;
            self.store[base] = input[frame * WIRE_CHANNELS];
            self.store[base + 1] = input[frame * WIRE_CHANNELS + 1];

            if self.delay != self.target {
                let step = self.slew_per_frame;
                let gap = self.target - self.delay;
                self.delay = if gap.abs() <= step {
                    self.target
                } else {
                    self.delay + step.copysign(gap)
                };
            }

            // The frame `delay` before this one
            self.filled = (self.filled + 1).min(self.frames);
            let whole = self.delay.floor();
            let needed = whole as usize + 1 + usize::from(self.delay > whole);
            if needed > self.filled {
                // What it would play is from before the line was fed
                out[frame * WIRE_CHANNELS] = 0.0;
                out[frame * WIRE_CHANNELS + 1] = 0.0;
                self.write = (self.write + 1) % self.frames;
                continue;
            }
            let part = (self.delay - whole) as f32;
            let newer = (self.write + self.frames - whole as usize) % self.frames;
            let older = (newer + self.frames - 1) % self.frames;
            for channel in 0..WIRE_CHANNELS {
                let near = self.store[newer * WIRE_CHANNELS + channel];
                out[frame * WIRE_CHANNELS + channel] = if part == 0.0 {
                    near
                } else {
                    let far = self.store[older * WIRE_CHANNELS + channel];
                    near + (far - near) * part
                };
            }
            self.write = (self.write + 1) % self.frames;
        }
    }
}

/// The switch and the delay of this app's own voice, shared between whoever decides and the
/// output callback that holds the voices back.
#[derive(Debug, Default)]
pub struct Alignment {
    on: AtomicBool,
    /// How long this app's own voice is held back, in microseconds
    own_us: AtomicU32,
}

impl Alignment {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn set_on(&self, on: bool) {
        self.on.store(on, Ordering::Relaxed);
    }

    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }

    pub fn set_own_delay_ms(&self, ms: f64) {
        self.own_us.store(ms_to_us(ms), Ordering::Relaxed);
    }

    pub fn own_delay_ms(&self) -> f64 {
        self.own_us.load(Ordering::Relaxed) as f64 / 1000.0
    }
}

/// Milliseconds as the microseconds an atomic holds, within [`LONGEST_DELAY_MS`]
pub fn ms_to_us(ms: f64) -> u32 {
    (ms.clamp(0.0, LONGEST_DELAY_MS) * 1000.0).round() as u32
}

/// Whose beat the others are lined up to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reference {
    /// Nobody: the voices are not lined up
    Nobody,
    /// This app's own player
    Myself,
    /// The player of this participant, such as the one who plays the backing
    Peer(Uuid),
}

/// What is known of one other participant's voice
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct VoiceFacts {
    /// How long their sound takes to reach this app: the line and the buffer that holds it
    pub to_me_ms: Option<f64>,
    /// How long the reference's sound takes to reach them, as they measure it
    pub from_reference_ms: Option<f64>,
    /// The delay of their audio devices
    pub device_ms: Option<f64>,
    /// A correction by hand, added to when they are heard. Positive holds them back more.
    pub manual_ms: f64,
}

/// What is known of the room, for [`plan`]
#[derive(Debug, Clone, PartialEq)]
pub struct Room {
    pub reference: Reference,
    /// The delay of this app's own devices
    pub own_device_ms: Option<f64>,
    /// A correction by hand for this app's own voice
    pub own_manual_ms: f64,
    /// The headroom added to every voice, in ms
    pub extra_ms: f64,
    pub voices: HashMap<Uuid, VoiceFacts>,
}

/// How long each voice is held back
#[derive(Debug, Clone, PartialEq)]
pub struct Plan {
    /// This app's own voice. `None` when it is left out.
    pub own_ms: Option<f64>,
    /// Each voice. `None` when it is left out of the lining up (nothing is known to line it up
    /// by, or it arrives too late), and then it is held back by the headroom only.
    pub voices: HashMap<Uuid, Option<f64>>,
    /// The headroom, which a voice that is left out is held back by
    pub extra_ms: f64,
    /// The latest arrival, which every other voice is held back to. `None` when nobody is lined up.
    pub latest_ms: Option<f64>,
}

impl Plan {
    /// A plan that holds nobody back
    pub fn none() -> Self {
        Self {
            own_ms: None,
            voices: HashMap::new(),
            extra_ms: 0.0,
            latest_ms: None,
        }
    }

    /// What the delay of the voice of `peer` is, left out or not
    pub fn voice_ms(&self, peer: &Uuid) -> f64 {
        self.voices
            .get(peer)
            .copied()
            .flatten()
            .unwrap_or(self.extra_ms)
    }

    /// What the delay of this app's own voice is
    pub fn own_voice_ms(&self) -> f64 {
        self.own_ms.unwrap_or(self.extra_ms)
    }
}

fn usable(arrival: f64) -> Option<f64> {
    (arrival.is_finite() && (0.0..=MAX_ARRIVAL_MS).contains(&arrival)).then_some(arrival)
}

/// Works out how long each voice is held back so that a beat the reference plays comes out
/// together in what is recorded.
///
/// With the beat at 0 where the reference plays it, a voice reaches this app:
///
/// - the reference's own: after the line from them to here
/// - this app's own, when the reference is another participant: after that line and the delay of
///   its own devices (it hears the beat, then plays, then the microphone takes it in)
/// - this app's own, when the reference is itself: after the delay of its own devices
/// - anyone else: after the line from the reference to them, their devices, and the line from
///   them to here
///
/// Each is held back by how much sooner it arrives than the latest, so that all come out at the
/// time of the latest.
pub fn plan(room: &Room) -> Plan {
    if room.reference == Reference::Nobody {
        return Plan::none();
    }
    let extra = room.extra_ms.clamp(0.0, MAX_EXTRA_MS);

    let own = match room.reference {
        Reference::Nobody => None,
        Reference::Myself => room.own_device_ms,
        Reference::Peer(reference) => room
            .voices
            .get(&reference)
            .and_then(|facts| facts.to_me_ms)
            .zip(room.own_device_ms)
            .map(|(line, device)| line + device),
    }
    .and_then(usable)
    .map(|arrival| arrival + room.own_manual_ms.clamp(-MAX_MANUAL_MS, MAX_MANUAL_MS));

    let mut arrivals: HashMap<Uuid, Option<f64>> = HashMap::new();
    for (peer, facts) in &room.voices {
        let arrival = if room.reference == Reference::Peer(*peer) {
            facts.to_me_ms
        } else {
            facts
                .from_reference_ms
                .zip(facts.device_ms)
                .zip(facts.to_me_ms)
                .map(|((from, device), to)| from + device + to)
        };
        arrivals.insert(
            *peer,
            arrival
                .and_then(usable)
                .map(|arrival| arrival + facts.manual_ms.clamp(-MAX_MANUAL_MS, MAX_MANUAL_MS)),
        );
    }

    let latest =
        arrivals.values().flatten().copied().chain(own).fold(
            None,
            |latest: Option<f64>, arrival| {
                Some(latest.map_or(arrival, |latest| latest.max(arrival)))
            },
        );
    let Some(latest) = latest else {
        return Plan {
            extra_ms: extra,
            ..Plan::none()
        };
    };

    Plan {
        own_ms: own.map(|arrival| extra + latest - arrival),
        voices: arrivals
            .into_iter()
            .map(|(peer, arrival)| (peer, arrival.map(|arrival| extra + latest - arrival)))
            .collect(),
        extra_ms: extra,
        latest_ms: Some(latest),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    fn id(n: u128) -> Uuid {
        Uuid::from_u128(n)
    }

    fn ramp(frames: usize, from: usize) -> Vec<f32> {
        (0..frames)
            .flat_map(|i| {
                let v = (from + i) as f32;
                [v, -v]
            })
            .collect()
    }

    #[test]
    fn when_the_delay_is_whole_frames_the_sound_comes_out_that_many_frames_later() {
        let mut line = AlignDelay::new(RATE, 100.0);
        line.set_target_frames(10.0);
        let input = ramp(64, 1);
        let mut out = vec![0.0; input.len()];

        line.process(&input, &mut out);

        for frame in 0..64 {
            let expected = if frame < 10 {
                0.0
            } else {
                (frame - 10 + 1) as f32
            };
            assert_eq!(out[frame * 2], expected, "frame {frame}");
            assert_eq!(out[frame * 2 + 1], -expected, "frame {frame}");
        }
    }

    #[test]
    fn when_the_delay_is_nothing_the_sound_comes_out_as_it_went_in() {
        let mut line = AlignDelay::new(RATE, 100.0);
        line.set_target_ms(RATE, 0.0);
        let input = ramp(32, 5);
        let mut out = vec![0.0; input.len()];

        line.process(&input, &mut out);

        assert_eq!(out, input);
    }

    #[test]
    fn when_a_run_is_cut_into_pieces_the_sound_is_the_same_as_when_it_is_not() {
        let mut whole = AlignDelay::new(RATE, 100.0);
        let mut pieces = AlignDelay::new(RATE, 100.0);
        whole.set_target_ms(RATE, 3.0);
        pieces.set_target_ms(RATE, 3.0);
        let input = ramp(480, 0);
        let mut out_whole = vec![0.0; input.len()];
        let mut out_pieces = vec![0.0; input.len()];

        whole.process(&input, &mut out_whole);
        for (chunk_in, chunk_out) in input.chunks(2 * 37).zip(out_pieces.chunks_mut(2 * 37)) {
            pieces.process(chunk_in, chunk_out);
        }

        assert_eq!(out_whole, out_pieces);
    }

    #[test]
    fn when_the_target_moves_a_little_the_delay_stays_where_it_is() {
        let mut line = AlignDelay::new(RATE, 500.0);
        line.set_target_ms(RATE, 40.0);

        line.set_target_ms(RATE, 40.0 + IGNORE_BELOW_MS * 0.9);

        let mut out = vec![0.0; 2 * 4800];
        line.process(&vec![0.0; 2 * 4800], &mut out);
        assert!((line.delay_ms(RATE) - 40.0).abs() < 1e-9);
    }

    #[test]
    fn when_the_target_moves_by_ten_milliseconds_the_delay_creeps_there_one_millisecond_a_second() {
        let mut line = AlignDelay::new(RATE, 500.0);
        line.set_target_ms(RATE, 40.0);
        line.set_target_ms(RATE, 50.0);
        let second = vec![0.0; 2 * RATE as usize];
        let mut out = vec![0.0; second.len()];

        line.process(&second, &mut out);
        assert!(
            (line.delay_ms(RATE) - 41.0).abs() < 0.01,
            "after 1 s: {}",
            line.delay_ms(RATE)
        );
        for _ in 0..9 {
            line.process(&second, &mut out);
        }
        assert!(
            (line.delay_ms(RATE) - 50.0).abs() < 0.01,
            "after 10 s: {}",
            line.delay_ms(RATE)
        );
        line.process(&second, &mut out);
        assert!((line.delay_ms(RATE) - 50.0).abs() < 0.01, "and stays");
    }

    #[test]
    fn when_the_target_is_far_from_the_delay_it_is_taken_at_once() {
        let mut line = AlignDelay::new(RATE, 500.0);
        line.set_target_ms(RATE, 40.0);

        line.set_target_ms(RATE, 40.0 + JUMP_ABOVE_MS);

        assert!((line.delay_ms(RATE) - (40.0 + JUMP_ABOVE_MS)).abs() < 1e-9);
    }

    #[test]
    fn when_the_delay_creeps_a_steady_tone_comes_out_without_a_step() {
        // A tone with a delay that is moving must not jump from one sample to the next by more
        // than the tone itself does
        let mut line = AlignDelay::new(RATE, 500.0);
        line.set_target_ms(RATE, 20.0);
        line.set_target_ms(RATE, 60.0);
        let tone: Vec<f32> = (0..RATE as usize)
            .flat_map(|i| {
                let s = (i as f32 * 2.0 * std::f32::consts::PI * 440.0 / RATE as f32).sin();
                [s, s]
            })
            .collect();
        let mut out = vec![0.0; tone.len()];

        line.process(&tone, &mut out);

        let biggest_step = out[2 * 4800..]
            .chunks(2)
            .zip(out[2 * 4800 + 2..].chunks(2))
            .map(|(a, b)| (b[0] - a[0]).abs())
            .fold(0.0f32, f32::max);
        // 440 Hz at full scale moves at most 2π·440/48000 ≈ 0.058 a sample
        assert!(biggest_step < 0.06, "the largest step was {biggest_step}");
    }

    fn voice(to_me: f64, from_reference: f64, device: f64) -> VoiceFacts {
        VoiceFacts {
            to_me_ms: Some(to_me),
            from_reference_ms: Some(from_reference),
            device_ms: Some(device),
            manual_ms: 0.0,
        }
    }

    fn room(reference: Reference, own_device_ms: f64, voices: &[(Uuid, VoiceFacts)]) -> Room {
        Room {
            reference,
            own_device_ms: Some(own_device_ms),
            own_manual_ms: 0.0,
            extra_ms: 0.0,
            voices: voices.iter().copied().collect(),
        }
    }

    #[test]
    fn when_nobody_is_the_reference_nobody_is_held_back() {
        let plan = plan(&room(
            Reference::Nobody,
            10.0,
            &[(id(1), voice(20.0, 20.0, 5.0))],
        ));

        assert_eq!(plan, Plan::none());
    }

    #[test]
    fn when_this_app_is_the_reference_each_other_voice_arrives_after_a_round_trip_and_their_devices(
    ) {
        // Me → a 10, a → me 12, a's devices 20: a's answer to my beat reaches me at 42.
        // Me → b 30, b → me 28, b's devices 5: 63. My own: my devices 8.
        let plan = plan(&room(
            Reference::Myself,
            8.0,
            &[
                (id(1), voice(12.0, 10.0, 20.0)),
                (id(2), voice(28.0, 30.0, 5.0)),
            ],
        ));

        assert_eq!(plan.latest_ms, Some(63.0));
        assert_eq!(plan.voices[&id(2)], Some(0.0));
        assert_eq!(plan.voices[&id(1)], Some(63.0 - 42.0));
        assert_eq!(plan.own_ms, Some(63.0 - 8.0));
    }

    #[test]
    fn when_another_participant_is_the_reference_their_voice_arrives_by_the_line_alone() {
        // r → me 15. a: r → a 25, a's devices 10, a → me 20: 55. My own: 15 + my devices 6.
        let reference = id(9);
        let plan = plan(&room(
            Reference::Peer(reference),
            6.0,
            &[
                (reference, voice(15.0, 0.0, 0.0)),
                (id(1), voice(20.0, 25.0, 10.0)),
            ],
        ));

        assert_eq!(plan.latest_ms, Some(55.0));
        assert_eq!(plan.voices[&reference], Some(55.0 - 15.0));
        assert_eq!(plan.voices[&id(1)], Some(0.0));
        assert_eq!(plan.own_ms, Some(55.0 - 21.0));
    }

    #[test]
    fn when_a_voice_is_not_measured_yet_it_is_left_out_and_held_back_by_the_headroom_only() {
        let mut facts = voice(20.0, 20.0, 5.0);
        facts.device_ms = None;
        let mut asked = room(
            Reference::Myself,
            8.0,
            &[(id(1), facts), (id(2), voice(10.0, 10.0, 5.0))],
        );
        asked.extra_ms = 7.0;

        let plan = plan(&asked);

        assert_eq!(plan.voices[&id(1)], None);
        assert_eq!(plan.voice_ms(&id(1)), 7.0);
        assert_eq!(plan.voices[&id(2)], Some(7.0));
    }

    #[test]
    fn when_a_voice_arrives_later_than_the_limit_it_is_left_out_of_what_the_others_line_up_to() {
        let plan = plan(&room(
            Reference::Myself,
            8.0,
            &[
                (id(1), voice(900.0, 900.0, 5.0)),
                (id(2), voice(10.0, 10.0, 5.0)),
            ],
        ));

        assert_eq!(plan.voices[&id(1)], None);
        assert_eq!(plan.latest_ms, Some(25.0));
        assert_eq!(plan.voices[&id(2)], Some(0.0));
    }

    #[test]
    fn when_a_voice_is_corrected_by_hand_it_is_held_back_as_if_it_arrived_that_much_later() {
        let mut late = voice(10.0, 10.0, 0.0);
        late.manual_ms = 30.0;
        let plan = plan(&room(
            Reference::Myself,
            0.0,
            &[(id(1), late), (id(2), voice(20.0, 20.0, 0.0))],
        ));

        // Arrivals: 1 → 20 + 30 = 50; 2 → 40; mine → 0
        assert_eq!(plan.voices[&id(1)], Some(0.0));
        assert_eq!(plan.voices[&id(2)], Some(10.0));
        assert_eq!(plan.own_ms, Some(50.0));
    }
}
