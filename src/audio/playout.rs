//! Play-out buffer: the one place received audio waits for its turn.
//!
//! The output callback reads from this buffer directly, at the device's clock.
//! That is what makes the configured delay the *actual* delay:
//!
//! - frames wait here, in sequence order, until their turn comes, so a late or
//!   reordered packet can still land in its slot;
//! - nothing sits in a second queue behind it, so the delay the app reports is
//!   the delay the listener hears;
//! - no worker thread has to be woken on time, because the thread that already
//!   runs at the audio clock does the reading.
//!
//! The previous design had two stages - a jitter buffer drained by a polling
//! loop into a playback FIFO - which moved frames out of the jitter buffer
//! before their play time and so gave up the reordering protection the depth
//! was supposed to buy.
//!
//! # Changing the delay while playing
//!
//! Moving the target while audio is playing moves what is held:
//! raising it inserts silence and does not advance the play position, so the
//! frames that arrive meanwhile become the extra delay; lowering it discards
//! frames from the play position until the buffer holds no more than the new
//! target. [`PlayoutBuffer::adapt`] moves the target from the loss rate and
//! [`PlayoutBuffer::set_delay`] moves it because the user chose a preset.
//!
//! # Holding no more than the target
//!
//! What is held only ever grows by itself: a read that finds nothing waits
//! without moving the play position, and a device that reads late lets frames
//! pile up, and neither gives the frames back. So the shallowest the buffer got
//! over a stretch of reads is watched, and when even that was deeper than the
//! target asks for, the extra is discarded from the play position in one skip.
//! A buffer that dipped to the target in that stretch needed what it
//! held, and keeps it.
//!
//! # Real-time discipline
//!
//! The reader runs in the audio callback, so `read_into` allocates nothing and
//! never blocks: slots are preallocated and concealment writes into the
//! caller's buffer. Callers share the buffer through a mutex and use
//! `try_lock` on the reader side; a contended frame is concealed rather than
//! waited for, which costs one frame and cannot invert priorities.

use std::time::Duration;

use super::conceal::Concealer;
use super::depth_rate::DepthRate;
use super::plc::PcmPlc;

/// How often [`super::ReceivePath::adapt`] is called. One second is the
/// window each decision judges, and ten of them in a row are needed to give
/// a frame back.
pub const ADAPT_INTERVAL: Duration = Duration::from_secs(1);

/// Share of reads over an adaptation window that found their frame missing
/// (concealed or starved) above which the delay grows. One in a hundred is
/// already a gap every 1.3 seconds at 64-sample frames, and every gap is heard.
const GROW_ABOVE_MISS_RATE: f32 = 0.01;
/// Share of missing frames below which the window counts as clean: not one
/// missing frame in a window of up to a thousand reads.
const SHRINK_BELOW_MISS_RATE: f32 = 0.001;
/// Clean windows in a row before the delay gives a frame back. With a
/// one-second timer that is ten seconds.
const CLEAN_WINDOWS_BEFORE_SHRINK: u32 = 10;
/// A grow within this many windows of a shrink means the shrink was wrong.
const BOUNCE_WITHIN_WINDOWS: u32 = 3;
/// The clean stretch a shrink asks for at most, after it has been wrong
/// repeatedly: eighty seconds.
const MAX_CLEAN_WINDOWS_BEFORE_SHRINK: u32 = 80;
/// Fewest frames a window needs before its loss rate means anything.
const MIN_ADAPT_WINDOW_FRAMES: u64 = 20;
/// Reads over which the buffer's shallowest moment is remembered. About two
/// thirds of a second at 64-sample frames and 48 kHz.
const DEPTH_WINDOW_READS: u32 = 500;
/// How many frames deeper than the target the buffer must have stayed, at its
/// shallowest, over a whole window before the extra is thrown away. One frame
/// is the playing phase: the count moves by one as a frame arrives and is
/// read. Two means the buffer never needed what it held.
const TRIM_WHEN_EXCESS_AT_LEAST: u32 = 2;
/// Reads in a row that found nothing after which the sender is taken to be
/// silent - muted, or gone - rather than late. About half a second at
/// 64-sample frames and 48 kHz. Those reads say nothing about the link, so
/// adaptation does not count them, and the first frame after them starts the
/// buffer again at the delay it had.
const SILENT_AFTER_STARVED_READS: u32 = 375;
/// How many sample frames beyond its target the buffer may hold before the extra
/// is thrown away in one skip instead of being given back by playing faster.
/// Ten milliseconds at 48 kHz: what playing at the fastest rate the
/// receive path allows gives back in under ten seconds.
const GIVE_BACK_BY_RATE_UP_TO_SAMPLE_FRAMES: usize = 480;

/// The longest delay adaptation may choose, in samples per channel: 5120, 107 ms
/// at 48 kHz. Adaptation only reaches it on a link whose frames keep arriving
/// after their turn.
const MAX_ADAPTIVE_DELAY_SAMPLES: usize = 5120;
/// ... and in frames, so the slot ring stays within what a peer's packets can
/// be told apart by (`peer_buffer::ring_frames` at 48 kHz).
const MAX_ADAPTIVE_DELAY_FRAMES: usize = 128;

/// Seconds without a missing frame after which an automatic grant gives a tenth
/// of its delay back.
const GRANT_CLEAN_SECS: f32 = 15.0;

/// What a participant asked this buffer to hold, in frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Grant {
    /// The longest delay the grant asks for
    pub cap_frames: u32,
    /// How far an automatic grant raises its delay at a time
    pub step_frames: u32,
    /// The shortest delay an automatic grant comes down to
    pub min_frames: u32,
    /// Missing frames a second the grant lets pass before its delay is
    /// raised, in tenths
    pub tolerance_tenths: u32,
    /// Whether the delay follows the link between `min_frames` and
    /// `cap_frames`; otherwise it is `cap_frames`
    pub auto: bool,
}

/// How the buffer is sized and how long it holds audio back.
///
/// The bounds decide how the delay behaves once [`PlayoutBuffer::adapt`] runs:
///
/// | Bounds | Behaviour |
/// |--------|-----------|
/// | `target = 0` | passthrough - the first frame plays as soon as it arrives |
/// | `min == max` | fixed - adaptation cannot move the delay (passthrough is) |
/// | `min < max` | adaptive - adaptation moves the delay between the two |
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlayoutConfig {
    /// Samples per frame, counting every channel (interleaved).
    pub frame_samples: usize,
    /// How many frames to keep ahead of playback. 0 is passthrough: the first
    /// frame plays as soon as it arrives (zero-latency).
    pub target_delay_frames: u32,
    /// Lowest delay adaptation may choose.
    pub min_delay_frames: u32,
    /// Highest delay adaptation may choose, and what sizes the slot ring.
    pub max_delay_frames: u32,
}

impl PlayoutConfig {
    /// Settings for a stream that is asked to hold `target_delay_frames`.
    ///
    /// This is what the receive path uses, so the delay a preset asks for is
    /// held here and nowhere else. Passthrough is fixed at zero:
    /// adaptation must not quietly give up the 0ms promise. Buffered
    /// delays keep at least one frame of protection and may grow to twice the
    /// target plus two, or to [`MAX_ADAPTIVE_DELAY_SAMPLES`] when that is more
    /// (about 107 ms at 48 kHz, so a link that jitters by 25 ms is covered).
    pub fn for_delay(frame_samples: usize, target_delay_frames: u32) -> Self {
        let samples_per_channel = (frame_samples / super::stream::WIRE_CHANNELS).max(1);
        let widest_in_time = (MAX_ADAPTIVE_DELAY_SAMPLES / samples_per_channel)
            .min(MAX_ADAPTIVE_DELAY_FRAMES) as u32;
        Self {
            frame_samples,
            target_delay_frames,
            min_delay_frames: if target_delay_frames == 0 { 0 } else { 1 },
            max_delay_frames: if target_delay_frames == 0 {
                0
            } else {
                (target_delay_frames * 2 + 2).max(widest_in_time)
            },
        }
    }

    /// Slots the ring needs to hold `ring_delay_frames` of delay plus room for
    /// frames that arrive early, with a floor so a passthrough buffer can still
    /// reorder a little.
    fn capacity_frames(ring_delay_frames: u32) -> usize {
        ((ring_delay_frames as usize) * 2 + 2).max(4)
    }

    /// How large a slot has to be: [`widest_frame_samples`].
    fn slot_samples(&self) -> usize {
        widest_frame_samples(self.frame_samples)
    }
}

/// Interleaved samples in the longest frame a peer sends: what fits in one
/// audio packet. A frame that does not fit is cut into packets on frame
/// boundaries, and each packet is played as a frame of its own.
pub const WIDEST_PACKET_SAMPLES: usize =
    crate::protocol::MAX_PAYLOAD_SIZE / super::codec::PCM_BYTES_PER_SAMPLE;

/// How many samples the longest frame held by a buffer of `frame_samples`
/// frames can have, which is what a slot holds and what a reader's buffer has
/// to take.
///
/// A peer's frame is as long as the buffer size *its* app runs at, not ours,
/// up to what a packet carries. A peer running at another sample rate is
/// resampled before it gets here, and a rate conversion does not produce a
/// whole number of frames: 44.1k to 48k is 1.088 frames' worth, 44.1k to 96k
/// is 2.18. Frames are therefore stored at whatever length they are - padding
/// or truncating them to a fixed size would add or remove samples, which is
/// what changes pitch. The headroom covers the widest conversion the app
/// offers (44100 -> 96000) with room to spare.
pub fn widest_frame_samples(frame_samples: usize) -> usize {
    frame_samples.max(WIDEST_PACKET_SAMPLES) * 3
}

/// What a read produced, and how much of the caller's buffer it filled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayoutRead {
    pub result: PlayoutResult,
    /// Samples written to the caller's buffer.
    pub samples: usize,
}

/// What a read produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlayoutResult {
    /// The frame that was due had arrived.
    Played { sequence: u32 },
    /// It had not, and a later one proves it will not be used: concealed.
    Concealed { sequence: u32 },
    /// Not enough audio buffered to start yet. The output is silence.
    Priming,
    /// The delay is being raised: this read is silence and the play position
    /// stays where it is, so the frames that arrive meanwhile add to the
    /// delay. Not an underrun and not a loss.
    Padded,
    /// Playing, but the frame that is due has not arrived and nothing after it
    /// has either - the sender is simply not ahead of us. The output is
    /// silence and the stream position stays where it is.
    Starved,
}

/// What happened to a frame handed to the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteOutcome {
    /// Stored, waiting for its turn.
    Accepted,
    /// Its turn had already passed; dropped.
    Late,
    /// Already held; ignored.
    Duplicate,
    /// So far from the current sequence that the stream must have restarted.
    /// The buffer resynchronised to it.
    Resynced,
    /// Wrong length for the configured frame; dropped.
    WrongLength,
}

/// Counters for the UI and for the quality logic.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlayoutStats {
    pub frames_written: u64,
    pub frames_played: u64,
    pub frames_concealed: u64,
    pub frames_late: u64,
    /// Reads that found nothing at or after the frame due and played silence
    /// (`PlayoutResult::Starved`), while playing.
    pub frames_starved: u64,
    pub resyncs: u64,
    /// Frames discarded because the buffer held more than the target for a
    /// whole depth window, or because the target was lowered.
    pub frames_trimmed: u64,
    /// Concealed frames, and starved reads, that were filled with sound continuing what was
    /// heard instead of a repeat of the last frame or silence.
    pub frames_filled: u64,
    /// How far, in frames, the stream jumped at the last resynchronisation.
    pub last_resync_distance: u32,
}

/// One slot of the ring.
struct Slot {
    /// Sequence the samples belong to, or `None` when the slot is free.
    sequence: Option<u32>,
    /// Allocated for one nominal frame and grown by [`PlayoutBuffer::store`]
    /// the first time a longer (resampled) frame lands here, never past the
    /// slot size. Only `len` samples are meaningful.
    samples: Vec<f32>,
    /// How many samples this frame actually holds - resampling makes that
    /// vary from frame to frame.
    len: usize,
}

struct ShrinkBackoff {
    /// Consecutive adaptation windows with almost no missing frame.
    clean_windows: u32,
    /// Clean windows in a row the next shrink waits for. Doubles when a shrink
    /// is followed by a grow within [`BOUNCE_WITHIN_WINDOWS`].
    shrink_after_windows: u32,
    /// Windows since the last shrink, while a grow would still show it wrong.
    windows_since_shrink: Option<u32>,
}

impl ShrinkBackoff {
    fn new() -> Self {
        Self {
            clean_windows: 0,
            shrink_after_windows: CLEAN_WINDOWS_BEFORE_SHRINK,
            windows_since_shrink: None,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

/// Received audio, waiting for the output callback to take it.
pub struct PlayoutBuffer {
    slots: Vec<Slot>,
    config: PlayoutConfig,
    /// Delay in force now: the longer of `own_target_frames` and `floor_frames`.
    target_delay_frames: u32,
    /// The delay this buffer chooses for itself - adaptation moves it between
    /// min and max - or the one the user pinned it to.
    own_target_frames: u32,
    /// The delay the user pinned this buffer to; adaptation leaves it alone.
    pinned_frames: Option<u32>,
    /// What a participant asked this buffer to hold at least, and the delay
    /// that asks for now.
    grant: Option<Grant>,
    floor_frames: u32,
    /// Seconds without a missing frame while an automatic grant is in force
    grant_clean_secs: f32,
    /// Seconds since adaptation last judged a window
    adapt_elapsed_secs: f32,
    /// Largest `max_delay_frames` the ring was sized for. `set_delay` may move
    /// to any delay up to it without allocating.
    ring_delay_frames: u32,
    /// The ring is sized for more than the longest delay a preset adapts to,
    /// so that a delay the user chose fits. A sequence this far from the one
    /// being played is taken for a restarted stream, and that distance must not
    /// grow with the room the ring was given: it is what the ring
    /// would have been for this delay.
    resync_basis_frames: u32,
    /// Frames still to add (positive) or remove (negative) so that what is
    /// held catches up with `target_delay_frames`. Only meaningful
    /// while playing.
    pending_shift: i32,
    /// Played, concealed and starved reads at the last adaptation window.
    adapt_seen: u64,
    /// Concealed and starved reads at the last adaptation window.
    adapt_missed: u64,
    /// Reads that came too early for a frame that was on its way, at the last
    /// adaptation window: the running total of `late_reads`.
    adapt_late: u64,
    /// Frames that arrived after their turn, plus reads that starved and then
    /// got the very frame they had waited for. A longer delay would have
    /// covered each of them; a frame the line dropped is not among them.
    late_reads: u64,
    /// Starved reads in a row since a frame last played or was concealed.
    starved_streak: u32,
    /// Starved reads that adaptation leaves out because they were part of a
    /// streak of [`SILENT_AFTER_STARVED_READS`] or more.
    silent_reads: u64,
    shrink: ShrinkBackoff,
    /// How fast to play so the buffer holds its target, once switched on
    /// ([`Self::follow_depth_by_rate`]), and the channels its frames are
    /// interleaved in
    depth_rate: Option<(DepthRate, usize)>,
    /// The rate it asks for now, in parts per million
    rate_ppm: f32,
    /// Fewest frames held at any read of the current depth window.
    depth_window_min: usize,
    /// Reads made in the current depth window.
    depth_window_reads: u32,
    /// Sequence the next read will play.
    play_sequence: Option<u32>,
    /// Whether enough has been buffered to start.
    playing: bool,
    plc: PcmPlc,
    /// Fills gaps with sound that continues what was heard, once switched on
    /// ([`Self::enable_waveform_concealment`]); the plain repeat-and-fade of `plc` otherwise.
    concealer: Option<Concealer>,
    /// Whether a starved read is answered with a prediction of the sound from what was heard,
    /// rather than with silence ([`Self::set_starved_prediction`]).
    predict_starved: bool,
    /// Length of the last frame played, so concealment lasts as long as the
    /// audio it stands in for.
    last_len: usize,
    stats: PlayoutStats,
}

impl PlayoutBuffer {
    pub fn new(config: PlayoutConfig) -> Self {
        let ring_delay_frames = config.max_delay_frames;
        Self::with_ring_for(config, ring_delay_frames)
    }

    /// Like [`Self::new`], with a ring big enough to hold delays up to
    /// `ring_delay_frames`, so [`Self::set_delay`] can move to any of them
    /// without allocating.
    pub fn with_ring_for(config: PlayoutConfig, ring_delay_frames: u32) -> Self {
        Self::with_ring_and_basis(config, ring_delay_frames, ring_delay_frames)
    }

    /// Like [`Self::with_ring_for`], with a ring that can hold up to
    /// `ring_delay_frames` of delay while a restarted stream is still told
    /// from a late one by the distance a ring for `resync_basis_frames` would
    /// have had.
    pub fn with_ring_and_basis(
        config: PlayoutConfig,
        ring_delay_frames: u32,
        resync_basis_frames: u32,
    ) -> Self {
        let ring_delay_frames = ring_delay_frames.max(config.max_delay_frames);
        let resync_basis_frames = resync_basis_frames
            .max(config.max_delay_frames)
            .min(ring_delay_frames);
        let capacity = PlayoutConfig::capacity_frames(ring_delay_frames);
        let frame_samples = config.frame_samples.max(1);
        // A slot starts at the nominal frame length. Sizing every slot for the
        // widest frame a conversion can produce would reserve three times the
        // longest packet in all of them for every peer, although frames that
        // long are rare; `store` grows a slot on first need instead.
        let slots = (0..capacity)
            .map(|_| Slot {
                sequence: None,
                samples: vec![0.0; frame_samples],
                len: 0,
            })
            .collect();

        // The PLC works in frames, and this buffer is interleaved, so it is
        // told one "channel" of `frame_samples` - fading applies per sample
        // either way.
        let plc = PcmPlc::new(frame_samples as u32, 1);

        Self {
            slots,
            target_delay_frames: config.target_delay_frames,
            own_target_frames: config.target_delay_frames,
            pinned_frames: None,
            grant: None,
            floor_frames: 0,
            grant_clean_secs: 0.0,
            adapt_elapsed_secs: 0.0,
            ring_delay_frames,
            resync_basis_frames,
            pending_shift: 0,
            adapt_seen: 0,
            adapt_missed: 0,
            adapt_late: 0,
            late_reads: 0,
            starved_streak: 0,
            silent_reads: 0,
            shrink: ShrinkBackoff::new(),
            depth_rate: None,
            rate_ppm: 0.0,
            depth_window_min: usize::MAX,
            depth_window_reads: 0,
            config,
            play_sequence: None,
            playing: false,
            plc,
            concealer: None,
            predict_starved: false,
            last_len: frame_samples,
            stats: PlayoutStats::default(),
        }
    }

    /// Switches on filling gaps with sound that continues what was heard, for
    /// interleaved frames of `channels` channels at `sample_rate`. Allocates, so it is done
    /// when the buffer is made, not from the audio callback.
    pub fn enable_waveform_concealment(&mut self, channels: usize, sample_rate: u32) {
        self.concealer = Some(Concealer::new(channels, sample_rate));
    }

    /// Chooses whether a read that finds nothing in the buffer at all is answered with a
    /// prediction of the sound from what was heard (on) or with silence (off, as before). Only
    /// has an effect once waveform concealment is on.
    pub fn set_starved_prediction(&mut self, on: bool) {
        self.predict_starved = on;
    }

    /// Goes back to the plain repeat-and-fade for concealment and silence for starved reads,
    /// to compare the two.
    pub fn disable_waveform_concealment(&mut self) {
        self.concealer = None;
    }

    /// Has the buffer ask, at every read, how much faster or slower than it was
    /// sent the audio should be played to bring what it holds to its target,
    /// for interleaved frames of `channels` channels at `sample_rate`.
    /// The caller plays at that rate ([`Self::rate_ppm`]). Without it, a buffer
    /// that holds too much gives the extra back in a skip, as before.
    /// Allocates nothing.
    pub fn follow_depth_by_rate(&mut self, channels: usize, sample_rate: u32) {
        self.depth_rate = Some((DepthRate::new(sample_rate), channels.max(1)));
        self.rate_ppm = 0.0;
    }

    /// Goes back to giving the extra back in a skip.
    pub fn stop_following_depth_by_rate(&mut self) {
        self.depth_rate = None;
        self.rate_ppm = 0.0;
    }

    /// How much faster (positive) or slower (negative) than it was sent the
    /// audio should be played now, in parts per million; 0 when the buffer is
    /// not following its depth by rate.
    pub fn rate_ppm(&self) -> f32 {
        self.rate_ppm
    }

    /// The depth the rate is worked out from, smoothed, in frames
    pub fn smoothed_depth(&self) -> Option<f32> {
        self.depth_rate
            .as_ref()
            .and_then(|(rate, _)| rate.smoothed())
    }

    /// Hands a decoded frame to the buffer. Called from the network side.
    pub fn write(&mut self, sequence: u32, samples: &[f32]) -> WriteOutcome {
        // Any length up to the slot size is fine: a resampled frame is not
        // the nominal length, and forcing it to be would change pitch.
        if samples.is_empty() || samples.len() > self.config.slot_samples() {
            return WriteOutcome::WrongLength;
        }

        // The sender was silent and has started again: wait for the delay to
        // build up before playing, as at the start, so the first frames after
        // a mute are not played with nothing behind them.
        if self.playing
            && self.starved_streak >= SILENT_AFTER_STARVED_READS
            && self
                .play_sequence
                .is_some_and(|next| sequence.wrapping_sub(next) as i32 >= 0)
        {
            self.resync_to(sequence);
        }

        match self.play_sequence {
            // Nothing has been seen yet: this frame is where playback starts.
            None => self.play_sequence = Some(sequence),
            Some(next) => {
                let distance = sequence.wrapping_sub(next) as i32;

                if distance.unsigned_abs() as usize >= self.resync_distance() {
                    // Too far from the current sequence to be a gap in the
                    // same stream - the peer restarted its numbering, or we
                    // ran past what it sent. Waiting for a sequence that will
                    // never come would be silence forever (a hole the first
                    // GUI audio path left open).
                    self.resync_to(sequence);
                    self.store(sequence, samples);
                    self.stats.resyncs += 1;
                    self.stats.last_resync_distance = distance.unsigned_abs();
                    self.stats.frames_written += 1;
                    return WriteOutcome::Resynced;
                }

                if distance == 0
                    && self.playing
                    && (1..SILENT_AFTER_STARVED_READS).contains(&self.starved_streak)
                {
                    // The frame the reads were waiting for: the gap they played
                    // was lateness, not loss
                    self.late_reads += u64::from(self.starved_streak);
                }

                if distance < 0 {
                    if self.playing {
                        // Its turn has passed. Dropping it is the only option:
                        // the listener has already heard that moment.
                        self.stats.frames_late += 1;
                        self.late_reads += 1;
                        return WriteOutcome::Late;
                    }
                    // Still priming, so an older frame simply moves the start
                    // back - a burst that arrived out of order still plays in
                    // order.
                    self.play_sequence = Some(sequence);
                }
            }
        }

        let slot = self.slot_for(sequence);
        if self.slots[slot].sequence == Some(sequence) {
            return WriteOutcome::Duplicate;
        }

        self.store(sequence, samples);
        self.stats.frames_written += 1;
        WriteOutcome::Accepted
    }

    /// Fills `out` with the next frame. Called from the audio callback.
    ///
    /// Allocation-free and non-blocking by construction: every buffer it
    /// touches was allocated up front.
    pub fn read_into(&mut self, out: &mut [f32]) -> PlayoutRead {
        // Silence of the length the stream is running at, so the device clock
        // keeps its cadence while nothing is ready.
        let silence = |out: &mut [f32], len: usize| {
            let len = len.min(out.len());
            out[..len].fill(0.0);
            PlayoutRead {
                result: PlayoutResult::Priming,
                samples: len,
            }
        };

        if !self.playing {
            // Start once the configured delay is buffered *plus* the frame
            // about to play, or the delay would come out a frame short.
            if self.ready_frames() as u32 <= self.target_delay_frames {
                return silence(out, self.last_len);
            }
            self.playing = true;
        }

        if self.pending_shift < 0 {
            self.trim_excess();
        }
        if self.pending_shift > 0 {
            self.pending_shift -= 1;
            if let Some(concealer) = self.concealer.as_mut() {
                concealer.interrupt();
            }
            let mut read = silence(out, self.last_len);
            read.result = PlayoutResult::Padded;
            return read;
        }

        let ready = self.ready_frames();
        self.watch_depth(ready);
        self.follow_depth(ready);

        let sequence = match self.play_sequence {
            Some(sequence) => sequence,
            None => return silence(out, self.last_len),
        };

        let slot = self.slot_for(sequence);
        if self.slots[slot].sequence != Some(sequence) && self.ready_frames() == 0 {
            // Nothing at or beyond the frame being waited for. Every buffered
            // frame is at or after `play_sequence` (older ones are refused as
            // late), so an empty buffer means no successor exists.
            //
            // Concealing here would step past a frame still in flight. The
            // reader runs on the device clock, so the position would pull a
            // frame further ahead of the sender on every read, every frame
            // would then arrive late, and the stream would not play again.
            // Waiting is the honest answer.
            let mut read = silence(out, self.last_len);
            read.result = PlayoutResult::Starved;
            self.stats.frames_starved += 1;
            if let Some(concealer) = self.concealer.as_mut() {
                // Only a stretch that is not yet taken for silence is predicted: a sender that
                // has muted must not leave an echo of its last words.
                concealer.note_read(true, self.last_len);
                if self.predict_starved && self.starved_streak < SILENT_AFTER_STARVED_READS {
                    let len = self.last_len.min(out.len());
                    if concealer.extrapolate(&mut out[..len]) {
                        self.stats.frames_filled += 1;
                        read.samples = len;
                    }
                }
            }
            self.starved_streak = self.starved_streak.saturating_add(1);
            if self.starved_streak == SILENT_AFTER_STARVED_READS {
                self.silent_reads += u64::from(SILENT_AFTER_STARVED_READS);
            } else if self.starved_streak > SILENT_AFTER_STARVED_READS {
                self.silent_reads += 1;
            }
            return read;
        }
        self.starved_streak = 0;
        self.play_sequence = Some(sequence.wrapping_add(1));

        if self.slots[slot].sequence == Some(sequence) {
            let len = self.slots[slot].len.min(out.len());
            out[..len].copy_from_slice(&self.slots[slot].samples[..len]);
            self.slots[slot].sequence = None;
            if let Some(concealer) = self.concealer.as_mut() {
                concealer.note_read(false, len);
                concealer.on_played(&mut out[..len]);
            }
            self.plc.store_frame(&out[..len]);
            self.last_len = len;
            self.stats.frames_played += 1;
            PlayoutRead {
                result: PlayoutResult::Played { sequence },
                samples: len,
            }
        } else {
            // Conceal for as long as the last frame lasted, so a loss does not
            // shift the timing of everything after it.
            let len = self.last_len.min(out.len());
            let mut filled = false;
            if let Some(concealer) = self.concealer.as_mut() {
                concealer.note_read(true, len);
                // The frame after the gap, if it is already here, shows what the fill has to
                // run into
                let following = sequence.wrapping_add(1);
                let next = &self.slots[following as usize % self.slots.len()];
                let next = (next.sequence == Some(following)).then(|| &next.samples[..next.len]);
                filled = concealer.fill_gap(&mut out[..len], next);
            }
            if filled {
                self.stats.frames_filled += 1;
            } else {
                self.plc.conceal_into(&mut out[..len]);
            }
            self.stats.frames_concealed += 1;
            PlayoutRead {
                result: PlayoutResult::Concealed { sequence },
                samples: len,
            }
        }
    }

    /// Frames currently waiting, which is the delay in force.
    pub fn ready_frames(&self) -> usize {
        self.slots
            .iter()
            .filter(|slot| slot.sequence.is_some())
            .count()
    }

    /// Delay the buffer is holding to, in frames.
    pub fn target_delay_frames(&self) -> u32 {
        self.target_delay_frames
    }

    /// Moves the delay this buffer chooses for itself, clamped to the
    /// configured range. Used by adaptation.
    ///
    /// While playing, what is held follows: see the module docs.
    pub fn set_target_delay_frames(&mut self, frames: u32) {
        let frames = frames.clamp(
            self.config.min_delay_frames,
            self.config
                .max_delay_frames
                .max(self.config.min_delay_frames),
        );
        self.own_target_frames = frames;
        self.apply_target();
    }

    /// Holds the delay at the longer of what the buffer chose and what a
    /// participant asked it to keep, moving what is held to it.
    fn apply_target(&mut self) {
        let frames = self
            .own_target_frames
            .max(self.floor_frames)
            .min(self.ring_delay_frames);
        if self.playing {
            let change = frames as i32 - self.target_delay_frames as i32;
            if change < 0 && self.pending_shift == 0 && self.rate_gives_back(-change as usize) {
                // A small step down is made by playing faster, not by a skip
                //
            } else {
                self.pending_shift += change;
            }
            if let Some((rate, _)) = self.depth_rate.as_mut() {
                rate.target_moved();
            }
            self.restart_depth_window();
        }
        self.target_delay_frames = frames;
    }

    /// Chooses a new delay - the user switched preset - and the range
    /// adaptation may move it in.
    ///
    /// Unlike [`Self::set_target_delay_frames`] this is not held to the range
    /// the buffer started with: leaving passthrough for a buffered preset, or
    /// the other way round, has to land on the delay that was asked for. The
    /// delay is also what [`Self::reset`] returns to. It is limited only by
    /// the ring, which was sized up front. A delay the user pinned for this
    /// participant stays.
    pub fn set_delay(&mut self, frames: u32) {
        let bounds = PlayoutConfig::for_delay(self.config.frame_samples, frames);
        self.config.min_delay_frames = bounds.min_delay_frames;
        self.config.max_delay_frames = bounds.max_delay_frames.min(self.ring_delay_frames);
        self.config.target_delay_frames = frames.min(self.config.max_delay_frames);
        self.shrink.reset();
        if self.pinned_frames.is_none() {
            self.set_target_delay_frames(self.config.target_delay_frames);
        }
    }

    /// Holds the delay at `frames` and stops adapting it: the user chose
    /// this participant's delay. Limited by the ring; returns the
    /// delay in force.
    pub fn pin_delay(&mut self, frames: u32) -> u32 {
        let frames = frames.min(self.ring_delay_frames);
        self.pinned_frames = Some(frames);
        self.own_target_frames = frames;
        self.apply_target();
        self.target_delay_frames
    }

    /// Goes back to the delay the preset asks for and to adapting it.
    pub fn unpin_delay(&mut self) {
        if self.pinned_frames.take().is_none() {
            return;
        }
        self.shrink.reset();
        self.set_target_delay_frames(self.config.target_delay_frames);
    }

    /// Whether the user pinned the delay.
    pub fn is_pinned(&self) -> bool {
        self.pinned_frames.is_some()
    }

    /// Sets what a participant asked this buffer to keep, or takes it away.
    /// Asking again with other terms keeps the delay an automatic
    /// grant had come to, within the new cap. Returns the delay it asks for
    /// now, in frames.
    pub fn set_grant(&mut self, grant: Option<Grant>) -> u32 {
        match grant {
            None => {
                self.floor_frames = 0;
                self.grant_clean_secs = 0.0;
            }
            Some(grant) => {
                let cap = grant.cap_frames.min(self.ring_delay_frames);
                let least = grant.min_frames.min(cap);
                self.floor_frames = if grant.auto {
                    let kept = if self.grant.is_some() {
                        self.floor_frames
                    } else {
                        least
                    };
                    kept.clamp(least, cap)
                } else {
                    cap
                };
            }
        }
        self.grant = grant;
        self.apply_target();
        self.floor_frames
    }

    /// The delay a participant's ask holds this buffer to at least, in frames;
    /// 0 without one.
    pub fn floor_frames(&self) -> u32 {
        self.floor_frames
    }

    /// Follows the link over the time since the last call: grows the delay
    /// after a stretch with missing frames, gives it back after a long clean
    /// one. Returns the new delay when it moved.
    ///
    /// A frame is missing when it was concealed (a later one had arrived) or
    /// when the read found the buffer empty and played silence (`Starved`).
    /// Both are heard as a gap. Starved reads count because a frame that is
    /// merely late - the common case on Wi-Fi - starves the read and is never
    /// concealed, so leaving them out let a link drop a frame in a hundred
    /// without the delay ever moving.
    ///
    /// Starved reads in a run of [`SILENT_AFTER_STARVED_READS`] or more are
    /// left out of both counts: the peer has muted or stopped sending, which
    /// no delay would cure, and growing for it left the delay at its ceiling
    /// long after the peer came back. A stretch made only of them decides
    /// nothing and does not count as clean either.
    ///
    /// Call it on a timer, not per frame: the point is to follow the link, not
    /// to react to one packet. It judges the stretch since its previous
    /// decision rather than the whole session - a burst of loss early on must
    /// not keep pushing the delay up for minutes.
    ///
    /// Growing takes one bad stretch; shrinking takes `shrink_after_windows`
    /// clean ones in a row, starting at [`CLEAN_WINDOWS_BEFORE_SHRINK`]. Every
    /// move costs a gap or a skip, so the delay must not flip back
    /// and forth: a shrink that is followed by a grow within
    /// [`BOUNCE_WITHIN_WINDOWS`] was wrong, and the next one waits twice as long.
    ///
    /// A delay the user pinned is not moved; the same stretch still
    /// judges an automatic grant.
    pub fn adapt(&mut self) -> Option<u32> {
        self.adapt_over(ADAPT_INTERVAL)
    }

    /// [`Self::adapt`] for a call made `elapsed` after the previous one.
    pub fn adapt_over(&mut self, elapsed: Duration) -> Option<u32> {
        self.adapt_elapsed_secs += elapsed.as_secs_f32();
        // A run of starved reads still going on may turn out to be silence, so
        // it is not judged until it ends or proves to be one.
        let undecided = if self.starved_streak < SILENT_AFTER_STARVED_READS {
            u64::from(self.starved_streak)
        } else {
            0
        };
        let left_out = self.silent_reads + undecided;
        let seen =
            (self.stats.frames_played + self.stats.frames_concealed + self.stats.frames_starved)
                .saturating_sub(left_out);
        let window = seen.saturating_sub(self.adapt_seen);
        if window < MIN_ADAPT_WINDOW_FRAMES {
            return None;
        }
        let missed_total =
            (self.stats.frames_concealed + self.stats.frames_starved).saturating_sub(left_out);
        let missed = missed_total.saturating_sub(self.adapt_missed);
        self.adapt_seen = seen;
        self.adapt_missed = missed_total;
        self.shrink.windows_since_shrink = self.shrink.windows_since_shrink.map(|n| n + 1);
        let window_secs = std::mem::take(&mut self.adapt_elapsed_secs);

        let before = self.target_delay_frames;
        let own_before = self.own_target_frames;
        let late = self.late_reads.saturating_sub(self.adapt_late);
        self.adapt_late = self.late_reads;
        let late_rate = late as f32 / window as f32;
        if self.pinned_frames.is_some() {
            // Not the buffer's to move
        } else if late_rate > GROW_ABOVE_MISS_RATE {
            self.shrink.clean_windows = 0;
            if self
                .shrink
                .windows_since_shrink
                .is_some_and(|n| n <= BOUNCE_WITHIN_WINDOWS)
            {
                self.shrink.shrink_after_windows =
                    (self.shrink.shrink_after_windows * 2).min(MAX_CLEAN_WINDOWS_BEFORE_SHRINK);
            }
            self.shrink.windows_since_shrink = None;
            self.set_target_delay_frames(own_before + 1);
        } else if late_rate < SHRINK_BELOW_MISS_RATE {
            self.shrink.clean_windows += 1;
            if self.shrink.clean_windows >= self.shrink.shrink_after_windows {
                self.shrink.clean_windows = 0;
                self.set_target_delay_frames(own_before.saturating_sub(1));
                if self.own_target_frames != own_before {
                    self.shrink.windows_since_shrink = Some(0);
                }
            }
        } else {
            self.shrink.clean_windows = 0;
        }

        self.follow_grant(missed, window_secs);

        (self.target_delay_frames != before).then_some(self.target_delay_frames)
    }

    /// Moves the delay an automatic grant asks for: up by a step when the
    /// frames missing in `secs` seconds were more often than the grant allows,
    /// down by a tenth after [`GRANT_CLEAN_SECS`] without one.
    fn follow_grant(&mut self, missed: u64, secs: f32) {
        let Some(grant) = self.grant.filter(|grant| grant.auto) else {
            return;
        };
        let cap = grant.cap_frames.min(self.ring_delay_frames);
        let least = grant.min_frames.min(cap);
        let per_second_tenths = missed as f32 * 10.0 / secs.max(0.001);
        let mut floor = self.floor_frames;
        if per_second_tenths > grant.tolerance_tenths as f32 {
            self.grant_clean_secs = 0.0;
            floor = (floor + grant.step_frames.max(1)).min(cap);
        } else if missed == 0 {
            self.grant_clean_secs += secs;
            if self.grant_clean_secs >= GRANT_CLEAN_SECS {
                self.grant_clean_secs = 0.0;
                floor = (floor * 9 / 10).min(floor.saturating_sub(1)).max(least);
            }
        } else {
            self.grant_clean_secs = 0.0;
        }
        if floor != self.floor_frames {
            self.floor_frames = floor;
            self.apply_target();
        }
    }

    pub fn stats(&self) -> PlayoutStats {
        self.stats
    }

    /// Drops everything and starts over. Used when a connection is
    /// (re-)established.
    pub fn reset(&mut self) {
        for slot in &mut self.slots {
            slot.sequence = None;
        }
        self.play_sequence = None;
        self.playing = false;
        self.own_target_frames = self
            .pinned_frames
            .unwrap_or(self.config.target_delay_frames);
        self.target_delay_frames = self
            .own_target_frames
            .max(self.floor_frames)
            .min(self.ring_delay_frames);
        self.grant_clean_secs = 0.0;
        self.adapt_elapsed_secs = 0.0;
        self.last_len = self.config.frame_samples;
        self.plc.reset();
        if let Some(concealer) = self.concealer.as_mut() {
            concealer.reset();
        }
        self.stats = PlayoutStats::default();
        self.pending_shift = 0;
        self.adapt_seen = 0;
        self.adapt_missed = 0;
        self.adapt_late = 0;
        self.late_reads = 0;
        self.starved_streak = 0;
        self.silent_reads = 0;
        self.shrink.reset();
        self.restart_depth_window();
        self.reset_rate();
    }

    /// How far a sequence may be from the one being played and still belong to
    /// the same stream.
    fn resync_distance(&self) -> usize {
        PlayoutConfig::capacity_frames(self.resync_basis_frames.max(self.target_delay_frames))
            .min(self.slots.len())
    }

    fn slot_for(&self, sequence: u32) -> usize {
        sequence as usize % self.slots.len()
    }

    fn store(&mut self, sequence: u32, samples: &[f32]) {
        let slot = self.slot_for(sequence);
        let slot = &mut self.slots[slot];
        // Only `write` gets here, and it has already refused anything longer
        // than the slot size, so this stays within it. It is the one place
        // that allocates; the read side never grows a slot.
        if slot.samples.len() < samples.len() {
            slot.samples.resize(samples.len(), 0.0);
        }
        slot.samples[..samples.len()].copy_from_slice(samples);
        slot.len = samples.len();
        slot.sequence = Some(sequence);
    }

    fn resync_to(&mut self, sequence: u32) {
        for slot in &mut self.slots {
            slot.sequence = None;
        }
        self.play_sequence = Some(sequence);
        self.playing = false;
        self.pending_shift = 0;
        self.starved_streak = 0;
        self.restart_depth_window();
        self.rate_depth_moved();
        self.plc.reset();
        if let Some(concealer) = self.concealer.as_mut() {
            concealer.reset();
        }
    }

    fn rate_depth_moved(&mut self) {
        if let Some((rate, _)) = self.depth_rate.as_mut() {
            rate.depth_moved();
        }
        self.rate_ppm = 0.0;
    }

    fn reset_rate(&mut self) {
        if let Some((rate, _)) = self.depth_rate.as_mut() {
            rate.reset();
        }
        self.rate_ppm = 0.0;
    }

    fn restart_depth_window(&mut self) {
        self.depth_window_min = usize::MAX;
        self.depth_window_reads = 0;
    }

    /// Remembers the shallowest read of the window, and at the end of it
    /// discards what the buffer held beyond the target the whole time.
    ///
    /// Only the shallowest read is a fair measure: the count swings by a frame
    /// with the phase of the reads, and a burst that arrived after a stall
    /// deepens it for a moment. What was never used in a whole window is
    /// delay for nothing. A read that found the buffer empty counts as zero,
    /// so a link that keeps running dry never trims.
    fn watch_depth(&mut self, ready: usize) {
        self.depth_window_min = self.depth_window_min.min(ready);
        self.depth_window_reads += 1;
        if self.depth_window_reads < DEPTH_WINDOW_READS {
            return;
        }

        let excess = self
            .depth_window_min
            .saturating_sub(self.target_delay_frames as usize + 1);
        self.restart_depth_window();
        if excess >= self.skip_when_excess_at_least() {
            self.pending_shift = -(excess as i32);
            self.trim_excess();
            self.rate_depth_moved();
        }
    }

    /// How many frames beyond the target the buffer must have stayed at its
    /// shallowest before the extra is thrown away. When the audio is played
    /// faster to give the extra back, only what that is too slow for is skipped.
    fn skip_when_excess_at_least(&self) -> usize {
        match self.depth_rate.as_ref() {
            None => TRIM_WHEN_EXCESS_AT_LEAST as usize,
            Some((_, channels)) => {
                let frame = (self.last_len / channels).max(1);
                (GIVE_BACK_BY_RATE_UP_TO_SAMPLE_FRAMES / frame + 1)
                    .max(TRIM_WHEN_EXCESS_AT_LEAST as usize)
            }
        }
    }

    /// Whether `frames` too many can be given back by playing faster rather than
    /// by a skip: it follows its depth by rate, and the extra is small.
    fn rate_gives_back(&self, frames: usize) -> bool {
        self.depth_rate.as_ref().is_some_and(|(_, channels)| {
            frames * (self.last_len / channels).max(1) <= GIVE_BACK_BY_RATE_UP_TO_SAMPLE_FRAMES
        })
    }

    /// Works out how fast to play from what the buffer holds at this read.
    /// Nothing is learned from a read that found the buffer empty (the buffer's
    /// own growth handles that), or from a sender that has gone silent.
    fn follow_depth(&mut self, ready: usize) {
        let Some((rate, channels)) = self.depth_rate.as_mut() else {
            return;
        };
        if ready == 0 || self.starved_streak >= SILENT_AFTER_STARVED_READS {
            return;
        }
        let sample_frames = (self.last_len / *channels).max(1);
        self.rate_ppm = rate.update(ready, self.target_delay_frames, sample_frames);
    }

    /// Discards frames from the play position while the buffer holds more than
    /// the target asks for, up to what was requested.
    ///
    /// What is left of the request afterwards is dropped: the buffer already
    /// holds no more than the target, so jitter has done the work.
    fn trim_excess(&mut self) {
        while self.pending_shift < 0 && self.ready_frames() as u32 > self.target_delay_frames + 1 {
            if let Some(sequence) = self.play_sequence {
                let slot = self.slot_for(sequence);
                if self.slots[slot].sequence == Some(sequence) {
                    self.slots[slot].sequence = None;
                    self.stats.frames_trimmed += 1;
                }
                self.play_sequence = Some(sequence.wrapping_add(1));
            }
            self.pending_shift += 1;
        }
        self.pending_shift = self.pending_shift.max(0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(target: u32) -> PlayoutConfig {
        PlayoutConfig {
            frame_samples: 4,
            target_delay_frames: target,
            min_delay_frames: 0,
            max_delay_frames: 8,
        }
    }

    fn audio_frame(value: f32) -> Vec<f32> {
        vec![value; 4]
    }

    /// The delay the caller configures is the delay that is actually held, and
    /// the frames stay in this buffer rather than moving to a second queue -
    /// which is what lets a late frame still find its slot.
    #[test]
    fn playback_starts_once_the_configured_delay_is_buffered() {
        for target in 0..=4u32 {
            let mut buffer = PlayoutBuffer::new(config(target));
            let mut out = audio_frame(0.0);

            // Exactly `target` frames must not start playback: doing so would
            // leave the delay one frame short of what was asked for.
            for sequence in 0..target {
                assert_eq!(
                    buffer.write(sequence, &audio_frame(sequence as f32)),
                    WriteOutcome::Accepted
                );
                assert_eq!(
                    buffer.read_into(&mut out).result,
                    PlayoutResult::Priming,
                    "target {}: must not start with only {} frame(s)",
                    target,
                    sequence + 1
                );
                assert!(out.iter().all(|&s| s == 0.0), "priming must be silent");
            }

            // One more starts it, from the oldest frame.
            buffer.write(target, &audio_frame(target as f32));
            assert_eq!(
                buffer.read_into(&mut out).result,
                PlayoutResult::Played { sequence: 0 },
                "target {}: playback starts from the oldest frame",
                target
            );
            assert_eq!(out, audio_frame(0.0));
            assert_eq!(
                buffer.ready_frames() as u32,
                target,
                "target {}: the configured delay stays in the buffer",
                target
            );
        }
    }

    /// Passthrough keeps its 0ms promise: the first frame plays immediately
    /// and nothing is held back.
    #[test]
    fn passthrough_plays_the_first_frame_immediately() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = audio_frame(0.0);

        buffer.write(0, &audio_frame(0.5));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 0 }
        );
        assert_eq!(out, audio_frame(0.5));
        assert_eq!(buffer.ready_frames(), 0, "passthrough retains nothing");
    }

    /// Frames that arrive out of order play in order, because each waits in
    /// the slot its sequence names.
    #[test]
    fn out_of_order_arrivals_play_in_order() {
        let mut buffer = PlayoutBuffer::new(config(2));
        let mut out = audio_frame(0.0);

        for sequence in [2u32, 0, 3, 1] {
            buffer.write(sequence, &audio_frame(sequence as f32));
        }

        for expected in 0..4u32 {
            assert_eq!(
                buffer.read_into(&mut out).result,
                PlayoutResult::Played { sequence: expected }
            );
            assert_eq!(out, audio_frame(expected as f32));
        }
    }

    /// A frame that arrives after its turn cannot be played - the listener has
    /// already heard that moment - and must not disturb what follows.
    #[test]
    fn a_frame_that_arrives_after_its_turn_is_dropped() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = audio_frame(0.0);

        buffer.write(0, &audio_frame(0.0));
        buffer.write(1, &audio_frame(1.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 0 }
        );
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 1 }
        );

        assert_eq!(buffer.write(0, &audio_frame(9.0)), WriteOutcome::Late);
        assert_eq!(buffer.stats().frames_late, 1);

        buffer.write(2, &audio_frame(2.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 2 },
            "a late arrival must not shift what comes next"
        );
        assert_eq!(out, audio_frame(2.0));
    }

    /// A missing frame is concealed from the last good one rather than
    /// stalling playback, and the stream carries on afterwards.
    #[test]
    fn a_missing_frame_is_concealed_and_playback_continues() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = audio_frame(0.0);

        buffer.write(0, &audio_frame(1.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 0 }
        );

        // Frame 1 never arrives; 2 does.
        buffer.write(2, &audio_frame(2.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Concealed { sequence: 1 }
        );
        assert!(
            out.iter().all(|&s| s != 0.0 && s.abs() <= 1.0),
            "concealment should fade the last good frame, got {:?}",
            out
        );

        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 2 }
        );
        assert_eq!(out, audio_frame(2.0));
        assert_eq!(buffer.stats().frames_concealed, 1);
    }

    /// A peer that restarts its numbering must not silence the session
    /// forever. The buffer resynchronises instead of waiting for a sequence
    /// that will never arrive.
    #[test]
    fn a_restarted_stream_resynchronises() {
        let mut buffer = PlayoutBuffer::new(config(1));
        let mut out = audio_frame(0.0);

        for sequence in 0..5u32 {
            buffer.write(sequence, &audio_frame(sequence as f32));
        }
        assert!(matches!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { .. }
        ));

        // The peer reconnects and starts at 0 again, far from where we are.
        assert_eq!(
            buffer.write(9_000, &audio_frame(7.0)),
            WriteOutcome::Resynced
        );
        assert_eq!(buffer.stats().resyncs, 1);

        buffer.write(9_001, &audio_frame(8.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 9_000 },
            "playback should follow the stream to its new numbering"
        );
        assert_eq!(out, audio_frame(7.0));
    }

    /// Like [`drive`] with the odd frames arriving six reads after their
    /// turn, so they are late rather than lost.
    fn drive_late(buffer: &mut PlayoutBuffer, next: &mut u32, count: u32) {
        let mut out = audio_frame(0.0);
        let first = *next;
        for _ in 0..count {
            if (*next).is_multiple_of(2) {
                buffer.write(*next, &audio_frame(*next as f32));
            }
            let _ = buffer.read_into(&mut out);
            if let Some(due) = next
                .checked_sub(6)
                .filter(|due| *due >= first && due % 2 == 1)
            {
                buffer.write(due, &audio_frame(due as f32));
            }
            *next += 1;
        }
    }

    /// Feeds `count` periods to the buffer: each one delivers a frame (unless
    /// `lose_every_other` drops the odd ones) and takes one out. `next` is the
    /// sequence to deliver next and is advanced.
    fn drive(buffer: &mut PlayoutBuffer, next: &mut u32, count: u32, lose_every_other: bool) {
        let mut out = audio_frame(0.0);
        for _ in 0..count {
            if !(lose_every_other && *next % 2 == 1) {
                buffer.write(*next, &audio_frame(*next as f32));
            }
            *next += 1;
            let _ = buffer.read_into(&mut out);
        }
    }

    /// Reads in a window that is meant to be clean. Long enough that the one
    /// frame a growth leaves concealed at its start stays under the limit for
    /// a growing window (one in a hundred).
    const CLEAN_WINDOW: u32 = 300;

    fn adaptive(target: u32, min: u32, max: u32) -> PlayoutBuffer {
        PlayoutBuffer::new(PlayoutConfig {
            frame_samples: 4,
            target_delay_frames: target,
            min_delay_frames: min,
            max_delay_frames: max,
        })
    }

    /// Delivers `count` frames, one read each, losing the ones whose sequence is
    /// a multiple of `lose_every` (0 loses none).
    fn drive_losing(buffer: &mut PlayoutBuffer, next: &mut u32, count: u32, lose_every: u32) {
        let mut out = audio_frame(0.0);
        for _ in 0..count {
            if lose_every == 0 || !(*next).is_multiple_of(lose_every) {
                buffer.write(*next, &audio_frame(*next as f32));
            }
            *next += 1;
            let _ = buffer.read_into(&mut out);
        }
    }

    fn roomy(target: u32, min: u32, max: u32, ring: u32) -> PlayoutBuffer {
        PlayoutBuffer::with_ring_and_basis(
            PlayoutConfig {
                frame_samples: 4,
                target_delay_frames: target,
                min_delay_frames: min,
                max_delay_frames: max,
            },
            ring,
            max,
        )
    }

    /// A delay the user chose is the delay held: a stretch of late frames that would
    /// have grown it, and a clean one that would have given it back, leave it
    /// alone, and so does a switch of preset.
    #[test]
    fn a_pinned_delay_is_held_whatever_the_link_does_and_whatever_the_preset() {
        let mut buffer = roomy(2, 1, 6, 40);
        let mut next = 0;
        assert_eq!(buffer.pin_delay(12), 12, "longer than any preset adapts to");
        drive(&mut buffer, &mut next, 20, false);

        drive(&mut buffer, &mut next, 40, true);
        assert_eq!(buffer.adapt(), None, "late frames do not grow it");
        for _ in 0..CLEAN_WINDOWS_BEFORE_SHRINK + 2 {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None, "a clean stretch does not shrink it");
        }
        buffer.set_delay(4);
        assert_eq!(
            buffer.target_delay_frames(),
            12,
            "the preset does not move it"
        );
        assert!(buffer.is_pinned());

        buffer.unpin_delay();
        assert_eq!(
            buffer.target_delay_frames(),
            4,
            "the preset's delay is back"
        );
        assert!(!buffer.is_pinned());
    }

    /// The ring bounds a pinned delay, and the delay it lands on is returned.
    #[test]
    fn a_pinned_delay_longer_than_the_ring_holds_is_the_longest_the_ring_holds() {
        let mut buffer = roomy(2, 1, 6, 20);

        assert_eq!(buffer.pin_delay(500), 20);
        assert_eq!(buffer.target_delay_frames(), 20);
    }

    /// What a participant asks for is a floor under the delay this buffer
    /// chooses: the longer of the two is held, and when the ask is taken away
    /// the buffer is where its own choice put it.
    #[test]
    fn a_fixed_grant_holds_the_delay_at_its_cap_and_the_buffers_own_choice_is_back_without_it() {
        let mut buffer = roomy(2, 1, 6, 40);
        let grant = Grant {
            cap_frames: 10,
            step_frames: 2,
            min_frames: 1,
            tolerance_tenths: 10,
            auto: false,
        };

        assert_eq!(buffer.set_grant(Some(grant)), 10);
        assert_eq!(buffer.target_delay_frames(), 10);
        let mut next = 0;
        for _ in 0..CLEAN_WINDOWS_BEFORE_SHRINK + 1 {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
        }
        assert_eq!(
            buffer.target_delay_frames(),
            10,
            "its own choice shrinks, the grant stays"
        );

        assert_eq!(buffer.set_grant(None), 0);
        assert_eq!(
            buffer.target_delay_frames(),
            1,
            "its own choice, which a clean link brought down"
        );
    }

    /// An automatic grant starts at its lowest delay and goes up a step at a
    /// time while frames go missing more often than it allows, never past its cap.
    #[test]
    fn an_automatic_grant_goes_up_a_step_while_frames_go_missing_more_often_than_it_allows() {
        let mut buffer = roomy(2, 1, 6, 60);
        buffer.pin_delay(1);
        let grant = Grant {
            cap_frames: 7,
            step_frames: 3,
            min_frames: 1,
            tolerance_tenths: 20,
            auto: true,
        };
        assert_eq!(buffer.set_grant(Some(grant)), 1, "it starts at its lowest");
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        // Every other frame lost: far more than two a second
        drive(&mut buffer, &mut next, 40, true);
        buffer.adapt();
        assert_eq!(buffer.floor_frames(), 4);
        assert_eq!(buffer.target_delay_frames(), 4);
        drive(&mut buffer, &mut next, 40, true);
        buffer.adapt();
        assert_eq!(buffer.floor_frames(), 7);
        drive(&mut buffer, &mut next, 40, true);
        buffer.adapt();
        assert_eq!(buffer.floor_frames(), 7, "the cap holds");
    }

    /// Missing frames the grant allows do not raise its delay, and neither do
    /// they count towards the quiet that gives delay back.
    #[test]
    fn an_automatic_grant_stays_where_it_is_while_the_frames_missing_are_within_what_it_allows() {
        let mut buffer = roomy(2, 1, 6, 60);
        buffer.pin_delay(1);
        let grant = Grant {
            cap_frames: 20,
            step_frames: 4,
            min_frames: 1,
            tolerance_tenths: 30,
            auto: true,
        };
        buffer.set_grant(Some(grant));
        let mut next = 0;
        drive_losing(&mut buffer, &mut next, 4, 0);
        // Hurt by the first loss, then three windows at one missing frame each
        drive_losing(&mut buffer, &mut next, 41, 40);
        buffer.adapt();
        let held = buffer.floor_frames();
        for _ in 0..20 {
            drive_losing(&mut buffer, &mut next, 41, 40);
            buffer.adapt();
        }

        assert_eq!(
            buffer.floor_frames(),
            held,
            "one a second is within three a second"
        );
    }

    /// A tenth of the delay is given back after fifteen seconds in which no
    /// frame went missing, and never below the lowest.
    #[test]
    fn an_automatic_grant_gives_a_tenth_back_after_fifteen_quiet_seconds_down_to_its_lowest() {
        let mut buffer = roomy(2, 1, 6, 80);
        buffer.pin_delay(1);
        let grant = Grant {
            cap_frames: 40,
            step_frames: 10,
            min_frames: 3,
            tolerance_tenths: 10,
            auto: true,
        };
        buffer.set_grant(Some(grant));
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);
        for _ in 0..4 {
            drive(&mut buffer, &mut next, 40, true);
            buffer.adapt();
        }
        assert_eq!(buffer.floor_frames(), 40);
        // The stretch the last growth was made in has frames missing in it
        drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
        buffer.adapt();
        assert_eq!(buffer.floor_frames(), 40);

        for second in 1..=14 {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
            assert_eq!(buffer.floor_frames(), 40, "second {second}: not yet");
        }
        drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
        buffer.adapt();
        assert_eq!(buffer.floor_frames(), 36, "a tenth of forty");

        for _ in 0..2_000 {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
        }
        assert_eq!(buffer.floor_frames(), 3, "the lowest holds");
    }

    /// Asking again with other terms keeps the delay an automatic grant had
    /// come to, within the new cap.
    #[test]
    fn a_new_ask_while_one_is_held_keeps_the_delay_it_came_to_within_the_new_cap() {
        let mut buffer = roomy(2, 1, 6, 60);
        buffer.pin_delay(1);
        let auto = |cap| Grant {
            cap_frames: cap,
            step_frames: 5,
            min_frames: 1,
            tolerance_tenths: 10,
            auto: true,
        };
        buffer.set_grant(Some(auto(30)));
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);
        for _ in 0..3 {
            drive(&mut buffer, &mut next, 40, true);
            buffer.adapt();
        }
        assert_eq!(buffer.floor_frames(), 16);

        assert_eq!(
            buffer.set_grant(Some(auto(30))),
            16,
            "same terms: no start over"
        );
        assert_eq!(buffer.set_grant(Some(auto(10))), 10, "a lower cap");
    }

    /// A ring made roomy for a long delay does not make a stream that restarted
    /// its numbering take longer to be noticed.
    #[test]
    fn a_roomy_ring_notices_a_restarted_stream_as_soon_as_a_small_one_does() {
        let mut small = PlayoutBuffer::with_ring_for(
            PlayoutConfig {
                frame_samples: 4,
                target_delay_frames: 2,
                min_delay_frames: 1,
                max_delay_frames: 6,
            },
            6,
        );
        let mut roomy = roomy(2, 1, 6, 200);
        for buffer in [&mut small, &mut roomy] {
            let mut next = 0;
            drive(buffer, &mut next, 10, false);
            // The sender went on counting while nothing arrived
            assert_eq!(
                buffer.write(next + 40, &audio_frame(0.0)),
                WriteOutcome::Resynced
            );
        }
    }

    /// A stretch of late frames buys more delay, one frame per decision, and never past
    /// the ceiling.
    #[test]
    fn a_stretch_of_late_frames_grows_the_delay_up_to_its_ceiling() {
        let mut buffer = adaptive(2, 1, 4);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(3), "late frames should buy a frame");

        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(4));

        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), None, "the ceiling holds");
        assert_eq!(buffer.target_delay_frames(), 4);
    }

    /// The loss rate is the rate over the stretch since the last decision. A
    /// burst of loss early on must not keep pushing the delay up afterwards.
    #[test]
    fn adaptation_judges_the_last_stretch_and_not_the_whole_session() {
        let mut buffer = adaptive(2, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);
        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(3));

        // The link has been clean since. The cumulative rate is still high,
        // but the delay must hold.
        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None);
        }
        assert_eq!(buffer.target_delay_frames(), 3);
    }

    /// Too few frames to say anything: the decision waits for more instead of
    /// acting on noise, and nothing is lost by waiting.
    #[test]
    fn adaptation_waits_until_the_stretch_has_enough_frames() {
        let mut buffer = adaptive(2, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        drive_late(&mut buffer, &mut next, 12);
        assert_eq!(buffer.adapt(), None, "a handful of frames is not a rate");
        assert_eq!(buffer.adapt(), None, "asking again changes nothing");

        drive_late(&mut buffer, &mut next, 20);
        assert_eq!(
            buffer.adapt(),
            Some(3),
            "the earlier frames count once there are enough"
        );
    }

    /// A frame the line dropped is gone whatever the delay: holding more would
    /// not bring it back, only add latency. The delay stays where it is.
    #[test]
    fn a_stretch_that_only_loses_frames_does_not_grow_the_delay() {
        let mut buffer = adaptive(2, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, 100, true);
            assert_eq!(buffer.adapt(), None, "dropped frames are not lateness");
        }
        assert_eq!(buffer.target_delay_frames(), 2);
        assert!(buffer.stats().frames_concealed > 100, "the loss was heard");
    }

    /// Reads that found nothing and then got the frame they had waited for were
    /// a delay too short, even though no frame was late enough to be dropped.
    #[test]
    fn reads_that_waited_for_a_frame_that_then_came_grow_the_delay() {
        let mut buffer = adaptive(1, 1, 8);
        let mut out = audio_frame(0.0);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        // Now and then the sender stalls for two frames more than the buffer
        // holds, and then sends what it owes in order, so the buffer runs dry
        // and nothing is ever late or lost
        for _ in 0..40u32 {
            let stall = buffer.ready_frames() as u32 + 2;
            for _ in 0..stall {
                let _ = buffer.read_into(&mut out);
            }
            for _ in 0..stall {
                buffer.write(next, &audio_frame(next as f32));
                next += 1;
            }
            drive(&mut buffer, &mut next, 7, false);
        }
        assert_eq!(buffer.stats().frames_late, 0);
        assert!(buffer.stats().frames_starved > 0);
        assert_eq!(buffer.adapt(), Some(2));
    }

    /// The most a delay can grow to covers a link that jitters by tens of
    /// milliseconds, whatever the frame size.
    #[test]
    fn the_ceiling_of_a_buffered_delay_covers_about_a_hundred_milliseconds() {
        // 128 samples a channel at 48 kHz, two channels
        let balanced = PlayoutConfig::for_delay(256, 4);
        assert_eq!(balanced.max_delay_frames, 40);
        // 256 samples a channel: the same time, fewer frames
        assert_eq!(PlayoutConfig::for_delay(512, 8).max_delay_frames, 20);
        // 32 samples a channel: more frames, still within the ring
        assert_eq!(PlayoutConfig::for_delay(64, 1).max_delay_frames, 128);
        assert_eq!(PlayoutConfig::for_delay(64, 0).max_delay_frames, 0);
        // A tiny frame size does not make the ring huge
        assert_eq!(PlayoutConfig::for_delay(4, 4).max_delay_frames, 128);
    }

    /// A long clean run gives a frame back, but never below the floor, and a
    /// single clean stretch is not enough.
    #[test]
    fn a_long_clean_run_gives_the_delay_back_down_to_its_floor() {
        let mut buffer = adaptive(3, 2, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 6, false);

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, 100, false);
            assert_eq!(buffer.adapt(), None, "one clean stretch is not enough");
        }
        drive(&mut buffer, &mut next, 100, false);
        assert_eq!(buffer.adapt(), Some(2));

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK * 3) {
            drive(&mut buffer, &mut next, 100, false);
            assert_eq!(buffer.adapt(), None, "the floor holds");
        }
        assert_eq!(buffer.target_delay_frames(), 2);
    }

    /// A stretch of late frames in the middle of a clean run starts the count again, so
    /// the delay does not flip back and forth.
    #[test]
    fn a_stretch_of_late_frames_restarts_the_count_towards_shrinking() {
        let mut buffer = adaptive(3, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 6, false);

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
        }
        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(4));

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None);
        }
    }

    /// A read that finds the buffer empty plays silence and leaves the position
    /// where it is: it is starved, not concealed. Adaptation has to see it, or a
    /// link that leaves the buffer empty one read in ten never moves the delay
    /// (a Mac on Wi-Fi played 1546 starved reads and never adjusted).
    #[test]
    fn reads_that_find_the_buffer_empty_grow_the_delay() {
        let mut buffer = adaptive(1, 1, 4);
        let mut out = audio_frame(0.0);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        // The device asks ten times for what the peer sends nine times: one
        // read in ten finds the buffer empty and plays silence.
        let mut starved = 0;
        for period in 0..100u32 {
            if period % 10 != 5 {
                buffer.write(next, &audio_frame(next as f32));
                next += 1;
            }
            if buffer.read_into(&mut out).result == PlayoutResult::Starved {
                starved += 1;
            }
        }

        assert!(
            starved > 5,
            "the scenario has to starve reads, got {}",
            starved
        );
        assert_eq!(buffer.stats().frames_concealed, 0, "nothing was concealed");
        assert_eq!(buffer.stats().frames_starved, starved);
        assert_eq!(buffer.adapt(), Some(2), "starved reads buy a frame");
    }

    /// Reads of an empty buffer while the peer sends nothing, calling `adapt`
    /// once a second (750 reads) as the app does. Returns the delays it moved to.
    fn listen_to_silence(buffer: &mut PlayoutBuffer, reads: u32) -> Vec<u32> {
        let mut out = audio_frame(0.0);
        let mut moved = Vec::new();
        for read in 1..=reads {
            buffer.read_into(&mut out);
            if read % 750 == 0 {
                moved.extend(buffer.adapt());
            }
        }
        moved
    }

    /// A muted peer sends nothing, so every read finds the buffer empty. That
    /// says nothing about the link, and no delay would cure it: the delay must
    /// not move however long the peer is quiet, or it sits at its ceiling long
    /// after the peer is back.
    #[test]
    fn a_peer_that_sends_nothing_for_twenty_seconds_does_not_move_the_delay() {
        for lead_in in [0, 100, 374, 400, 700] {
            let mut buffer = adaptive(3, 1, 8);
            let mut next = 0;
            drive(&mut buffer, &mut next, 1_000, false);
            let before = buffer.target_delay_frames();
            // The adaptation timer is not in step with the moment the peer
            // went quiet.
            let mut out = audio_frame(0.0);
            for _ in 0..lead_in {
                buffer.read_into(&mut out);
            }
            let moved = listen_to_silence(&mut buffer, 20 * 750);
            assert!(moved.is_empty(), "lead-in {lead_in}: moved to {moved:?}");
            assert_eq!(buffer.target_delay_frames(), before);
        }
    }

    /// The delay is what it was before the peer went quiet, and what is held
    /// is that delay again - not the nothing a drained buffer holds.
    #[test]
    fn a_peer_that_sends_again_is_heard_at_the_delay_it_had_before() {
        let mut buffer = adaptive(3, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 1_000, false);
        let held_before = buffer.ready_frames();
        let target_before = buffer.target_delay_frames();

        listen_to_silence(&mut buffer, 20 * 750);
        // The sender's numbering carries on from where it stopped.
        let mut out = audio_frame(0.0);
        let mut first_played = None;
        for n in 0..1_000 {
            buffer.write(next, &audio_frame(next as f32));
            next += 1;
            let read = buffer.read_into(&mut out);
            if first_played.is_none() && matches!(read.result, PlayoutResult::Played { .. }) {
                first_played = Some(n);
            }
        }

        assert_eq!(buffer.target_delay_frames(), target_before);
        assert_eq!(buffer.ready_frames(), held_before);
        assert_eq!(
            first_played,
            Some(target_before),
            "plays on the frame that builds the delay up again"
        );
        assert_eq!(buffer.adapt(), None);
    }

    /// A stall short of the silence threshold is a late frame, not a muted
    /// peer: it keeps buying delay.
    #[test]
    fn a_stall_that_ends_soon_still_grows_the_delay() {
        let mut buffer = adaptive(3, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 1_000, false);

        listen_to_silence(&mut buffer, SILENT_AFTER_STARVED_READS - 50);
        drive(&mut buffer, &mut next, 400, false);

        assert_eq!(buffer.adapt(), Some(4));
    }

    /// One read in a hundred finding its frame missing is a gap every second
    /// and a half: enough to grow the delay, where the old limit of one in
    /// twenty left it alone.
    #[test]
    fn about_one_missing_frame_in_a_hundred_grows_the_delay() {
        let mut buffer = adaptive(1, 1, 4);
        let mut next = 0;
        drive(&mut buffer, &mut next, 4, false);

        // 750 reads a second at 64 samples, 15 of them late: 2%.
        let mut out = audio_frame(0.0);
        for period in 0..750u32 {
            if period % 50 != 25 {
                buffer.write(next, &audio_frame(next as f32));
            }
            if period % 50 == 31 {
                buffer.write(next - 6, &audio_frame((next - 6) as f32));
            }
            next += 1;
            let _ = buffer.read_into(&mut out);
        }

        assert_eq!(buffer.adapt(), Some(2));
    }

    /// A delay that was given back and had to be taken again was given back
    /// too early. The next attempt waits twice as long, so a link that needs
    /// the frame does not lose and regain it every eleven seconds.
    #[test]
    fn a_shrink_that_bounces_makes_the_next_one_wait_twice_as_long() {
        let mut buffer = adaptive(3, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 6, false);

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None);
        }
        drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
        assert_eq!(
            buffer.adapt(),
            Some(2),
            "ten clean windows give a frame back"
        );

        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(3), "the frame was needed after all");

        for _ in 0..(2 * CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(
                buffer.adapt(),
                None,
                "the second attempt waits twice as long"
            );
        }
        drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
        assert_eq!(buffer.adapt(), Some(2));
    }

    /// A shrink that stood for a while was right, and does not slow the next.
    #[test]
    fn a_shrink_that_holds_does_not_change_how_long_the_next_one_waits() {
        let mut buffer = adaptive(4, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 8, false);

        for _ in 0..CLEAN_WINDOWS_BEFORE_SHRINK {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
        }
        assert_eq!(buffer.target_delay_frames(), 3);

        for _ in 0..(BOUNCE_WITHIN_WINDOWS + 2) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
        }
        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(4));

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None);
        }
        drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
        assert_eq!(buffer.adapt(), Some(3), "still ten windows");
    }

    /// Every fifth frame comes in a period and a half late, behind the frame
    /// after it. Its read has to conceal it, and it is dropped when it turns
    /// up. The buffer keeps missing at that spot until the delay is deep
    /// enough to have the late frame in its slot when the read comes; the
    /// adaptation is what gets it there.
    #[test]
    fn adaptation_finds_the_delay_a_link_with_late_frames_needs() {
        // One frame is `PERIOD` ticks; the device reads once per period.
        const PERIOD: u64 = 1_000;
        const LATENESS: u64 = 1_500;
        const READS_PER_WINDOW: u64 = 750;
        const WINDOWS: u64 = 30;

        let miss_rates = |adaptive_delay: bool| -> Vec<f32> {
            let mut buffer = adaptive(1, 1, 4);
            let total = READS_PER_WINDOW * WINDOWS;
            let mut writes: Vec<(u64, u32)> = (0..total + 8)
                .map(|n| {
                    let late = if n % 5 == 2 { LATENESS } else { 0 };
                    (n * PERIOD + late, n as u32)
                })
                .collect();
            writes.sort_by_key(|&(time, _)| time);
            let mut writes = writes.into_iter().peekable();

            let mut out = audio_frame(0.0);
            let mut rates = Vec::new();
            let (mut before_missed, mut before_reads) = (0u64, 0u64);
            for read in 0..total {
                let now = (read + 1) * PERIOD;
                while let Some(&(time, sequence)) = writes.peek() {
                    if time > now {
                        break;
                    }
                    buffer.write(sequence, &audio_frame(sequence as f32));
                    writes.next();
                }
                let _ = buffer.read_into(&mut out);
                if (read + 1) % READS_PER_WINDOW == 0 {
                    let stats = buffer.stats();
                    let reads = stats.frames_played + stats.frames_concealed + stats.frames_starved;
                    let missed = stats.frames_concealed + stats.frames_starved;
                    rates.push(
                        (missed - before_missed) as f32 / (reads - before_reads).max(1) as f32,
                    );
                    before_missed = missed;
                    before_reads = reads;
                    if adaptive_delay {
                        buffer.adapt();
                    }
                }
            }
            rates
        };

        let fixed = miss_rates(false);
        let adapted = miss_rates(true);
        let last = |rates: &[f32]| rates[rates.len() - 10..].iter().sum::<f32>() / 10.0;

        assert!(
            last(&fixed) > 0.05,
            "without adaptation the buffer keeps missing: {:?}",
            &fixed[fixed.len() - 10..]
        );
        assert!(
            last(&adapted) < GROW_ABOVE_MISS_RATE,
            "with adaptation the delay settles where the late frames fit: {:?}",
            &adapted[adapted.len() - 10..]
        );
    }

    /// Fixed bounds and passthrough are not moved by adaptation.
    #[test]
    fn a_fixed_delay_does_not_adapt() {
        for (target, min, max) in [(3, 3, 3), (0, 0, 0)] {
            let mut buffer = adaptive(target, min, max);
            let mut next = 0;
            drive(&mut buffer, &mut next, target + 2, false);

            drive(&mut buffer, &mut next, 200, true);
            assert_eq!(buffer.adapt(), None);
            for _ in 0..CLEAN_WINDOWS_BEFORE_SHRINK {
                drive(&mut buffer, &mut next, 100, false);
                assert_eq!(buffer.adapt(), None);
            }
            assert_eq!(buffer.target_delay_frames(), target);
        }
    }

    /// Adaptation moves the delay within its bounds, and a caller asking for
    /// less than the floor gets the floor.
    #[test]
    fn the_target_stays_within_the_adaptation_bounds() {
        let mut buffer = adaptive(2, 1, 4);
        buffer.set_target_delay_frames(0);
        assert_eq!(buffer.target_delay_frames(), 1);
        buffer.set_target_delay_frames(999);
        assert_eq!(buffer.target_delay_frames(), 4);
    }

    /// Delivers `frames` in a row, taking one out after each, and returns
    /// what each read produced.
    fn periods(buffer: &mut PlayoutBuffer, next: &mut u32, frames: u32) -> Vec<PlayoutResult> {
        let mut out = audio_frame(0.0);
        (0..frames)
            .map(|_| {
                buffer.write(*next, &audio_frame(*next as f32));
                *next += 1;
                buffer.read_into(&mut out).result
            })
            .collect()
    }

    /// Raising the delay while playing really holds more: silence goes out
    /// while the position waits, and the frames that arrive meanwhile are the
    /// extra delay. Nothing is lost or reordered.
    #[test]
    fn raising_the_delay_while_playing_holds_more_audio() {
        let mut buffer = PlayoutBuffer::new(config(2));
        let mut next = 0;
        periods(&mut buffer, &mut next, 6);
        assert_eq!(buffer.ready_frames(), 2, "steady state holds the target");

        buffer.set_target_delay_frames(4);
        let results = periods(&mut buffer, &mut next, 4);

        assert_eq!(
            results,
            vec![
                PlayoutResult::Padded,
                PlayoutResult::Padded,
                PlayoutResult::Played { sequence: 4 },
                PlayoutResult::Played { sequence: 5 },
            ],
            "two frames of silence, then the stream carries on without a skip"
        );
        assert_eq!(
            buffer.ready_frames(),
            4,
            "the delay in force is the new one"
        );
        let stats = buffer.stats();
        assert_eq!(
            stats.frames_concealed, 0,
            "inserted silence is not a loss - adaptation must not read it as one"
        );
    }

    /// The silence lasts as long as the audio it makes room for, and is silent.
    #[test]
    fn padding_is_silent_and_keeps_the_device_cadence() {
        let mut buffer = PlayoutBuffer::new(config(1));
        let mut next = 0;
        periods(&mut buffer, &mut next, 4);

        buffer.set_target_delay_frames(2);
        let mut out = audio_frame(9.0);
        buffer.write(next, &audio_frame(next as f32));
        let read = buffer.read_into(&mut out);

        assert_eq!(read.result, PlayoutResult::Padded);
        assert_eq!(read.samples, 4);
        assert!(out.iter().all(|&s| s == 0.0));
    }

    /// Lowering the delay while playing releases what is held beyond the new
    /// target, from the play position, so the latency drops at once.
    #[test]
    fn lowering_the_delay_while_playing_drops_the_excess() {
        let mut buffer = PlayoutBuffer::new(config(4));
        let mut next = 0;
        periods(&mut buffer, &mut next, 8);
        assert_eq!(buffer.ready_frames(), 4);

        buffer.set_target_delay_frames(2);
        let results = periods(&mut buffer, &mut next, 2);

        assert_eq!(
            results[0],
            PlayoutResult::Played { sequence: 6 },
            "two frames were skipped: 4 and 5"
        );
        assert_eq!(results[1], PlayoutResult::Played { sequence: 7 });
        assert_eq!(buffer.ready_frames(), 2, "what is held is the new target");
        assert_eq!(buffer.stats().frames_concealed, 0);
    }

    /// If the buffer already holds no more than the new target - jitter got
    /// there first - nothing is thrown away.
    #[test]
    fn lowering_the_delay_does_not_drop_what_is_already_gone() {
        let mut buffer = PlayoutBuffer::new(config(4));
        let mut next = 0;
        periods(&mut buffer, &mut next, 8);

        // The network stalls for three periods: the buffer drains to one.
        let mut out = audio_frame(0.0);
        for _ in 0..3 {
            buffer.read_into(&mut out);
        }
        assert_eq!(buffer.ready_frames(), 1);

        buffer.set_target_delay_frames(2);
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 7 },
            "nothing is skipped when there is nothing in excess"
        );
    }

    /// Before playback starts the start condition reads the target directly,
    /// so changing it must not also queue a shift.
    #[test]
    fn changing_the_delay_before_playback_needs_no_shift() {
        let mut buffer = PlayoutBuffer::new(config(2));
        buffer.set_target_delay_frames(3);

        let mut out = audio_frame(0.0);
        for sequence in 0..3u32 {
            buffer.write(sequence, &audio_frame(sequence as f32));
            assert_eq!(buffer.read_into(&mut out).result, PlayoutResult::Priming);
        }
        buffer.write(3, &audio_frame(3.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 0 },
            "it starts on the new target, with no silence in front"
        );
        assert_eq!(buffer.ready_frames(), 3);
    }

    /// A change that is reverted before it takes effect cancels out.
    #[test]
    fn opposite_changes_cancel_out() {
        let mut buffer = PlayoutBuffer::new(config(2));
        let mut next = 0;
        periods(&mut buffer, &mut next, 6);

        buffer.set_target_delay_frames(4);
        buffer.set_target_delay_frames(2);

        let results = periods(&mut buffer, &mut next, 2);
        assert_eq!(
            results,
            vec![
                PlayoutResult::Played { sequence: 4 },
                PlayoutResult::Played { sequence: 5 }
            ]
        );
    }

    /// Choosing a preset lands on that preset's delay whichever way the switch
    /// goes. The range it started with must not cut the choice short.
    #[test]
    fn choosing_a_delay_is_not_cut_short_by_the_starting_range() {
        let frame_samples = 4;
        let ring = PlayoutConfig::for_delay(frame_samples, 8).max_delay_frames;
        let mut buffer =
            PlayoutBuffer::with_ring_for(PlayoutConfig::for_delay(frame_samples, 4), ring);

        buffer.set_delay(0);
        assert_eq!(buffer.target_delay_frames(), 0, "balanced to zero-latency");

        buffer.set_delay(8);
        assert_eq!(
            buffer.target_delay_frames(),
            8,
            "zero-latency to high-quality"
        );

        buffer.set_delay(4);
        assert_eq!(buffer.target_delay_frames(), 4);
        buffer.reset();
        assert_eq!(
            buffer.target_delay_frames(),
            4,
            "a reconnect returns to the delay that was chosen, not the first one"
        );
    }

    /// Adaptation after a preset switch works inside the new preset's range,
    /// and `reset` gives back what adaptation took.
    #[test]
    fn a_chosen_delay_sets_the_range_adaptation_moves_in() {
        let ring = PlayoutConfig::for_delay(4, 8).max_delay_frames;
        let mut buffer = PlayoutBuffer::with_ring_for(PlayoutConfig::for_delay(4, 4), ring);

        buffer.set_delay(0);
        let mut next = 0;
        drive(&mut buffer, &mut next, 3, false);
        drive_late(&mut buffer, &mut next, 200);
        assert_eq!(buffer.adapt(), None, "zero-latency stays at zero");

        buffer.set_delay(4);
        buffer.set_target_delay_frames(999);
        assert_eq!(
            buffer.target_delay_frames(),
            PlayoutConfig::for_delay(4, 4).max_delay_frames
        );
        buffer.reset();
        assert_eq!(buffer.target_delay_frames(), 4);
    }

    /// The ring caps the delay: asking for more than it was sized for must not
    /// index past it.
    #[test]
    fn a_delay_beyond_the_ring_is_capped() {
        let mut buffer = PlayoutBuffer::new(config(2));
        buffer.set_delay(100);
        assert!(buffer.target_delay_frames() <= 8);
        buffer.write(0, &audio_frame(1.0));
    }

    /// A read with nothing buffered must wait, not declare a loss: the frame
    /// has not been sent yet, and stepping past it would leave the buffer
    /// ahead of the sender for good.
    #[test]
    fn a_read_with_nothing_buffered_waits_instead_of_concealing() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = audio_frame(0.0);

        buffer.write(0, &audio_frame(0.5));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 0 }
        );

        // Drained. The sender has not sent frame 1 yet.
        for _ in 0..10 {
            out.fill(9.0);
            let read = buffer.read_into(&mut out);
            assert_eq!(
                read.result,
                PlayoutResult::Starved,
                "an empty buffer must wait rather than consume sequence numbers"
            );
            assert_eq!(read.samples, 4, "the device keeps its cadence");
            assert!(out.iter().all(|&s| s == 0.0), "waiting must be silent");
        }
        assert_eq!(
            buffer.stats().frames_concealed,
            0,
            "nothing was lost - the frame had not been sent"
        );

        // When it does arrive, it plays.
        assert_eq!(buffer.write(1, &audio_frame(1.0)), WriteOutcome::Accepted);
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 1 }
        );
        assert_eq!(out, audio_frame(1.0), "the frame must survive the wait");
    }

    /// A gap is only a gap once a later frame proves it. Concealment must still
    /// happen then, or a real loss would stall playback forever.
    #[test]
    fn a_gap_is_concealed_once_a_later_frame_arrives() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = audio_frame(0.0);

        buffer.write(0, &audio_frame(0.5));
        buffer.read_into(&mut out);
        assert_eq!(buffer.read_into(&mut out).result, PlayoutResult::Starved);

        // Frame 1 never arrives, but 2 does.
        buffer.write(2, &audio_frame(2.0));
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Concealed { sequence: 1 },
            "a buffered successor is what makes frame 1 a loss"
        );
        assert_eq!(
            buffer.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 2 }
        );
        assert_eq!(buffer.stats().frames_concealed, 1);
    }

    /// Resetting is what a reconnect does; nothing may survive it.
    #[test]
    fn set_delay_after_a_shrink_restarts_the_clean_window_count() {
        let mut buffer = adaptive(3, 1, 8);
        let mut next = 0;
        drive(&mut buffer, &mut next, 6, false);
        for _ in 0..CLEAN_WINDOWS_BEFORE_SHRINK {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            buffer.adapt();
        }
        drive_late(&mut buffer, &mut next, 40);
        assert_eq!(buffer.adapt(), Some(3), "the shrink bounced");
        for _ in 0..5 {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None);
        }

        buffer.set_delay(3);

        for _ in 0..(CLEAN_WINDOWS_BEFORE_SHRINK - 1) {
            drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
            assert_eq!(buffer.adapt(), None);
        }
        drive(&mut buffer, &mut next, CLEAN_WINDOW, false);
        assert_eq!(buffer.adapt(), Some(2));
    }

    #[test]
    fn reset_while_following_depth_by_rate_brings_rate_back_to_zero() {
        let mut buffer = PlayoutBuffer::new(config(1));
        buffer.follow_depth_by_rate(2, 4);
        let mut out = audio_frame(0.0);
        for sequence in 0..4 {
            buffer.write(sequence, &audio_frame(sequence as f32));
        }
        let _ = buffer.read_into(&mut out);
        assert!(buffer.rate_ppm() > 0.0);

        buffer.reset();

        assert_eq!(buffer.rate_ppm(), 0.0);
        assert_eq!(buffer.smoothed_depth(), None);
    }

    #[test]
    fn reset_clears_everything() {
        let mut buffer = PlayoutBuffer::new(config(1));
        buffer.write(0, &audio_frame(1.0));
        buffer.write(1, &audio_frame(2.0));

        buffer.reset();

        assert_eq!(buffer.ready_frames(), 0);
        assert_eq!(buffer.stats(), PlayoutStats::default());
        assert_eq!(buffer.target_delay_frames(), 1);
    }

    /// A frame longer than a slot cannot be stored, and an empty one is a
    /// decoder bug; both are refused rather than played as something else.
    #[test]
    fn a_frame_that_cannot_be_stored_is_refused() {
        let mut buffer = PlayoutBuffer::new(config(0));

        assert_eq!(buffer.write(0, &[]), WriteOutcome::WrongLength);
        assert_eq!(
            buffer.write(0, &vec![0.5; widest_frame_samples(4) + 1]),
            WriteOutcome::WrongLength,
            "a frame larger than a slot has nowhere to go"
        );
        assert_eq!(buffer.ready_frames(), 0);
        assert_eq!(buffer.stats().frames_written, 0);
    }

    /// Frames keep whatever length they arrive with.
    ///
    /// A peer at another sample rate is resampled before it gets here, and a
    /// rate conversion does not yield a whole number of frames - 44.1k to 48k
    /// is 1.088 frames' worth. Padding or truncating to a fixed size would add
    /// or drop samples, and that is what changes pitch. Playing each frame at
    /// its own length is what keeps the sound at the pitch it was played at.
    #[test]
    fn frames_keep_the_length_they_arrived_with() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = vec![0.0f32; 12];

        // What a 44.1k -> 48k conversion of four-sample frames looks like:
        // alternating 4 and 5 samples, never a constant length.
        let arrivals: [&[f32]; 3] = [&[0.1, 0.2, 0.3, 0.4], &[0.5; 5], &[0.6; 4]];
        for (sequence, samples) in arrivals.iter().enumerate() {
            assert_eq!(
                buffer.write(sequence as u32, samples),
                WriteOutcome::Accepted
            );
        }

        for (sequence, expected) in arrivals.iter().enumerate() {
            let read = buffer.read_into(&mut out);
            assert_eq!(
                read.result,
                PlayoutResult::Played {
                    sequence: sequence as u32
                }
            );
            assert_eq!(
                read.samples,
                expected.len(),
                "frame {} must play at the length it arrived with",
                sequence
            );
            assert_eq!(
                &out[..read.samples],
                *expected,
                "no sample may be added or dropped"
            );
        }
    }

    /// Slots are sized for the frame a peer normally sends, not for the widest
    /// one a conversion can make - the ring is long, and every peer has one.
    #[test]
    fn a_new_ring_holds_one_nominal_frame_per_slot_when_nothing_longer_has_come() {
        let buffer = PlayoutBuffer::new(config(0));

        assert!(buffer.slots.len() > 1);
        assert!(buffer.slots.iter().all(|slot| slot.samples.len() == 4));
        assert!(
            4 < buffer.config.slot_samples(),
            "the slot limit that write() enforces is still the wide one"
        );
    }

    /// A slot grows when a longer frame lands in it, up to the widest the
    /// buffer accepts, and a shorter frame after that reads back at its own
    /// length with none of the longer frame's samples.
    #[test]
    fn a_slot_that_grew_for_a_long_frame_still_plays_a_short_one_exactly() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = vec![0.0f32; widest_frame_samples(4)];
        let widest = vec![0.25f32; widest_frame_samples(4)];
        let ring = buffer.slots.len() as u32;

        assert_eq!(buffer.write(0, &widest), WriteOutcome::Accepted);
        let read = buffer.read_into(&mut out);
        assert_eq!(read.samples, widest.len());
        assert_eq!(&out[..read.samples], &widest[..]);

        // The same slot again, a whole lap later, with a short frame
        let short = [0.5f32, -0.5, 0.75];
        let mut last = read;
        for sequence in 1..=ring {
            assert_eq!(buffer.write(sequence, &short), WriteOutcome::Accepted);
            last = buffer.read_into(&mut out);
        }
        assert_eq!(last.result, PlayoutResult::Played { sequence: ring });
        assert_eq!(last.samples, short.len());
        assert_eq!(&out[..last.samples], &short[..]);
    }

    /// Concealment lasts as long as the frame it stands in for, so a loss does
    /// not shift the timing of everything after it.
    #[test]
    fn concealment_matches_the_length_of_what_it_replaces() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = vec![0.0f32; 12];

        buffer.write(0, &[0.5; 5]);
        let played = buffer.read_into(&mut out);
        assert_eq!(played.samples, 5);

        buffer.write(2, &[0.5; 5]);
        let concealed = buffer.read_into(&mut out);
        assert_eq!(concealed.result, PlayoutResult::Concealed { sequence: 1 });
        assert_eq!(
            concealed.samples, 5,
            "the gap must be as long as the audio it replaces"
        );
    }

    /// One tick: the sender delivers the frames due (`deliver` says which) and
    /// the device reads once unless it is stalled. Returns what the read made.
    fn tick(
        buffer: &mut PlayoutBuffer,
        deliver: &[u32],
        read: bool,
        out: &mut [f32],
    ) -> Option<PlayoutResult> {
        for &sequence in deliver {
            buffer.write(sequence, &audio_frame(sequence as f32));
        }
        read.then(|| buffer.read_into(out).result)
    }

    /// The sender keeps its pace and the device reads at the same pace on
    /// average, but now and then the device does not read for a few ticks. The
    /// frames that arrive meanwhile stay, so the buffer holds more than the
    /// target from then on. It must give them back.
    #[test]
    fn frames_that_piled_up_while_the_device_did_not_read_are_given_back() {
        const TARGET: u32 = 2;
        let mut buffer = PlayoutBuffer::new(config(TARGET));
        let mut out = audio_frame(0.0);
        let mut results = Vec::new();

        for t in 0..3_000u32 {
            let stalled = (100..300).contains(&t) && t % 100 < 3;
            results.extend(tick(&mut buffer, &[t], !stalled, &mut out));
        }

        assert_eq!(
            buffer.ready_frames() as u32,
            TARGET,
            "what is held is the target again"
        );
        let stats = buffer.stats();
        assert_eq!(stats.frames_trimmed, 6, "the six frames that piled up");
        assert_eq!(stats.resyncs, 0);
        assert!(
            !results.contains(&PlayoutResult::Starved) && stats.frames_concealed == 0,
            "giving the frames back is a skip, not a gap"
        );
    }

    /// Everything the buffer holds beyond the target goes in one skip, from the
    /// play position, so the stream carries on from the frame after the ones
    /// discarded rather than stepping down a frame at a time.
    #[test]
    fn the_excess_is_discarded_in_one_skip_from_the_play_position() {
        let mut buffer = PlayoutBuffer::new(config(1));
        let mut out = audio_frame(0.0);

        for t in 0..40u32 {
            let stalled = (10..14).contains(&t);
            tick(&mut buffer, &[t], !stalled, &mut out);
        }
        assert_eq!(buffer.ready_frames(), 5, "four frames piled up on the one");

        let mut skipped = Vec::new();
        let mut last = None;
        for t in 40..40 + 2 * DEPTH_WINDOW_READS {
            if let Some(PlayoutResult::Played { sequence }) =
                tick(&mut buffer, &[t], true, &mut out)
            {
                if let Some(last) = last {
                    if sequence != last + 1 {
                        skipped.push((last, sequence));
                    }
                }
                last = Some(sequence);
            }
        }

        assert_eq!(skipped.len(), 1, "one skip: {:?}", skipped);
        let (before, after) = skipped[0];
        assert_eq!(after - before - 1, 4, "the four frames that piled up");
        assert_eq!(buffer.ready_frames(), 1);
    }

    /// The last frame of excess is the playing phase, not delay for nothing:
    /// one frame more than the target is left alone.
    #[test]
    fn a_single_frame_beyond_the_target_is_left_alone() {
        let mut buffer = PlayoutBuffer::new(config(2));
        let mut out = audio_frame(0.0);

        for t in 0..4 * DEPTH_WINDOW_READS {
            let stalled = t == 20;
            tick(&mut buffer, &[t], !stalled, &mut out);
        }

        assert_eq!(buffer.stats().frames_trimmed, 0);
        assert_eq!(buffer.ready_frames(), 3);
    }

    /// A link that delivers in bursts needs the depth it settles at: the
    /// buffer runs down towards empty before each burst, so it is never deeper
    /// than the target for a whole window and nothing is discarded.
    #[test]
    fn a_depth_the_link_keeps_needing_is_kept() {
        let mut buffer = PlayoutBuffer::new(config(2));
        let mut out = audio_frame(0.0);
        let mut held: Vec<u32> = Vec::new();
        let mut results = Vec::new();

        for t in 0..6 * DEPTH_WINDOW_READS {
            let mut deliver = Vec::new();
            match t % 50 {
                10..=12 => held.push(t),
                13 => {
                    deliver.append(&mut held);
                    deliver.push(t);
                }
                _ => deliver.push(t),
            }
            results.extend(tick(&mut buffer, &deliver, true, &mut out));
        }

        assert_eq!(buffer.stats().frames_trimmed, 0);
        assert_eq!(buffer.stats().resyncs, 0);
        assert!(
            results.iter().all(|r| !matches!(r, PlayoutResult::Padded)),
            "the target never moved"
        );
    }

    /// Passthrough has the same problem and the same cure: a frame or two
    /// beyond what it promises is discarded once it has stayed for a whole
    /// window.
    #[test]
    fn passthrough_gives_back_what_piled_up_too() {
        let mut buffer = PlayoutBuffer::new(config(0));
        let mut out = audio_frame(0.0);

        for t in 0..3 * DEPTH_WINDOW_READS {
            let stalled = (10..14).contains(&t);
            tick(&mut buffer, &[t], !stalled, &mut out);
        }

        assert_eq!(buffer.ready_frames(), 0, "nothing is held back");
        assert_eq!(buffer.stats().frames_trimmed, 4);
    }
}
