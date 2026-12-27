use super::stream::WIRE_CHANNELS;

/// Turns a captured mono frame into the stereo frame that is sent.
///
/// `volume` is a gain (1.0 = unchanged) and `pan` runs from -100 (left) to 100
/// (right) with a constant-power law, so a centred source is 3 dB down on each
/// side rather than louder in the middle. `out` must hold two samples per
/// input sample.
pub fn mono_to_wire(mono: &[f32], volume: f32, pan: i32, out: &mut [f32]) {
    let angle = ((pan.clamp(-100, 100) + 100) as f32 / 200.0) * std::f32::consts::FRAC_PI_2;
    let (left_gain, right_gain) = (angle.cos(), angle.sin());

    for (frame, &sample) in out.as_chunks_mut::<WIRE_CHANNELS>().0.iter_mut().zip(mono) {
        let scaled = sample * volume;
        frame[0] = scaled * left_gain;
        frame[1] = scaled * right_gain;
    }
}

/// Gains that balance a stereo signal: the side `pan` points to (-100 left,
/// 100 right) is left untouched and the other is turned down, so a centred
/// balance is `(1.0, 1.0)`.
pub fn balance_gains(pan: i32) -> (f32, f32) {
    let angle = (pan.clamp(-100, 100).unsigned_abs() as f32 / 100.0) * std::f32::consts::FRAC_PI_2;
    let quieter = angle.cos();
    if pan > 0 {
        (quieter, 1.0)
    } else {
        (1.0, quieter)
    }
}

/// Applies `volume` and the listener's `pan` to a received stereo frame, in
/// place.
///
/// What the peer sent decides what pan means. A stereo peer's two sides are
/// its own image, so pan is a balance ([`balance_gains`]) and a centred pan
/// passes the sides through untouched. A mono peer was placed in the field by
/// its own pan already, so the listener's constant-power pan moves that
/// placement, each side feeding the other as it turns.
pub fn pan_received(frames: &mut [f32], peer_channels: u8, volume: f32, pan: i32) {
    let stereo_peer = peer_channels as usize >= WIRE_CHANNELS;
    let (balance_left, balance_right) = balance_gains(pan);
    let angle = ((pan + 100) as f32 / 200.0) * std::f32::consts::FRAC_PI_2;
    let (left_gain, right_gain) = (angle.cos(), angle.sin());

    for frame in frames.chunks_mut(WIRE_CHANNELS) {
        if frame.len() < WIRE_CHANNELS {
            for slot in frame.iter_mut() {
                *slot *= volume;
            }
            continue;
        }
        let left = frame[0] * volume;
        let right = frame[1] * volume;
        if stereo_peer {
            frame[0] = left * balance_left;
            frame[1] = right * balance_right;
        } else {
            frame[0] = left * left_gain + right * (1.0 - right_gain);
            frame[1] = right * right_gain + left * (1.0 - left_gain);
        }
    }
}

/// Turns a captured frame of `channels` channels into the stereo frame that is
/// sent, applying `volume` and `pan` (both as in [`mono_to_wire`]).
///
/// A mono capture is placed in the stereo field by `pan`. A stereo capture
/// keeps its own image: `pan` acts as a balance, leaving the side it points to
/// untouched and turning the other side down, so a centred balance passes the
/// capture through unchanged. `out` must hold two samples per captured frame.
pub fn capture_to_wire(captured: &[f32], channels: usize, volume: f32, pan: i32, out: &mut [f32]) {
    if channels != WIRE_CHANNELS {
        mono_to_wire(captured, volume, pan, out);
        return;
    }

    let (left_gain, right_gain) = balance_gains(pan);

    for (frame, pair) in out
        .as_chunks_mut::<WIRE_CHANNELS>()
        .0
        .iter_mut()
        .zip(captured.as_chunks::<WIRE_CHANNELS>().0)
    {
        frame[0] = pair[0] * volume * left_gain;
        frame[1] = pair[1] * volume * right_gain;
    }
}

/// How long a gain takes to move across its whole range. Short enough that
/// the fade is not heard as one, long enough that the step it replaces is not
/// heard as a click.
const GAIN_RAMP_MS: u64 = 5;

/// A gain that moves to a new value over [`GAIN_RAMP_MS`] instead of jumping,
/// so muting or moving a fader does not leave a click in the audio.
pub struct GainRamp {
    step: f32,
    /// Where the gain stands; `None` until the first frame, which starts at its
    /// target.
    current: Option<f32>,
}

impl GainRamp {
    pub fn new(sample_rate: u32) -> Self {
        let frames = (sample_rate as u64 * GAIN_RAMP_MS / 1000).max(1);
        Self {
            step: 1.0 / frames as f32,
            current: None,
        }
    }

    /// Scales interleaved `samples` of `channels` channels by a gain that
    /// moves toward `target` one step per frame.
    pub fn apply(&mut self, samples: &mut [f32], channels: usize, target: f32) {
        let mut gain = self.current.unwrap_or(target);
        for frame in samples.chunks_mut(channels) {
            if gain < target {
                gain = (gain + self.step).min(target);
            } else if gain > target {
                gain = (gain - self.step).max(target);
            }
            for sample in frame {
                *sample *= gain;
            }
        }
        self.current = Some(gain);
    }

    /// Whether the gain has reached silence and `target` keeps it there, so
    /// there is nothing left to send or play.
    pub fn is_silent_at(&self, target: f32) -> bool {
        target == 0.0 && self.current == Some(0.0)
    }
}

/// Converts a frame of samples to the 0-100 level the meters display.
///
/// RMS, not peak: a full-scale sine reads 71, not 100. That is deliberate -
/// the meter is meant to track perceived loudness, and a peak meter would sit
/// pinned at 100 for any normalised signal.
pub fn rms_level(samples: &[f32]) -> u32 {
    if samples.is_empty() {
        return 0;
    }
    let sum_squares: f32 = samples.iter().map(|s| s * s).sum();
    let rms = (sum_squares / samples.len() as f32).sqrt();
    // NaN would make the comparison below false and round() yield 0, so clamp
    // explicitly rather than relying on that.
    if !rms.is_finite() {
        return 0;
    }
    ((rms * 100.0).min(100.0)).round() as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_gain_ramp_moves_to_silence_over_the_ramp_time_not_at_once() {
        let mut ramp = GainRamp::new(48_000);
        let mut warm = vec![1.0; 2 * 8];
        ramp.apply(&mut warm, 2, 1.0);
        assert!(warm.iter().all(|&s| s == 1.0), "a steady gain is unity");

        let mut fade = vec![1.0; 2 * 480];
        ramp.apply(&mut fade, 2, 0.0);
        assert!(fade[0] > 0.99, "the first frame is barely turned down");
        assert!(
            fade.windows(2).all(|pair| pair[1] <= pair[0]),
            "the fade only goes down"
        );
        assert_eq!(fade[2 * 245], 0.0, "silent once the ramp time has passed");
        assert!(ramp.is_silent_at(0.0));
        assert!(
            !ramp.is_silent_at(1.0),
            "unmuting has to start sending again"
        );
    }

    #[test]
    fn a_gain_ramp_never_steps_by_more_than_one_ramp_step_between_frames() {
        let mut ramp = GainRamp::new(48_000);
        let mut steady = vec![1.0; 2 * 4];
        ramp.apply(&mut steady, 2, 1.0);

        let mut down = vec![1.0; 2 * 480];
        ramp.apply(&mut down, 2, 0.0);
        let mut up = vec![1.0; 2 * 480];
        ramp.apply(&mut up, 2, 1.0);
        let left: Vec<f32> = down.iter().chain(&up).step_by(2).copied().collect();
        let biggest_step = left
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(
            biggest_step <= 1.0 / 240.0 + 1e-6,
            "step was {biggest_step}"
        );
    }

    #[test]
    fn a_gain_ramp_starts_at_its_target_so_a_new_session_does_not_fade_in() {
        let mut ramp = GainRamp::new(48_000);
        let mut frames = vec![1.0; 2 * 4];
        ramp.apply(&mut frames, 2, 0.5);
        assert!(frames.iter().all(|&s| s == 0.5));
    }

    /// A centred source is equal on both sides, and a hard pan silences the
    /// other side - the frame the peer receives already carries the pan.
    #[test]
    fn mono_to_wire_applies_volume_and_pan() {
        let mut out = [0.0f32; 4];

        mono_to_wire(&[1.0, -1.0], 1.0, 0, &mut out);
        assert!((out[0] - out[1]).abs() < 1e-6);
        assert!((out[0] - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);
        assert!((out[2] + std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-6);

        mono_to_wire(&[1.0, 1.0], 0.5, -100, &mut out);
        assert!((out[0] - 0.5).abs() < 1e-6);
        assert!(out[1].abs() < 1e-6);
    }

    /// The two sides of a stereo capture stay apart: nothing is mixed across,
    /// and a centred balance leaves the level alone.
    #[test]
    fn capture_to_wire_keeps_the_sides_of_a_stereo_capture_apart() {
        let mut out = [0.0f32; 4];

        capture_to_wire(&[0.25, -0.5, 0.75, 0.125], 2, 1.0, 0, &mut out);

        assert_eq!(out, [0.25, -0.5, 0.75, 0.125]);
    }

    /// Balance turns down the side away from where it points, and volume
    /// scales both.
    #[test]
    fn capture_to_wire_balances_and_scales_a_stereo_capture() {
        let mut out = [0.0f32; 2];

        capture_to_wire(&[1.0, 1.0], 2, 0.5, 100, &mut out);
        assert!(out[0].abs() < 1e-6, "hard right silences the left: {out:?}");
        assert!((out[1] - 0.5).abs() < 1e-6);

        capture_to_wire(&[1.0, 1.0], 2, 1.0, -100, &mut out);
        assert!((out[0] - 1.0).abs() < 1e-6);
        assert!(out[1].abs() < 1e-6, "hard left silences the right: {out:?}");
    }

    /// The listener's pan on a stereo peer is a balance: a centred pan leaves
    /// a left-only signal on the left, with nothing leaking to the right and
    /// no level lost.
    #[test]
    fn a_centred_pan_leaves_the_sides_of_a_stereo_peer_alone() {
        let mut frames = [0.5, 0.0, -0.25, 0.0];

        pan_received(&mut frames, 2, 1.0, 0);

        assert_eq!(frames, [0.5, 0.0, -0.25, 0.0]);
    }

    #[test]
    fn panning_a_stereo_peer_turns_down_only_the_side_away_from_the_pan() {
        let mut frames = [1.0, 1.0];
        pan_received(&mut frames, 2, 0.5, 100);
        assert!(frames[0].abs() < 1e-6, "hard right silences the left");
        assert!((frames[1] - 0.5).abs() < 1e-6, "the right keeps its level");

        let mut frames = [1.0, 1.0];
        pan_received(&mut frames, 2, 1.0, -100);
        assert!((frames[0] - 1.0).abs() < 1e-6);
        assert!(frames[1].abs() < 1e-6, "hard left silences the right");
    }

    /// A mono peer's two sides were placed by its own pan, and the listener's
    /// constant-power pan moves them as before.
    #[test]
    fn the_pan_of_a_mono_peer_keeps_the_constant_power_law() {
        let mut centred = [0.6, 0.6];
        pan_received(&mut centred, 1, 1.0, 0);
        assert!((centred[0] - 0.6).abs() < 1e-6 && (centred[1] - 0.6).abs() < 1e-6);

        let mut hard_right = [0.6, 0.6];
        pan_received(&mut hard_right, 1, 1.0, 100);
        assert!(
            hard_right[0].abs() < 1e-6,
            "left is moved over: {hard_right:?}"
        );
        assert!(
            (hard_right[1] - 1.2).abs() < 1e-6,
            "both sides gather on the right"
        );
    }

    /// A mono capture takes the same path as before: one sample becomes a
    /// panned pair.
    #[test]
    fn capture_to_wire_places_a_mono_capture_with_the_pan_law() {
        let mut from_capture = [0.0f32; 4];
        let mut from_mono = [0.0f32; 4];

        capture_to_wire(&[0.5, -0.25], 1, 0.8, 30, &mut from_capture);
        mono_to_wire(&[0.5, -0.25], 0.8, 30, &mut from_mono);

        assert_eq!(from_capture, from_mono);
    }

    #[test]
    fn test_rms_level_is_zero_for_silence() {
        assert_eq!(rms_level(&[0.0; 128]), 0);
    }

    /// An empty frame must not divide by zero or report a stale level.
    #[test]
    fn test_rms_level_is_zero_for_an_empty_frame() {
        assert_eq!(rms_level(&[]), 0);
    }

    /// The meter has to move with the signal - a constant would make it
    /// useless: a metric must never be a constant.
    #[test]
    fn test_rms_level_rises_with_amplitude() {
        let quiet = rms_level(&[0.1; 128]);
        let medium = rms_level(&[0.5; 128]);
        let loud = rms_level(&[1.0; 128]);

        assert_eq!(quiet, 10);
        assert_eq!(medium, 50);
        assert_eq!(loud, 100);
        assert!(quiet < medium && medium < loud);
    }

    /// RMS, not peak: a full-scale sine is 1/sqrt(2) of full scale.
    #[test]
    fn test_rms_level_of_a_full_scale_sine_is_about_71() {
        let samples: Vec<f32> = (0..4800)
            .map(|i| (i as f32 / 48000.0 * 440.0 * std::f32::consts::TAU).sin())
            .collect();

        let level = rms_level(&samples);
        assert!(
            (69..=73).contains(&level),
            "expected about 71 for a full-scale sine, got {}",
            level
        );
    }

    /// Sign must not matter: the meter shows magnitude.
    #[test]
    fn test_rms_level_ignores_polarity() {
        assert_eq!(rms_level(&[0.5; 64]), rms_level(&[-0.5; 64]));
    }

    /// Samples beyond full scale are clamped rather than reported above 100,
    /// which the meter's 0-100 range could not display.
    #[test]
    fn test_rms_level_clamps_above_full_scale() {
        assert_eq!(rms_level(&[4.0; 64]), 100);
        assert_eq!(rms_level(&[-4.0; 64]), 100);
    }

    /// A non-finite sample must not surface as a nonsense level. `f32::NAN`
    /// would otherwise fall through `min` and round to 0 by accident rather
    /// than by decision.
    #[test]
    fn test_rms_level_rejects_non_finite_samples() {
        assert_eq!(rms_level(&[f32::NAN, 0.5, 0.5]), 0);
        assert_eq!(rms_level(&[f32::INFINITY, 0.5]), 0);
    }
}
