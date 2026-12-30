//! Audio as it travels between peers, and the one path received audio takes.
//!
//! The CLI and the GUI both run sessions. Everything between the socket and
//! the output callback - decoding, sample-rate conversion, the play-out buffer
//! and its concealment - lives here, so the two cannot drift apart: a problem
//! with jitter or loss reproduces in the CLI exactly as the app would play it.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};
use std::time::{Duration, Instant};

use super::codec::{create_codec, AudioCodec, CodecConfig, CodecError, CodecType};
use super::flight::{FlightRecorder, Kind};
use super::playout::{
    widest_frame_samples, Grant, PlayoutBuffer, PlayoutConfig, PlayoutRead, PlayoutResult,
    PlayoutStats, WriteOutcome, ADAPT_INTERVAL, WIDEST_PACKET_SAMPLES,
};
use super::preset::AudioPreset;
use super::resampler::{AudioResampler, CaptureResampler, FastResampler, ResamplerError};
use super::seam::Seam;
use super::stretch::{StretchStats, Stretcher};

/// Channels carried on the wire.
///
/// The sender transmits stereo with its own pan already applied, so the receive
/// path is stereo throughout - including the resampler.
pub const WIRE_CHANNELS: usize = 2;

/// How long the audio callback keeps trying the play-out lock before giving up
/// the frame. The network side holds it for about 40 ns while it stores one
/// frame, but a holder that is stalled for 10-100 us (measured on a loaded
/// machine, one store in a few thousand) would outlast a count of tries, which
/// is a different length of time on every CPU. 50 us is under 4% of a
/// 64-sample callback.
const PLAYOUT_LOCK_BUDGET: Duration = Duration::from_micros(50);

/// The clock is read once per this many failed tries, so waiting stays cheap.
const PLAYOUT_LOCK_TRIES_PER_CLOCK_READ: u32 = 4;

/// What following the peer's sample rate changed.
#[derive(Debug)]
pub enum PeerRateChange {
    /// The rate is the one already being followed.
    Unchanged,
    /// The peer runs at another rate; its audio is converted from now on.
    Resampling {
        from: u32,
        to: u32,
        /// Delay the conversion adds.
        latency_ms: f32,
    },
    /// The peer runs at our rate; nothing is converted.
    Passthrough,
    /// A converter could not be built. Audio plays unconverted.
    Failed(ResamplerError),
}

impl PeerRateChange {
    /// Says in the log what following the rate of `peer` came to, where we run at `our_rate`.
    pub fn log(&self, peer: &impl std::fmt::Display, our_rate: u32) {
        match self {
            PeerRateChange::Unchanged => {}
            PeerRateChange::Resampling {
                from,
                to,
                latency_ms,
            } => tracing::info!(
                "Resampler created for {}: {} Hz -> {} Hz (latency: {:.2} ms)",
                peer,
                from,
                to,
                latency_ms
            ),
            PeerRateChange::Passthrough => tracing::info!(
                "Resampler disabled for {}: peer rate matches local rate ({} Hz)",
                peer,
                our_rate
            ),
            PeerRateChange::Failed(e) => {
                tracing::warn!("Failed to create resampler: {}", e)
            }
        }
    }
}

/// Decoder with the scratch frame it decodes into, so decoding allocates
/// nothing per packet.
struct Decoder {
    codec: Box<dyn AudioCodec>,
    frame: Vec<f32>,
}

/// Received audio, from payload to output callback.
///
/// Cheap to clone: every clone shares the same buffer, so one goes to the
/// network callback and another to the output callback.
#[derive(Clone)]
pub struct ReceivePath {
    playout: Arc<Mutex<PlayoutBuffer>>,
    decoder: Arc<Mutex<Decoder>>,
    resampler: Arc<Mutex<Option<Box<dyn AudioResampler>>>>,
    /// Peer rate being followed; 0 until the peer has said.
    peer_rate: Arc<AtomicU32>,
    /// Channels the peer captures and sends (1 = mono, 2 = stereo), which
    /// decides what the listener's pan means ([`pan_received`]).
    peer_channels: Arc<AtomicU32>,
    sample_rate: u32,
    frame_size: u32,
    /// What went wrong with the audio, and when; see [`FlightRecorder`].
    flight: Arc<FlightRecorder>,
    /// When the last frame was handed over, in the recorder's microseconds;
    /// 0 before the first.
    last_arrival_us: Arc<AtomicU64>,
    /// The play-out delay in force, mirrored out of the buffer so that reading
    /// it takes no lock. The loop that carries the statistics asks every turn,
    /// and each ask that held the buffer was a chance for the output callback
    /// to find it held and play a frame of silence.
    delay: Arc<AtomicU32>,
    /// Whether a frame has played since the buffer was last started over, so
    /// silence before the first is not counted as trouble.
    started: Arc<AtomicBool>,
    /// When the device last asked for a frame, in the recorder's microseconds;
    /// 0 before the first.
    last_read_us: Arc<AtomicU64>,
    /// Where the last frame handed to the device ended, so a cut in the
    /// signal can be joined (see [`Seam`]). Only the output callback uses it.
    seam: Arc<Mutex<Seam>>,
    /// Plays a little faster or slower when the buffer holds too much or too
    /// little. Only the output callback uses it.
    stretcher: Arc<Mutex<Stretcher>>,
}

impl ReceivePath {
    /// A receive path for stereo frames of `frame_size` samples per channel,
    /// held back by `target_delay_frames`.
    pub fn new(
        codec_type: CodecType,
        sample_rate: u32,
        frame_size: u32,
        target_delay_frames: u32,
    ) -> Result<Self, CodecError> {
        Self::with_flight(
            codec_type,
            sample_rate,
            frame_size,
            target_delay_frames,
            FlightRecorder::new(),
        )
    }

    fn with_flight(
        codec_type: CodecType,
        sample_rate: u32,
        frame_size: u32,
        target_delay_frames: u32,
        flight: Arc<FlightRecorder>,
    ) -> Result<Self, CodecError> {
        let codec = create_codec(&CodecConfig {
            codec_type,
            sample_rate,
            channels: WIRE_CHANNELS as u16,
            frame_size,
            bitrate: 0,
        })?;
        let frame_samples = frame_size as usize * WIRE_CHANNELS;

        // The ring is sized for the largest preset, so switching preset in a
        // session never needs a bigger one.
        let largest_preset_delay = AudioPreset::all()
            .iter()
            .map(AudioPreset::jitter_buffer_frames)
            .max()
            .unwrap_or(0);
        let ring_delay_frames =
            PlayoutConfig::for_delay(frame_samples, largest_preset_delay).max_delay_frames;
        // ... and for the longest buffer a participant may be given, counted in
        // the shortest packet. A restarted stream is still told from a
        // late one by the distance the preset-sized ring has.
        let widest_ring_frames =
            ring_delay_frames.max(super::peer_buffer::ring_frames(sample_rate));

        let mut playout = PlayoutBuffer::with_ring_and_basis(
            PlayoutConfig::for_delay(frame_samples, target_delay_frames),
            widest_ring_frames,
            ring_delay_frames,
        );
        playout.enable_waveform_concealment(WIRE_CHANNELS, sample_rate);
        playout.set_starved_prediction(true);
        playout.follow_depth_by_rate(WIRE_CHANNELS, sample_rate);

        Ok(Self {
            delay: Arc::new(AtomicU32::new(target_delay_frames)),
            playout: Arc::new(Mutex::new(playout)),
            decoder: Arc::new(Mutex::new(Decoder {
                codec,
                // The peer's frame is as long as its own buffer size makes
                // it, which can be more than ours
                frame: vec![0.0; frame_samples.max(WIDEST_PACKET_SAMPLES)],
            })),
            resampler: Arc::new(Mutex::new(None)),
            peer_rate: Arc::new(AtomicU32::new(0)),
            // Stereo until the peer announces its own count
            peer_channels: Arc::new(AtomicU32::new(WIRE_CHANNELS as u32)),
            sample_rate,
            frame_size,
            flight,
            last_arrival_us: Arc::new(AtomicU64::new(0)),
            started: Arc::new(AtomicBool::new(false)),
            last_read_us: Arc::new(AtomicU64::new(0)),
            seam: Arc::new(Mutex::new(Seam::default())),
            stretcher: Arc::new(Mutex::new(Stretcher::new(
                sample_rate,
                widest_frame_samples(frame_samples),
            ))),
        })
    }

    /// The recorder this path writes to, for whoever wants to report on it.
    pub fn flight(&self) -> &Arc<FlightRecorder> {
        &self.flight
    }

    /// The rate the path plays at.
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Length of one frame at the session's rate, in microseconds.
    pub fn frame_us(&self) -> u64 {
        self.frame_size as u64 * 1_000_000 / self.sample_rate.max(1) as u64
    }

    /// Interleaved samples in one nominal frame. What the output device should
    /// be opened with.
    pub fn frame_samples(&self) -> usize {
        self.frame_size as usize * WIRE_CHANNELS
    }

    /// Interleaved samples in the longest frame [`ReceivePath::read_into`]
    /// hands over: what a reader's buffer has to hold for no frame to be cut
    /// short. Longer than [`ReceivePath::frame_samples`], because a peer's
    /// buffer size and sample rate are its own.
    pub fn widest_frame_samples(&self) -> usize {
        widest_frame_samples(self.frame_samples())
    }

    /// Hands a received payload to the play-out buffer, reporting whether it
    /// was stored.
    ///
    /// Called from the network side, never from the audio callback: decoding
    /// happens here so the frame is ready by the time its turn comes.
    pub fn receive(&self, sequence: u32, payload: &[u8]) -> bool {
        self.note_arrival();
        let mut decoder = match self.decoder.lock() {
            Ok(decoder) => decoder,
            Err(_) => return false,
        };
        let Decoder { codec, frame } = &mut *decoder;
        let decoded = match codec.decode_into(payload, frame) {
            Ok(len) => &frame[..len],
            Err(e) => {
                tracing::warn!("Discarding undecodable audio frame: {}", e);
                return false;
            }
        };

        // A peer at another sample rate is converted before it is stored, and
        // the converted frame keeps whatever length the conversion produced -
        // padding it to a fixed size would change pitch.
        match self.resampler.lock() {
            Ok(mut guard) => match guard.as_mut() {
                Some(resampler) => match resampler.process(decoded) {
                    Ok(converted) if !converted.is_empty() => self.store(sequence, &converted),
                    // Nothing to store for this packet's turn, which will
                    // have to be concealed
                    Ok(_) => {
                        self.flight.note(Kind::Unconverted, 0);
                        false
                    }
                    Err(e) => {
                        tracing::warn!("Resampling failed, playing unconverted: {}", e);
                        self.store(sequence, decoded)
                    }
                },
                None => self.store(sequence, decoded),
            },
            Err(_) => self.store(sequence, decoded),
        }
    }

    /// Fills `out` with the next frame. Called from the audio callback.
    ///
    /// Never blocks: if the network side holds the buffer, the lock is tried
    /// again for a bounded time (the holder lets go within tens of
    /// nanoseconds unless it is stalled). If it is still held, the result is one nominal frame of
    /// silence, reported as [`PlayoutResult::Priming`]. One frame lost that
    /// way cannot stall the device, and it lasts no longer than the frame it
    /// stands in for.
    pub fn read_into(&self, out: &mut [f32]) -> PlayoutRead {
        self.read_pausing(out, std::hint::spin_loop)
    }

    /// [`Self::read_into`], with what is done between two tries of the lock
    /// given by the caller.
    fn read_pausing(&self, out: &mut [f32], pause: impl FnMut()) -> PlayoutRead {
        self.flight.count_read();
        self.note_read_time();
        let (read, trimmed, filled, ppm) = match self.lock_playout(pause) {
            Some(mut buffer) => {
                let before = buffer.stats();
                let read = buffer.read_into(out);
                let ppm = buffer.rate_ppm();
                let after = buffer.stats();
                let trimmed = after.frames_trimmed - before.frames_trimmed;
                if trimmed > 0 {
                    self.flight.note(Kind::Trimmed, trimmed);
                }
                (
                    read,
                    trimmed > 0,
                    after.frames_filled > before.frames_filled,
                    ppm,
                )
            }
            None => {
                self.flight.note(Kind::Busy, 0);
                let samples = self.frame_samples().min(out.len());
                out[..samples].fill(0.0);
                let (read, cut) = self.stretched(
                    out,
                    PlayoutRead {
                        result: PlayoutResult::Priming,
                        samples,
                    },
                    0.0,
                    false,
                );
                return self.joined(out, read, cut, false);
            }
        };
        match read.result {
            PlayoutResult::Played { .. } => self.started.store(true, Ordering::Relaxed),
            PlayoutResult::Concealed { .. } => self.flight.note(Kind::Concealed, 0),
            PlayoutResult::Starved => self.flight.note(Kind::Starved, 0),
            PlayoutResult::Padded => self.flight.note(Kind::Padded, 0),
            PlayoutResult::Priming if self.started.load(Ordering::Relaxed) => {
                self.flight.note(Kind::Primed, 0)
            }
            PlayoutResult::Priming => {}
        }
        // What is played continues the audio before it when the frame was
        // played as it came and nothing was skipped before it
        let continuous = matches!(read.result, PlayoutResult::Played { .. }) && !trimmed;
        let (read, cut) = self.stretched(out, read, ppm, continuous);
        self.joined(out, read, trimmed || cut, filled)
    }

    /// Plays `read` a little faster or slower as `ppm` asks, by taking a
    /// sample frame out of it or putting one in. A read that is not a
    /// whole frame played as it came (silence, concealment) ends what was going
    /// on instead. The read is let through as it is if the stretcher is held.
    fn stretched(
        &self,
        out: &mut [f32],
        read: PlayoutRead,
        ppm: f32,
        continuous: bool,
    ) -> (PlayoutRead, bool) {
        let Ok(mut stretcher) = self.stretcher.try_lock() else {
            return (read, false);
        };
        let before = stretcher.stats().cut_short;
        let samples = stretcher.process(out, read.samples, ppm, continuous);
        let cut = stretcher.stats().cut_short > before;
        (PlayoutRead { samples, ..read }, cut)
    }

    /// Takes the play-out lock without blocking, trying again while it is only
    /// held (not poisoned) for up to [`PLAYOUT_LOCK_BUDGET`].
    fn lock_playout(&self, mut pause: impl FnMut()) -> Option<MutexGuard<'_, PlayoutBuffer>> {
        let start = Instant::now();
        let mut failed = 0u32;
        loop {
            match self.playout.try_lock() {
                Ok(guard) => return Some(guard),
                Err(TryLockError::WouldBlock) => pause(),
                Err(TryLockError::Poisoned(_)) => return None,
            }
            failed += 1;
            if failed.is_multiple_of(PLAYOUT_LOCK_TRIES_PER_CLOCK_READ)
                && start.elapsed() >= PLAYOUT_LOCK_BUDGET
            {
                return None;
            }
        }
    }

    /// Joins what was just read to what was played before it. Anything but a
    /// frame that follows the last one - silence where a frame was due,
    /// concealment, a frame skipped to lower the delay - puts a step in the
    /// waveform, which is heard as a click.
    ///
    /// A gap the buffer filled with sound that continues the signal (`filled`) is not a cut:
    /// the fill starts from the last sample played and is cross-faded into the frame after it.
    fn joined(
        &self,
        out: &mut [f32],
        read: PlayoutRead,
        skipped: bool,
        filled: bool,
    ) -> PlayoutRead {
        let broken = skipped || !(filled || matches!(read.result, PlayoutResult::Played { .. }));
        let len = read.samples.min(out.len());
        // A reset holds the seam for an instant; that one read goes unjoined
        if let Ok(mut seam) = self.seam.try_lock() {
            seam.smooth(&mut out[..len], broken);
        }
        read
    }

    /// Drops everything waiting. Called when the link is (re-)established:
    /// sequence numbers carry on from before an outage, so stale frames would
    /// otherwise play out of order.
    pub fn reset(&self) {
        self.change_buffer(PlayoutBuffer::reset);
        self.started.store(false, Ordering::Relaxed);
        if let Ok(mut seam) = self.seam.lock() {
            *seam = Seam::restarted();
        }
        if let Ok(mut stretcher) = self.stretcher.lock() {
            stretcher.reset();
        }
    }

    /// Chooses whether the buffer is kept at its target by playing a little
    /// faster or slower (on, from the start) or by skipping and waiting, as
    /// before (off), to compare the two.
    pub fn set_rate_following(&self, on: bool) {
        if let Ok(mut buffer) = self.playout.lock() {
            if on {
                buffer.follow_depth_by_rate(WIRE_CHANNELS, self.sample_rate);
            } else {
                buffer.stop_following_depth_by_rate();
            }
        }
    }

    /// Frames waiting in the buffer now, the one about to be played included
    pub fn held_frames(&self) -> usize {
        self.playout
            .lock()
            .map(|buffer| buffer.ready_frames())
            .unwrap_or_default()
    }

    /// How the buffer has been played faster or slower so far
    pub fn stretch_stats(&self) -> StretchStats {
        self.stretcher
            .lock()
            .map(|stretcher| stretcher.stats())
            .unwrap_or_default()
    }

    /// How much faster (positive) or slower (negative) than it was sent the
    /// audio is asked to be played now, in parts per million
    pub fn rate_ppm(&self) -> f32 {
        self.playout
            .lock()
            .map(|buffer| buffer.rate_ppm())
            .unwrap_or_default()
    }

    /// Switches filling gaps with sound that continues what was heard on or off.
    /// It is on from the start; off is the plain repeat-and-fade, for comparing the two.
    pub fn set_waveform_concealment(&self, on: bool) {
        if let Ok(mut buffer) = self.playout.lock() {
            if on {
                buffer.enable_waveform_concealment(WIRE_CHANNELS, self.sample_rate);
            } else {
                buffer.disable_waveform_concealment();
            }
        }
    }

    /// Chooses whether a stall of the link, when nothing at all has arrived, is bridged with a
    /// prediction of the sound (on, the start) or with silence (off).
    pub fn set_starved_prediction(&self, on: bool) {
        if let Ok(mut buffer) = self.playout.lock() {
            buffer.set_starved_prediction(on);
        }
    }

    /// Chooses a new play-out delay, as a preset switch does. What is held
    /// moves to it: silence goes in to raise the delay and frames are skipped
    /// to lower it.
    pub fn set_delay_frames(&self, frames: u32) {
        self.change_buffer(|buffer| buffer.set_delay(frames));
    }

    /// Holds the delay at `frames` whatever the link does: the user chose it.
    /// Returns the delay in force.
    pub fn pin_delay_frames(&self, frames: u32) -> u32 {
        self.change_buffer(|buffer| buffer.pin_delay(frames))
            .unwrap_or_else(|| self.delay_frames())
    }

    /// Goes back to the delay the preset asks for, adapting to the link.
    pub fn unpin_delay(&self) {
        self.change_buffer(PlayoutBuffer::unpin_delay);
    }

    /// Holds the delay to what a participant asked for, or lets go of it.
    /// Returns the delay the ask holds it to, in frames.
    pub fn set_grant(&self, grant: Option<Grant>) -> u32 {
        self.change_buffer(|buffer| buffer.set_grant(grant))
            .unwrap_or(0)
    }

    /// The delay an accepted ask holds the buffer to at least, in frames; 0
    /// without one.
    pub fn floor_frames(&self) -> u32 {
        self.playout
            .lock()
            .map_or(0, |buffer| buffer.floor_frames())
    }

    /// The play-out delay in force, in frames.
    ///
    /// Read from the buffer rather than remembered by the caller, because
    /// adaptation and a reconnect move it too.
    pub fn delay_frames(&self) -> u32 {
        self.delay.load(Ordering::Relaxed)
    }

    /// Lets the delay follow the link over the time since the last call.
    /// Returns the new delay when it moved. Call it every [`ADAPT_INTERVAL`].
    pub fn adapt(&self) -> Option<u32> {
        self.adapt_over(ADAPT_INTERVAL)
    }

    /// [`Self::adapt`] for a call made `elapsed` after the previous one.
    pub fn adapt_over(&self, elapsed: std::time::Duration) -> Option<u32> {
        self.change_buffer(|buffer| buffer.adapt_over(elapsed))
            .flatten()
    }

    fn change_buffer<T>(&self, change: impl FnOnce(&mut PlayoutBuffer) -> T) -> Option<T> {
        let mut buffer = self.playout.lock().ok()?;
        let changed = change(&mut buffer);
        self.delay
            .store(buffer.target_delay_frames(), Ordering::Relaxed);
        Some(changed)
    }

    /// Converts the peer's audio when it runs at another sample rate.
    /// Call it whenever the peer reports its rate.
    pub fn follow_peer_rate(&self, peer_rate: u32) -> PeerRateChange {
        if self.peer_rate.swap(peer_rate, Ordering::SeqCst) == peer_rate {
            return PeerRateChange::Unchanged;
        }

        if peer_rate == self.sample_rate {
            self.set_resampler(None);
            return PeerRateChange::Passthrough;
        }

        match FastResampler::with_channels(
            peer_rate,
            self.sample_rate,
            // Not our buffer size: a packet shorter than the chunk would
            // only be gathered, leaving its own turn with nothing to play
            CaptureResampler::CHUNK_FRAMES,
            WIRE_CHANNELS,
        ) {
            Ok(resampler) => {
                let latency_ms = resampler.latency_ms(self.sample_rate);
                self.set_resampler(Some(Box::new(resampler)));
                PeerRateChange::Resampling {
                    from: peer_rate,
                    to: self.sample_rate,
                    latency_ms,
                }
            }
            Err(e) => {
                self.set_resampler(None);
                PeerRateChange::Failed(e)
            }
        }
    }

    /// Follows what the peer reported of its audio: its sample rate, then how many channels it
    /// sends. Call it whenever the peer reports; the rate's change is what to log.
    pub fn follow_peer(&self, reported: &crate::network::PeerLatencyInfo) -> PeerRateChange {
        let change = self.follow_peer_rate(reported.sample_rate);
        self.follow_peer_channels(reported.channel_count);
        change
    }

    /// Records how many channels the peer sends. Call it whenever the peer
    /// reports them; the output callback reads it without a lock.
    pub fn follow_peer_channels(&self, peer_channels: u8) {
        self.peer_channels
            .store(u32::from(peer_channels), Ordering::Relaxed);
    }

    /// Channels the peer sends: what it last reported, or what a peer that
    /// predates the report sends.
    pub fn peer_channels(&self) -> u8 {
        self.peer_channels.load(Ordering::Relaxed) as u8
    }

    /// What has happened to received frames so far.
    pub fn stats(&self) -> PlayoutStats {
        self.playout
            .lock()
            .map(|buffer| buffer.stats())
            .unwrap_or_default()
    }

    fn store(&self, sequence: u32, samples: &[f32]) -> bool {
        let (outcome, jump) = match self.playout.lock() {
            Ok(mut buffer) => {
                let outcome = buffer.write(sequence, samples);
                (outcome, buffer.stats().last_resync_distance)
            }
            Err(_) => return false,
        };
        match outcome {
            WriteOutcome::Accepted => {
                self.flight.count_write();
                true
            }
            WriteOutcome::Resynced => {
                self.flight.count_write();
                self.flight.note(Kind::Resynced, jump as u64);
                true
            }
            WriteOutcome::Late => {
                self.flight.note(Kind::LateFrame, 0);
                false
            }
            WriteOutcome::Duplicate | WriteOutcome::WrongLength => false,
        }
    }

    /// Notes when the device asked, if it asked late or asked again at once. The
    /// device's rhythm is what the play-out buffer's depth has to absorb: a
    /// callback that comes late or brings several frames' worth of asks starves
    /// a buffer that holds one frame, whatever the link did.
    fn note_read_time(&self) {
        let now = self.flight.now_us().max(1);
        let last = self.last_read_us.swap(now, Ordering::Relaxed);
        if last == 0 {
            return;
        }
        let gap = now.saturating_sub(last);
        if gap > 2 * self.frame_us() {
            self.flight.note(Kind::ReadGap, gap);
        } else if gap < self.frame_us() / 4 {
            self.flight.note(Kind::ReadBurst, gap);
        }
    }

    /// Notes a gap of more than two frames since the previous frame was handed
    /// over. It is measured here, on the network side, so a thread that was
    /// away shows the same as a link that was slow: which of the two it was is
    /// what the thread's own stall record is for.
    fn note_arrival(&self) {
        let now = self.flight.now_us().max(1);
        let last = self.last_arrival_us.swap(now, Ordering::Relaxed);
        let gap = now.saturating_sub(last);
        if last != 0 && gap > 2 * self.frame_us() {
            self.flight.note(Kind::LateArrival, gap);
        }
    }

    fn set_resampler(&self, resampler: Option<Box<dyn AudioResampler>>) {
        if let Ok(mut guard) = self.resampler.lock() {
            *guard = resampler;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::pan_received;
    use crate::audio::seam::SEAM_FRAMES;

    fn pcm(samples: &[f32]) -> Vec<u8> {
        let mut bytes = Vec::new();
        crate::audio::encode_packed_exact(samples, 2, &mut bytes);
        bytes
    }

    /// What came through the 24-bit wire is what went in, to within 24 bits
    fn assert_close(played: &[f32], sent: &[f32]) {
        assert_eq!(played.len(), sent.len());
        for (played, sent) in played.iter().zip(sent) {
            assert!(
                (played - sent).abs() <= 0.5 / 8_388_608.0,
                "{played} is not {sent}"
            );
        }
    }

    fn stereo_frame(frame_size: u32, value: f32) -> Vec<f32> {
        vec![value; frame_size as usize * WIRE_CHANNELS]
    }

    /// The bug this guards: the frame the decoder wrote into was as long as
    /// our own buffer size, so a peer running a larger one could not be
    /// decoded. None of their audio was played, while they heard us.
    #[test]
    fn a_peer_runs_a_larger_buffer_than_ours_plays_their_frames_whole() {
        for (ours, theirs) in [(64, 128), (32, 128), (32, 64)] {
            let path =
                ReceivePath::new(CodecType::Pcm, 48000, ours, 0).expect("PCM is always available");
            let sent: Vec<f32> = (0..theirs * WIRE_CHANNELS as u32)
                .map(|i| i as f32 / 1000.0)
                .collect();

            assert!(
                path.receive(0, &pcm(&sent)),
                "a frame of {theirs} is stored by a path of {ours}"
            );
            let mut out = vec![9.0; path.widest_frame_samples()];
            let read = path.read_into(&mut out);

            assert_eq!(read.result, PlayoutResult::Played { sequence: 0 });
            assert_close(&out[..read.samples], &sent);
        }
    }

    /// The longest frame there is: a packet filled to the limit, from a peer
    /// whose rate is converted by the widest ratio the app offers.
    #[test]
    fn the_longest_packet_from_a_peer_at_the_lowest_rate_is_stored_and_fits_the_widest_frame() {
        let path = ReceivePath::new(CodecType::Pcm, 96000, 32, 0).expect("PCM is always available");
        path.follow_peer_rate(44100);
        let longest = WIDEST_PACKET_SAMPLES / WIRE_CHANNELS * WIRE_CHANNELS;
        let sent = vec![0.25; longest];

        for sequence in 0..8 {
            assert!(path.receive(sequence, &pcm(&sent)));
        }
        let mut out = vec![0.0; path.widest_frame_samples()];
        let mut played = 0;
        for _ in 0..8 {
            let read = path.read_into(&mut out);
            assert!(
                read.samples < out.len(),
                "a frame filled the reader's buffer"
            );
            if matches!(read.result, PlayoutResult::Played { .. }) {
                played += read.samples;
            }
        }

        let converted = longest * 8 * 96000 / 44100;
        assert!(
            played > converted * 3 / 4,
            "{played} samples played of about {converted}"
        );
    }

    /// A payload handed to the receive path comes out of the output side
    /// decoded, in order, after the configured delay - the same route for
    /// every interface.
    #[test]
    fn a_received_payload_plays_after_the_configured_delay() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 64, 2).expect("PCM is always available");
        let mut out = stereo_frame(64, 9.0);

        for sequence in 0..2 {
            assert!(path.receive(
                sequence,
                &pcm(&stereo_frame(64, (sequence as f32 + 1.0) / 4.0))
            ));
            assert_eq!(path.read_into(&mut out).result, PlayoutResult::Priming);
            assert!(out.iter().all(|&s| s == 0.0), "priming must be silent");
        }

        assert!(path.receive(2, &pcm(&stereo_frame(64, 0.75))));
        let read = path.read_into(&mut out);
        assert_eq!(read.result, PlayoutResult::Played { sequence: 0 });
        assert_eq!(read.samples, 128);
        // The start rises from silence (see `Seam`); the rest is the frame
        assert_eq!(
            out[2 * SEAM_FRAMES..],
            stereo_frame(64, 0.25)[2 * SEAM_FRAMES..],
            "the oldest frame plays first"
        );
        assert_eq!(path.stats().frames_played, 1);
    }

    /// A frame that never arrives is concealed rather than skipped, so the
    /// frames after it keep their timing.
    #[test]
    fn a_missing_frame_is_concealed_in_its_slot() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 64, 0).expect("PCM is always available");
        let mut out = stereo_frame(64, 0.0);

        path.receive(0, &pcm(&stereo_frame(64, 0.5)));
        assert_eq!(
            path.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 0 }
        );

        // 1 is lost; 2 arrives.
        path.receive(2, &pcm(&stereo_frame(64, 0.25)));
        assert_eq!(
            path.read_into(&mut out).result,
            PlayoutResult::Concealed { sequence: 1 }
        );
        assert_eq!(
            path.read_into(&mut out).result,
            PlayoutResult::Played { sequence: 2 }
        );
        // Joined to the concealment for the first millisecond (see `Seam`)
        assert_eq!(
            out[2 * SEAM_FRAMES..],
            stereo_frame(64, 0.25)[2 * SEAM_FRAMES..]
        );

        let stats = path.stats();
        assert_eq!((stats.frames_played, stats.frames_concealed), (2, 1));
    }

    /// A payload that does not decode is refused instead of reaching the
    /// buffer as garbage.
    #[test]
    fn an_undecodable_payload_is_not_stored() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");

        assert!(!path.receive(0, &[1, 2, 3, 4]));
        assert_eq!(path.stats().frames_written, 0);
    }

    /// Resetting drops what was waiting, so frames from before an outage
    /// cannot play after it.
    #[test]
    fn reset_discards_waiting_frames() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 1).expect("PCM is always available");
        path.receive(0, &pcm(&stereo_frame(4, 0.5)));
        path.receive(1, &pcm(&stereo_frame(4, 0.5)));

        path.reset();

        let mut out = stereo_frame(4, 9.0);
        assert_eq!(path.read_into(&mut out).result, PlayoutResult::Priming);
        assert_eq!(path.stats(), PlayoutStats::default());
    }

    /// Every preset can be switched to from every other, in a running
    /// session, and lands on its own delay - the range the path started with
    /// does not cut it short.
    #[test]
    fn every_preset_can_be_switched_to_from_every_other() {
        for from in AudioPreset::all() {
            let path = ReceivePath::new(CodecType::Pcm, 48000, 4, from.jitter_buffer_frames())
                .expect("PCM is always available");
            for to in AudioPreset::all() {
                path.set_delay_frames(to.jitter_buffer_frames());
                assert_eq!(
                    path.delay_frames(),
                    to.jitter_buffer_frames(),
                    "{} to {}",
                    from.name(),
                    to.name()
                );
            }
        }
    }

    /// The delay change reaches what plays, not just what is reported: after a
    /// switch to a deeper preset the output is silent for the extra frames and
    /// the buffer then holds the new depth.
    #[test]
    fn a_preset_switch_in_a_running_session_changes_what_is_held() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 1).expect("PCM is always available");
        let mut out = stereo_frame(4, 0.0);
        let mut sequence = 0;
        let mut period = |path: &ReceivePath, out: &mut [f32]| {
            assert!(path.receive(sequence, &pcm(&stereo_frame(4, sequence as f32 + 1.0))));
            sequence += 1;
            path.read_into(out).result
        };

        for _ in 0..4 {
            period(&path, &mut out);
        }

        path.set_delay_frames(3);
        assert_eq!(period(&path, &mut out), PlayoutResult::Padded);
        assert_eq!(period(&path, &mut out), PlayoutResult::Padded);
        assert!(matches!(
            period(&path, &mut out),
            PlayoutResult::Played { .. }
        ));
        assert_eq!(path.stats().frames_concealed, 0);
    }

    /// Adaptation runs on the path the receive loop uses: a lossy stretch
    /// makes the delay grow and says so.
    #[test]
    fn adaptation_through_the_receive_path_grows_the_delay_on_late_frames() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 2).expect("PCM is always available");
        let mut out = stereo_frame(4, 0.0);

        for sequence in 0..4u32 {
            path.receive(sequence, &pcm(&stereo_frame(4, 1.0)));
            path.read_into(&mut out);
        }
        assert_eq!(path.adapt(), None, "no stretch to judge yet");

        // Every other frame arrives six reads after its turn.
        for sequence in 4..60u32 {
            if sequence % 2 == 0 {
                path.receive(sequence, &pcm(&stereo_frame(4, 1.0)));
            }
            path.read_into(&mut out);
            if sequence >= 10 && sequence % 2 == 1 {
                path.receive(sequence - 6, &pcm(&stereo_frame(4, 1.0)));
            }
        }
        assert_eq!(path.adapt(), Some(3));
        assert_eq!(path.delay_frames(), 3);
    }

    /// A peer at another rate is converted, and one at ours is not. Asking
    /// again with the same rate changes nothing.
    #[test]
    fn the_peer_rate_decides_whether_audio_is_converted() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 64, 0).expect("PCM is always available");

        match path.follow_peer_rate(44100) {
            PeerRateChange::Resampling { from, to, .. } => assert_eq!((from, to), (44100, 48000)),
            other => panic!("a 44.1k peer must be converted, got {:?}", other),
        }
        assert!(matches!(
            path.follow_peer_rate(44100),
            PeerRateChange::Unchanged
        ));

        // A converted 44.1k frame is longer than the nominal 48k one, and it
        // is stored at that length rather than cut to size.
        let mut stored = 0;
        for sequence in 0..8 {
            if path.receive(sequence, &pcm(&vec![0.1; 64 * WIRE_CHANNELS])) {
                stored += 1;
            }
        }
        assert!(stored > 0, "converted audio must reach the buffer");
        let mut out = vec![0.0; path.frame_samples() * 3];
        let mut lengths = Vec::new();
        loop {
            let read = path.read_into(&mut out);
            match read.result {
                PlayoutResult::Played { .. } => lengths.push(read.samples),
                _ => break,
            }
        }
        assert!(
            lengths.iter().any(|&len| len != path.frame_samples()),
            "converted frames keep their own length, got {:?}",
            lengths
        );

        assert!(matches!(
            path.follow_peer_rate(48000),
            PeerRateChange::Passthrough
        ));
    }

    /// Plays five seconds of a peer's audio, none of it lost, through a path at
    /// `rate` and `buffer`, reading as much as a device of that rate plays in
    /// the same time. Returns how many frames had to be concealed.
    fn concealed_from_a_peer(rate: u32, buffer: u32, peer_rate: u32, peer_buffer: u32) -> u64 {
        let path = ReceivePath::new(CodecType::Pcm, rate, buffer, 4).expect("PCM is always there");
        path.follow_peer_rate(peer_rate);
        // 256 frames go as two packets of 128
        let packet_frames = peer_buffer.min(128);
        let packet = packet_frames as usize * WIRE_CHANNELS;
        let per_buffer = peer_buffer / packet_frames;
        let payload = pcm(&vec![0.1; packet]);
        let mut out = vec![0.0; path.widest_frame_samples()];
        // Time is counted in units in which both clocks are whole numbers
        let (arrival_step, read_step) = (
            u64::from(peer_buffer) * u64::from(rate),
            u64::from(peer_rate),
        );
        let mut read_until = 0;
        let mut sequence = 0;
        for buffers in 0..u64::from(5 * peer_rate / peer_buffer) {
            let arrives = buffers * arrival_step;
            while read_until < arrives {
                let read = path.read_into(&mut out);
                let frames = match read.samples / WIRE_CHANNELS {
                    0 => u64::from(buffer),
                    frames => frames as u64,
                };
                read_until += frames * read_step;
            }
            for _ in 0..per_buffer {
                path.receive(sequence, &payload);
                sequence += 1;
            }
        }
        path.stats().frames_concealed
    }

    #[test]
    fn when_a_converted_packet_comes_to_nothing_it_is_refused_and_recorded() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 64, 0).expect("PCM is always available");
        path.follow_peer_rate(44100);

        // Fewer frames than the converter takes at a time
        let stored = path.receive(0, &pcm(&[0.1; 4 * WIRE_CHANNELS]));

        assert!(!stored);
        assert_eq!(path.flight().count(Kind::Unconverted), 1);
    }

    #[test]
    fn when_nothing_from_a_peer_at_any_rate_and_buffer_size_is_lost_nothing_is_concealed() {
        use crate::config::{VALID_BUFFER_SIZES, VALID_SAMPLE_RATES};

        // A thread for each rate we can run at: this is the slowest test here
        let concealed: Vec<_> = std::thread::scope(|scope| {
            let threads = VALID_SAMPLE_RATES.map(|rate| {
                scope.spawn(move || {
                    let mut concealed = Vec::new();
                    for buffer in VALID_BUFFER_SIZES {
                        for peer_rate in VALID_SAMPLE_RATES {
                            for peer_buffer in VALID_BUFFER_SIZES {
                                let count =
                                    concealed_from_a_peer(rate, buffer, peer_rate, peer_buffer);
                                if count != 0 {
                                    concealed.push((rate, buffer, peer_rate, peer_buffer, count));
                                }
                            }
                        }
                    }
                    concealed
                })
            });
            threads
                .into_iter()
                .flat_map(|thread| thread.join().expect("no combination panics"))
                .collect()
        });
        assert!(
            concealed.is_empty(),
            "(rate, buffer, peer's rate, peer's buffer, concealed): {concealed:?}"
        );
    }

    /// The whole route a stereo peer's audio takes to the output: through the
    /// play-out buffer, with the channel count the peer reported, a
    /// left-only signal comes out on the left only.
    #[test]
    fn a_left_only_signal_from_a_stereo_peer_plays_on_the_left_only() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");
        path.follow_peer_channels(2);
        let left_only: Vec<f32> = (0..4).flat_map(|_| [0.3f32, 0.0]).collect();
        let mut out = stereo_frame(4, 9.0);

        assert!(path.receive(0, &pcm(&left_only)));
        let read = path.read_into(&mut out);
        pan_received(&mut out[..read.samples], path.peer_channels(), 1.0, 0);

        for frame in out.chunks(WIRE_CHANNELS) {
            assert!((frame[0] - 0.3).abs() < 1e-6, "left is as sent: {frame:?}");
            assert_eq!(frame[1], 0.0, "nothing reaches the right");
        }
    }

    /// The device asks while the network side holds the buffer: it gets a
    /// frame of silence instead of waiting, and the recorder says so, so a
    /// gap that comes from contention can be told from one that comes from
    /// the link.
    #[test]
    fn a_read_that_finds_the_buffer_held_is_recorded_as_busy() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");
        let mut out = stereo_frame(4, 9.0);

        let held = path.playout.lock().unwrap();
        let read = path.read_into(&mut out);
        drop(held);

        assert_eq!(read.result, PlayoutResult::Priming);
        assert_eq!(path.flight().count(Kind::Busy), 1);
        assert_eq!(path.flight().report().reads, 1);
    }

    /// The network side holds the buffer for the few tens of nanoseconds a
    /// store takes. The device waits that out and plays the frame instead of
    /// dropping it. The holder lets go during the third pause.
    #[test]
    fn a_read_that_finds_the_buffer_held_briefly_still_plays_the_frame() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");
        path.receive(0, &pcm(&stereo_frame(4, 0.5)));
        let mut out = stereo_frame(4, 9.0);

        let mut held = Some(path.playout.lock().unwrap());
        let mut pauses = 0;
        let read = path.read_pausing(&mut out, || {
            pauses += 1;
            if pauses == 3 {
                held.take();
            }
        });

        assert_eq!(pauses, 3);
        assert!(
            matches!(read.result, PlayoutResult::Played { .. }),
            "the frame is played, not replaced by silence: {:?}",
            read.result
        );
        assert_eq!(path.flight().count(Kind::Busy), 0);
    }

    /// A buffer that stays held does not hold the device: the time for retries
    /// runs out and the read returns a frame of silence, as it did before the
    /// retries.
    #[test]
    fn a_read_that_finds_the_buffer_held_throughout_gives_up_with_silence() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");
        path.receive(0, &pcm(&stereo_frame(4, 0.5)));
        let mut out = stereo_frame(4, 9.0);

        let held = path.playout.lock().unwrap();
        let mut pauses = 0;
        let started = Instant::now();
        let read = path.read_pausing(&mut out, || pauses += 1);
        let waited = started.elapsed();
        drop(held);

        assert!(waited >= PLAYOUT_LOCK_BUDGET, "it waited {waited:?}");
        assert!(
            waited < Duration::from_secs(1),
            "and then gave up: {waited:?}"
        );
        assert!(
            pauses >= PLAYOUT_LOCK_TRIES_PER_CLOCK_READ,
            "it tried again"
        );
        assert_eq!(read.result, PlayoutResult::Priming);
        assert!(out[..read.samples].iter().all(|&s| s == 0.0));
        assert_eq!(path.flight().count(Kind::Busy), 1);
    }

    /// Frames that come more than two frames apart are recorded with the gap,
    /// and frames that come back to back are not.
    #[test]
    fn a_gap_of_more_than_two_frames_between_received_frames_is_recorded() {
        // 64 samples at 48 kHz: a frame is 1.33 ms, two are 2.67 ms.
        let path = ReceivePath::with_flight(CodecType::Pcm, 48000, 64, 1, FlightRecorder::manual())
            .expect("PCM is always available");

        path.receive(0, &pcm(&stereo_frame(64, 0.1)));
        path.flight().advance_us(1_300);
        path.receive(1, &pcm(&stereo_frame(64, 0.1)));
        assert_eq!(path.flight().count(Kind::LateArrival), 0, "on time");

        path.flight().advance_us(8_000);
        path.receive(2, &pcm(&stereo_frame(64, 0.1)));

        let report = path.flight().report();
        assert_eq!(path.flight().count(Kind::LateArrival), 1);
        let gap = report.events.iter().find(|e| e.kind == Kind::LateArrival);
        assert!(
            gap.is_some_and(|e| e.value_us == 8_000),
            "the gap is what was waited: {:?}",
            gap
        );
        assert_eq!(report.writes, 3);
    }

    /// A read that finds the buffer empty is recorded as starved, and one that
    /// finds a later frame but not its own as concealed.
    #[test]
    fn starved_and_concealed_reads_are_recorded_apart() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");
        let mut out = stereo_frame(4, 0.0);

        path.receive(0, &pcm(&stereo_frame(4, 0.5)));
        path.read_into(&mut out);
        path.read_into(&mut out);
        assert_eq!(path.flight().count(Kind::Starved), 1, "nothing to play");

        path.receive(2, &pcm(&stereo_frame(4, 0.5)));
        path.read_into(&mut out);
        assert_eq!(
            path.flight().count(Kind::Concealed),
            1,
            "1 is missing, 2 is here"
        );
    }

    /// A new receive path answers a stall of the link with sound that continues the tone
    /// heard, and answers it with silence once prediction is switched off.
    #[test]
    fn when_the_link_stalls_a_new_path_continues_the_sound_until_prediction_is_switched_off() {
        const FRAME: u32 = 64;
        let tone = |n: u32| -> Vec<f32> {
            (0..FRAME * 2)
                .map(|i| {
                    let t = (n * FRAME + i / 2) as f32 / 48_000.0;
                    0.5 * (2.0 * std::f32::consts::PI * 220.0 * t).sin()
                })
                .collect()
        };
        let stall = |predict: Option<bool>| -> f32 {
            let path =
                ReceivePath::new(CodecType::Pcm, 48000, FRAME, 2).expect("PCM is always available");
            if let Some(on) = predict {
                path.set_starved_prediction(on);
            }
            let mut out = stereo_frame(FRAME, 0.0);
            for n in 0..150 {
                path.receive(n, &pcm(&tone(n)));
                path.read_into(&mut out);
            }
            // Nothing arrives any more: once the frames held are played, reads find it empty.
            let mut loudest = 0.0f32;
            let mut starved = 0;
            for _ in 0..8 {
                if path.read_into(&mut out).result == PlayoutResult::Starved {
                    starved += 1;
                    loudest = out.iter().fold(loudest, |m, v| m.max(v.abs()));
                }
            }
            assert!(starved >= 4, "the stall was not read as starved");
            loudest
        };
        let (default, on, off) = (stall(None), stall(Some(true)), stall(Some(false)));
        assert_eq!(default, on, "a new path does not predict in a stall");
        assert!(on > 0.1, "prediction made no sound: {on}");
        assert!(
            off < on / 5.0,
            "switched off, a stall is not quiet: {off} against {on}"
        );
    }

    /// Frames that piled up because the device did not read for a while are
    /// discarded once they have stayed for a whole stretch of reads, and the
    /// skip is recorded with how many frames it took.
    ///
    /// With the buffer kept at its target by playing faster or slower, that is the
    /// way back only when the frames are to be given back (see
    /// `a_pile_of_frames_too_big_to_play_off_is_skipped_and_a_small_one_is_played_off`).
    #[test]
    fn a_skip_that_gives_back_piled_up_frames_is_recorded_with_its_size() {
        // On the real clock, how fast this loop runs decides how many read
        // gaps and bursts get noted. On a busy machine they filled the ring
        // and pushed out the skip this test looks for. One tick is one frame.
        let path = ReceivePath::with_flight(CodecType::Pcm, 48000, 4, 1, FlightRecorder::manual())
            .expect("PCM is always available");
        path.set_rate_following(false);
        let tick_us = path.frame_us();
        let mut out = stereo_frame(4, 0.0);

        for sequence in 0..1_500 {
            // The device does not read for four ticks; the peer keeps sending.
            let stalled = (10..14).contains(&sequence);
            path.flight().advance_us(tick_us);
            path.receive(sequence, &pcm(&stereo_frame(4, 0.5)));
            if !stalled {
                path.read_into(&mut out);
            }
        }

        assert_eq!(path.flight().count(Kind::Trimmed), 1);
        let report = path.flight().report();
        let event = report.events.iter().find(|e| e.kind == Kind::Trimmed);
        assert_eq!(event.map(|e| e.value_us), Some(4), "the four that piled up");
        assert_eq!(path.flight().count(Kind::Resynced), 0);
    }

    /// While the buffer is kept at its target by playing faster, frames that
    /// piled up are skipped only when there are more than ten milliseconds of
    /// them; fewer are played off, so nothing is skipped.
    #[test]
    fn a_pile_of_frames_too_big_to_play_off_is_skipped_and_a_small_one_is_played_off() {
        for (piled, skipped) in [(4, 0), (12, 1)] {
            let path =
                ReceivePath::new(CodecType::Pcm, 48000, 64, 1).expect("PCM is always available");
            let mut out = stereo_frame(64, 0.0);
            for sequence in 0..1_500 {
                let stalled = (10..10 + piled).contains(&sequence);
                path.receive(sequence, &pcm(&stereo_frame(64, 0.5)));
                if !stalled {
                    path.read_into(&mut out);
                }
            }
            assert_eq!(
                path.flight().count(Kind::Trimmed),
                skipped,
                "{piled} frames piled up"
            );
        }
    }

    /// Silence before the first frame plays, and after a reconnect, is the
    /// start. Silence after the stream jumped and the buffer began again is
    /// trouble in the middle of a session, and is recorded.
    #[test]
    fn silence_is_trouble_only_when_the_buffer_starts_over_mid_session() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 1).expect("PCM is always available");
        let mut out = stereo_frame(4, 0.0);

        path.read_into(&mut out);
        assert_eq!(
            path.flight().count(Kind::Primed),
            0,
            "before the first frame"
        );

        for sequence in 0..3 {
            path.receive(sequence, &pcm(&stereo_frame(4, 0.5)));
        }
        assert!(matches!(
            path.read_into(&mut out).result,
            PlayoutResult::Played { .. }
        ));

        path.receive(90_000, &pcm(&stereo_frame(4, 0.5)));
        path.read_into(&mut out);
        assert_eq!(path.flight().count(Kind::Primed), 1, "after the jump");

        path.reset();
        path.read_into(&mut out);
        assert_eq!(
            path.flight().count(Kind::Primed),
            1,
            "a reconnect starts over"
        );
    }

    /// A frame that comes after its turn, and a stream that jumps, are
    /// recorded when the buffer refuses or restarts on them.
    #[test]
    fn late_frames_and_resynchronisations_are_recorded() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 0).expect("PCM is always available");
        let mut out = stereo_frame(4, 0.0);

        path.receive(5, &pcm(&stereo_frame(4, 0.5)));
        path.read_into(&mut out);
        assert!(
            !path.receive(4, &pcm(&stereo_frame(4, 0.5))),
            "5 already played"
        );
        assert_eq!(path.flight().count(Kind::LateFrame), 1);

        assert!(path.receive(90_000, &pcm(&stereo_frame(4, 0.5))));
        assert_eq!(path.flight().count(Kind::Resynced), 1);
        let jump = path
            .flight()
            .report()
            .events
            .into_iter()
            .find(|event| event.kind == Kind::Resynced);
        assert_eq!(
            jump.map(|e| e.value_us),
            Some(89_994),
            "from 6, the next to play, to 90000"
        );
    }

    /// A device that asks again at once (a callback bigger than the frame) and
    /// one that asks late (a callback that came late) are both recorded, and
    /// one that asks on time is not.
    #[test]
    fn a_device_that_asks_at_once_or_late_is_recorded() {
        // 64 samples at 48 kHz: a frame is 1.33 ms.
        let path = ReceivePath::with_flight(CodecType::Pcm, 48000, 64, 0, FlightRecorder::manual())
            .expect("PCM is always available");
        let mut out = stereo_frame(64, 0.0);

        path.read_into(&mut out);
        path.flight().advance_us(1_300);
        path.read_into(&mut out);
        assert_eq!(path.flight().count(Kind::ReadGap), 0, "on time");
        assert_eq!(path.flight().count(Kind::ReadBurst), 0, "on time");

        path.read_into(&mut out);
        assert_eq!(
            path.flight().count(Kind::ReadBurst),
            1,
            "asked again at once"
        );

        path.flight().advance_us(8_000);
        path.read_into(&mut out);
        assert_eq!(path.flight().count(Kind::ReadGap), 1, "asked 8 ms later");
    }

    /// The delay is read without the buffer's lock, so the mirror has to follow
    /// every way the buffer's own delay moves: a preset switch, an adaptation,
    /// and the return to the base delay when the link comes back.
    #[test]
    fn the_delay_read_without_the_lock_follows_every_move_of_the_buffers() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 4, 2).expect("PCM is always available");
        assert_eq!(path.delay_frames(), 2);

        path.set_delay_frames(4);
        assert_eq!(path.delay_frames(), 4, "a preset switch");

        // A stretch of late frames buys a frame.
        let mut out = stereo_frame(4, 0.0);
        for sequence in 0..80u32 {
            if sequence % 2 == 0 {
                path.receive(sequence, &pcm(&stereo_frame(4, 1.0)));
            }
            path.read_into(&mut out);
            if sequence >= 12 && sequence % 2 == 1 {
                path.receive(sequence - 8, &pcm(&stereo_frame(4, 1.0)));
            }
        }
        assert_eq!(path.adapt(), Some(5));
        assert_eq!(path.delay_frames(), 5, "an adaptation");

        path.reset();
        assert_eq!(path.delay_frames(), 4, "back to the preset's delay");
    }

    #[test]
    fn the_delay_read_without_the_lock_follows_a_pinned_delay_and_an_accepted_ask() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 64, 2).expect("PCM is always available");
        let held = || path.playout.lock().unwrap().target_delay_frames();

        path.pin_delay_frames(6);
        assert_eq!((path.delay_frames(), held()), (6, 6), "pinned");

        path.set_grant(Some(Grant {
            cap_frames: 10,
            step_frames: 1,
            min_frames: 1,
            tolerance_tenths: 10,
            auto: false,
        }));
        assert_eq!((path.delay_frames(), held()), (10, 10), "asked for");

        path.set_grant(None);
        assert_eq!((path.delay_frames(), held()), (6, 6), "let go of");

        path.unpin_delay();
        assert_eq!((path.delay_frames(), held()), (2, 2), "unpinned");
    }

    /// 64 sample frames of stereo, the size of a 64-sample device buffer.
    const RAMP_SAMPLES: usize = 128;

    /// A frame of a slow ramp, both sides alike, so any step in what is played
    /// is a cut: neighbouring sample frames differ by 0.0001.
    fn ramp_payload(index: u32) -> Vec<u8> {
        let ramp: Vec<f32> = (0..RAMP_SAMPLES)
            .map(|i| (index as usize * RAMP_SAMPLES / 2 + i / 2) as f32 * 0.0001)
            .collect();
        pcm(&ramp)
    }

    /// Plays a ramp through a path with `delay` frames of play-out delay.
    struct Ramp {
        path: ReceivePath,
        next: u32,
        last: Option<f32>,
    }

    impl Ramp {
        fn new(delay: u32) -> Self {
            Self {
                path: ReceivePath::new(CodecType::Pcm, 48000, 64, delay).expect("PCM"),
                next: 0,
                last: None,
            }
        }

        /// Reads one frame, after `arrive` frames of the ramp have arrived, and
        /// returns the largest jump between neighbouring sample frames in it
        /// (counted from the frame before).
        fn read(&mut self, arrive: u32) -> f32 {
            for _ in 0..arrive {
                assert!(self.path.receive(self.next, &ramp_payload(self.next)));
                self.next += 1;
            }
            let mut out = vec![9.0; RAMP_SAMPLES];
            let read = self.path.read_into(&mut out);
            let mut largest = 0.0f32;
            for pair in out[..read.samples].chunks(2) {
                if let Some(last) = self.last {
                    largest = largest.max((pair[0] - last).abs());
                }
                self.last = Some(pair[0]);
            }
            largest
        }

        /// The largest jump over `reads` reads, one frame arriving for each
        fn play(&mut self, reads: u32) -> f32 {
            (0..reads).map(|_| self.read(1)).fold(0.0, f32::max)
        }
    }

    /// Raising the delay puts silence where the signal was; the drop to it
    /// and the rise from it are ramps, not steps.
    #[test]
    fn raising_the_delay_leaves_no_step_in_what_is_played() {
        let mut ramp = Ramp::new(2);
        ramp.play(40);

        ramp.path.set_delay_frames(4);
        let step = ramp.play(8);

        assert!(
            step <= 0.01,
            "largest step {step} (an unjoined cut is about 0.25)"
        );
    }

    /// Lowering the delay skips frames; the signal must not jump with them.
    #[test]
    fn lowering_the_delay_leaves_no_step_in_what_is_played() {
        let mut ramp = Ramp::new(4);
        ramp.play(40);

        ramp.path.set_delay_frames(2);
        let step = ramp.play(8);

        assert!(
            step <= 0.003,
            "largest step {step} (an unjoined skip is about 0.013)"
        );
    }

    /// The network side holds the buffer for the instant the device asks, so
    /// that read is silence; it must not be a drop to zero and back.
    #[test]
    fn a_read_that_finds_the_buffer_held_leaves_no_step_in_what_is_played() {
        let mut ramp = Ramp::new(2);
        ramp.play(40);

        let held = ramp.path.playout.lock().unwrap();
        let mut out = vec![9.0; RAMP_SAMPLES];
        let read = ramp.path.read_into(&mut out);
        drop(held);
        let mut largest = 0.0f32;
        for pair in out[..read.samples].chunks(2) {
            largest = largest.max((pair[0] - ramp.last.unwrap()).abs());
            ramp.last = Some(pair[0]);
        }
        let after = ramp.play(8);

        assert!(
            largest <= 0.01 && after <= 0.01,
            "steps {largest} into the silence and {after} out of it (an unjoined cut is about 0.25)"
        );
    }

    /// A frame that does not arrive in time is a read of silence, then the
    /// signal comes back.
    #[test]
    fn a_frame_that_is_late_leaves_no_step_in_what_is_played() {
        let mut ramp = Ramp::new(0);
        ramp.play(40);

        let into = ramp.read(0);
        let out_of = ramp.read(1);

        assert!(
            into <= 0.01 && out_of <= 0.01,
            "steps {into} into the silence and {out_of} out of it (an unjoined cut is about 0.25)"
        );
    }

    /// The first frame after the buffer is started over rises from silence,
    /// whatever the sender's waveform was doing.
    #[test]
    fn the_first_frame_after_a_reset_rises_from_silence() {
        let mut ramp = Ramp::new(0);
        ramp.play(40);
        ramp.path.reset();
        ramp.next = 40;
        assert!(ramp.path.receive(ramp.next, &ramp_payload(40)));
        let mut out = vec![9.0; RAMP_SAMPLES];

        let read = ramp.path.read_into(&mut out);

        assert!(matches!(read.result, PlayoutResult::Played { .. }));
        assert!(
            out[0].abs() <= 0.01,
            "starts at {} (the signal is at {})",
            out[0],
            40.0 * 64.0 * 0.0001
        );
        let end = out[RAMP_SAMPLES - 2];
        assert!(
            (end - (40.0 * 64.0 + 63.0) * 0.0001).abs() < 1e-6,
            "and has joined the signal by the end of the frame, at {end}"
        );
    }

    /// Joining a cut must not push the signal beyond its own size: a tone
    /// that starts mid-wave is joined to silence with a fade, not an offset.
    #[test]
    fn a_tone_that_starts_mid_wave_is_never_louder_than_itself() {
        let path = ReceivePath::new(CodecType::Pcm, 48000, 64, 0).expect("PCM");
        let tone: Vec<f32> = (0..64)
            .flat_map(|n| {
                let v = 0.35 * (n as f32 * 0.3 + 2.0).sin();
                [v, v]
            })
            .collect();
        assert!(path.receive(0, &pcm(&tone)));
        let mut out = vec![0.0; RAMP_SAMPLES];

        path.read_into(&mut out);

        let peak = out.iter().fold(0.0f32, |peak, s| peak.max(s.abs()));
        assert!(peak <= 0.35 + 1e-6, "peak {peak} of a 0.35 tone");
    }
}
