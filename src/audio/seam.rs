use super::stream::WIRE_CHANNELS;

/// Sample frames over which a cut in the signal is smoothed. 48 is one
/// millisecond at 48 kHz: long enough that no step is left, short enough to
/// leave the waveform of the new frame alone.
pub(super) const SEAM_FRAMES: usize = 48;

/// Keeps the cuts in what is played from being heard as clicks.
///
/// The play-out buffer cuts the signal whenever it cannot hand over the next
/// frame as it was sent: it plays silence where a frame was due, conceals a
/// lost one, inserts silence to raise the delay or skips frames to lower it.
/// The waveform then steps from where the last frame ended to wherever the
/// next one starts, and a step is a click. The first [`SEAM_FRAMES`] sample
/// frames after a cut are a cross-fade from the last sample that was played
/// to the new signal, so the output leaves the old waveform and joins the new
/// one without a jump, and never goes beyond the larger of the two. Silence
/// that follows signal falls away from the last sample the same way, and the
/// signal that follows silence rises from it.
#[derive(Default)]
pub(super) struct Seam {
    /// The last sample frame played (left, right)
    last: [f32; WIRE_CHANNELS],
    /// The block before this one was a cut, so this one joins to it
    pending: bool,
}

impl Seam {
    /// A stream started over: nothing was played, so its first block rises
    /// from silence
    pub(super) fn restarted() -> Self {
        Self {
            pending: true,
            ..Self::default()
        }
    }

    /// Smooths `block`, the next interleaved stereo samples to play.
    /// `broken` says they do not continue the signal. Allocation-free, for
    /// the audio callback.
    pub(super) fn smooth(&mut self, block: &mut [f32], broken: bool) {
        let frames = block.len() / WIRE_CHANNELS;
        if frames == 0 {
            return;
        }
        if broken || self.pending {
            let span = frames.min(SEAM_FRAMES);
            for (i, frame) in block
                .as_chunks_mut::<WIRE_CHANNELS>()
                .0
                .iter_mut()
                .take(span)
                .enumerate()
            {
                let new = (i + 1) as f32 / span as f32;
                frame[0] = frame[0] * new + self.last[0] * (1.0 - new);
                frame[1] = frame[1] * new + self.last[1] * (1.0 - new);
            }
        }
        self.pending = broken;
        let end = frames * WIRE_CHANNELS;
        self.last = [block[end - 2], block[end - 1]];
    }
}
