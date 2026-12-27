//! Packet Loss Concealment for PCM audio
//!
//! Implements "front frame repeat + fadeout" strategy for concealing
//! lost packets in uncompressed PCM audio streams.

/// PCM Packet Loss Concealment
pub struct PcmPlc {
    /// Last successfully received frame
    last_frame: Vec<f32>,
    /// Number of consecutive lost frames
    consecutive_losses: u32,
    /// Frame size in samples per channel
    frame_size: u32,
    /// Number of channels
    channels: u16,
}

const MAX_LOSSES_BEFORE_SILENCE: u32 = 5;
const FADEOUT_PER_LOSS: f32 = 0.85;

impl PcmPlc {
    /// Create a new PCM PLC instance
    ///
    /// # Arguments
    /// * `frame_size` - Number of samples per channel per frame
    /// * `channels` - Number of audio channels
    pub fn new(frame_size: u32, channels: u16) -> Self {
        let total_samples = frame_size as usize * channels as usize;
        Self {
            last_frame: vec![0.0; total_samples],
            consecutive_losses: 0,
            frame_size,
            channels,
        }
    }

    /// Store a successfully received frame
    ///
    /// Call this for every successfully decoded frame to update the PLC state.
    pub fn store_frame(&mut self, samples: &[f32]) {
        self.last_frame.clear();
        self.last_frame.extend_from_slice(samples);
        self.consecutive_losses = 0;
    }

    /// Write concealment audio for a lost frame into `out`.
    ///
    /// Allocates nothing, so it may run on the audio callback.
    /// `out` is filled to its own length, so a caller with a different frame
    /// size still gets a complete buffer.
    pub fn conceal_into(&mut self, out: &mut [f32]) {
        self.consecutive_losses += 1;

        if self.consecutive_losses > MAX_LOSSES_BEFORE_SILENCE {
            out.fill(0.0);
            return;
        }

        let gain = FADEOUT_PER_LOSS.powi(self.consecutive_losses as i32);
        for (slot, &last) in out.iter_mut().zip(self.last_frame.iter()) {
            *slot = last * gain;
        }
        // A shorter stored frame than the caller asked for leaves a tail; it
        // must be silence rather than whatever the buffer held before.
        if out.len() > self.last_frame.len() {
            out[self.last_frame.len()..].fill(0.0);
        }
    }

    /// Reset PLC state
    ///
    /// Call this when reconnecting or starting a new stream.
    pub fn reset(&mut self) {
        let total_samples = self.frame_size as usize * self.channels as usize;
        self.last_frame = vec![0.0; total_samples];
        self.consecutive_losses = 0;
    }

    /// Get number of consecutive losses
    pub fn consecutive_losses(&self) -> u32 {
        self.consecutive_losses
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn conceal(plc: &mut PcmPlc) -> Vec<f32> {
        let mut out = vec![f32::NAN; plc.frame_size as usize * plc.channels as usize];
        plc.conceal_into(&mut out);
        out
    }

    #[test]
    fn test_plc_first_loss() {
        let mut plc = PcmPlc::new(120, 1);

        // Store a frame
        let frame: Vec<f32> = (0..120).map(|i| i as f32 / 120.0).collect();
        plc.store_frame(&frame);

        // First loss - should repeat with fadeout
        let concealed = conceal(&mut plc);
        assert_eq!(concealed.len(), 120);

        // Should be attenuated by fadeout_factor (0.85)
        for (i, &sample) in concealed.iter().enumerate() {
            let expected = frame[i] * 0.85;
            assert!((sample - expected).abs() < 1e-6, "Sample {} mismatch", i);
        }
    }

    #[test]
    fn test_plc_consecutive_losses() {
        let mut plc = PcmPlc::new(120, 1);

        // Store a frame with constant value for easy testing
        let frame = vec![1.0; 120];
        plc.store_frame(&frame);

        // Multiple consecutive losses
        let c1 = conceal(&mut plc);
        assert!((c1[0] - 0.85).abs() < 1e-6); // 0.85^1

        let c2 = conceal(&mut plc);
        assert!((c2[0] - 0.7225).abs() < 1e-4); // 0.85^2

        let c3 = conceal(&mut plc);
        assert!((c3[0] - 0.614125).abs() < 1e-4); // 0.85^3
    }

    #[test]
    fn test_plc_silence_after_many_losses() {
        let mut plc = PcmPlc::new(120, 1);

        let frame = vec![1.0; 120];
        plc.store_frame(&frame);

        // Generate 6 concealment frames (max is 5)
        for _ in 0..6 {
            conceal(&mut plc);
        }

        // 6th+ should be silence
        let concealed = conceal(&mut plc);
        assert!(concealed.iter().all(|&s| s == 0.0));
    }

    #[test]
    fn test_plc_reset_on_good_frame() {
        let mut plc = PcmPlc::new(120, 1);

        let frame = vec![1.0; 120];
        plc.store_frame(&frame);

        // Some losses
        conceal(&mut plc);
        conceal(&mut plc);
        assert_eq!(plc.consecutive_losses(), 2);

        // Good frame resets counter
        plc.store_frame(&frame);
        assert_eq!(plc.consecutive_losses(), 0);

        // Next loss starts from 1 again
        let c = conceal(&mut plc);
        assert!((c[0] - 0.85).abs() < 1e-6);
    }

    #[test]
    fn test_plc_stereo() {
        let mut plc = PcmPlc::new(120, 2);

        // Stereo frame: 120 samples * 2 channels = 240 total
        let frame: Vec<f32> = (0..240).map(|i| (i % 2) as f32).collect();
        plc.store_frame(&frame);

        let concealed = conceal(&mut plc);
        assert_eq!(concealed.len(), 240);
    }

    #[test]
    fn test_plc_reset() {
        let mut plc = PcmPlc::new(120, 1);

        let frame = vec![1.0; 120];
        plc.store_frame(&frame);
        conceal(&mut plc);
        conceal(&mut plc);

        plc.reset();
        assert_eq!(plc.consecutive_losses(), 0);
        assert!(plc.last_frame.iter().all(|&s| s == 0.0));
    }
}
