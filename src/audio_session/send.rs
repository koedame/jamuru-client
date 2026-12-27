//! The thread that sends what is captured.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::audio::{
    capture_to_wire, discard_queued, taps, BurstProbe, CaptureRing, GainRamp, SwitchedLimiter,
    WIRE_CHANNELS,
};
use crate::link::Senders;
use crate::network::SharedPcm;

/// What the send thread reads and is told, besides the audio itself
pub(super) struct SendFeed {
    /// The ring the capture callback fills. Replaced whole when the input is opened again.
    pub ring: Arc<Mutex<CaptureRing>>,
    /// The connections of the links that are up
    pub senders: Senders,
    pub is_muted: Arc<AtomicBool>,
    pub local_volume: Arc<AtomicU32>,
    pub local_pan: Arc<AtomicI32>,
    /// Whether what is sent is held at 0 dBFS
    pub limiter_on: Arc<AtomicBool>,
    /// Counts the frames the limiter brought down
    pub limited_frames: Arc<AtomicU64>,
    /// Cleared to stop the thread
    pub running: Arc<AtomicBool>,
    pub frame_size: usize,
    pub sample_rate: u32,
    /// Sees the frames as they are sent
    pub probe: Option<Arc<BurstProbe>>,
}

/// Starts the dedicated thread that sends the captured audio (no tokio overhead on the capture
/// side): it reads frames from the capture ring and sends each, through every link that is up
pub(super) fn spawn(feed: SendFeed) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        crate::audio::priority::set_current_thread_realtime_priority("send");
        let SendFeed {
            ring,
            senders,
            is_muted,
            local_volume,
            local_pan,
            limiter_on,
            limited_frames,
            running,
            frame_size: send_buffer_size,
            sample_rate,
            probe,
        } = feed;

        // A mini tokio runtime just for async send operations
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("Failed to create send thread runtime");

        let mut timestamp: u32 = 0;
        // What every link with PCM sends is encoded once per frame
        let mut shared_pcm = SharedPcm::new(WIRE_CHANNELS);
        // Room for the widest capture, so a switch between mono and stereo
        // needs no new allocation
        let mut send_buffer = vec![0.0f32; send_buffer_size * WIRE_CHANNELS];
        // Stereo buffer for pan-converted output (2x mono size)
        let mut stereo_send_buffer = vec![0.0f32; send_buffer_size * 2];
        // Muting fades the microphone out (and unmuting in) rather than cutting
        // it, so the other side does not hear a click.
        let mut mute_ramp = GainRamp::new(sample_rate);
        let mut limiter = SwitchedLimiter::new(sample_rate, limiter_on, limited_frames);

        // Capture opened before this thread started, so the ring holds what
        // was captured meanwhile. Sent, that would be a burst of old audio
        // ahead of the live frames, and the other side's play-out buffer
        // overflows on it. From here on the ring is read as it fills whether
        // or not a link is up, so nothing old waits for the next link either.
        if let Ok(mut ring) = ring.lock() {
            discard_queued(&mut ring.consumer);
        }

        let idle = IdleWait::new(send_buffer_size, sample_rate);
        let mut last_read: Option<std::time::Instant> = None;
        while running.load(Ordering::SeqCst) {
            // Try to read a frame from capture ring buffer. Yields the channel
            // count of the frame read: a frame is `send_buffer_size` samples
            // per channel.
            let channels_read = {
                if let Ok(mut ring) = ring.try_lock() {
                    let channels = ring.channels;
                    let frame_samples = send_buffer_size * channels;
                    let available = ring.consumer.slots();
                    if available >= frame_samples {
                        if let Ok(chunk) = ring.consumer.read_chunk(frame_samples) {
                            let slices = chunk.as_slices();
                            send_buffer[..slices.0.len()].copy_from_slice(slices.0);
                            if !slices.1.is_empty() {
                                send_buffer[slices.0.len()..frame_samples]
                                    .copy_from_slice(slices.1);
                            }
                            chunk.commit_all();
                            Some(channels)
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                }
            };

            if let Some(channels) = channels_read {
                let mute_target = if is_muted.load(Ordering::SeqCst) {
                    0.0
                } else {
                    1.0
                };
                // Nothing is sent once the fade-out has finished
                if !mute_ramp.is_silent_at(mute_target) {
                    let volume = local_volume.load(Ordering::SeqCst) as f32 / 100.0;
                    let pan = local_pan.load(Ordering::SeqCst);
                    capture_to_wire(
                        &send_buffer[..send_buffer_size * channels],
                        channels,
                        volume,
                        pan,
                        &mut stereo_send_buffer,
                    );
                    mute_ramp.apply(&mut stereo_send_buffer, WIRE_CHANNELS, mute_target);
                    // Last, so that nothing after the volume, the pan and the fade can
                    // put a sample over what the wire carries
                    limiter.process(&mut stereo_send_buffer, WIRE_CHANNELS);
                    if let Some(taps) = taps() {
                        taps.sent(&mut stereo_send_buffer);
                    }

                    // Everyone gets the same frame, each through their own link
                    let targets = senders
                        .read()
                        .map(|senders| senders.clone())
                        .unwrap_or_else(|e| e.into_inner().clone());
                    shared_pcm.next_frame();
                    rt.block_on(async {
                        let mut noted = false;
                        for connection in targets.iter() {
                            let conn = connection.lock().await;
                            if conn.is_connected() {
                                if let (Some(probe), false) = (&probe, noted) {
                                    probe.note_sent(&stereo_send_buffer);
                                    noted = true;
                                }
                                if let Err(e) = conn
                                    .send_audio_shared(
                                        &stereo_send_buffer,
                                        timestamp,
                                        &mut shared_pcm,
                                    )
                                    .await
                                {
                                    tracing::warn!("Failed to send audio: {}", e);
                                }
                            }
                        }
                    });
                }
                timestamp = timestamp.wrapping_add(send_buffer_size as u32);
                last_read = Some(std::time::Instant::now());
            } else {
                std::thread::sleep(idle.sleep_for(last_read, std::time::Instant::now()));
            }
        }
    })
}

struct IdleWait {
    frame_period: std::time::Duration,
    margin: std::time::Duration,
}

impl IdleWait {
    const POLL: std::time::Duration = std::time::Duration::from_micros(100);
    const MIN_LONG_SLEEP: std::time::Duration = std::time::Duration::from_micros(150);

    fn new(frame_size: usize, sample_rate: u32) -> Self {
        let frame_period = if sample_rate == 0 {
            std::time::Duration::ZERO
        } else {
            std::time::Duration::from_secs_f64(frame_size as f64 / sample_rate as f64)
        };
        let margin = std::cmp::max(std::time::Duration::from_micros(300), frame_period / 4);
        Self {
            frame_period,
            margin,
        }
    }

    fn sleep_for(
        &self,
        last_read: Option<std::time::Instant>,
        now: std::time::Instant,
    ) -> std::time::Duration {
        if let Some(read) = last_read {
            let wake = read + self.frame_period.saturating_sub(self.margin);
            if let Some(until_wake) = wake.checked_duration_since(now) {
                if until_wake > Self::MIN_LONG_SLEEP {
                    return until_wake.min(self.frame_period);
                }
            }
        }
        Self::POLL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn idle() -> IdleWait {
        IdleWait::new(64, 48_000)
    }

    #[test]
    fn no_frame_has_been_read_yet_then_it_polls_every_100_microseconds() {
        assert_eq!(
            idle().sleep_for(None, Instant::now()),
            Duration::from_micros(100)
        );
    }

    #[test]
    fn a_frame_was_just_read_then_it_sleeps_until_shortly_before_the_next_is_due() {
        let read = Instant::now();
        let slept = idle().sleep_for(Some(read), read);
        assert!(slept > Duration::from_micros(950) && slept < Duration::from_micros(1050));
    }

    #[test]
    fn the_next_frame_is_nearly_due_then_it_polls_every_100_microseconds() {
        let read = Instant::now();
        let now = read + Duration::from_micros(1000);
        assert_eq!(
            idle().sleep_for(Some(read), now),
            Duration::from_micros(100)
        );
    }

    #[test]
    fn the_next_frame_is_overdue_then_it_polls_every_100_microseconds() {
        let read = Instant::now();
        let now = read + Duration::from_millis(50);
        assert_eq!(
            idle().sleep_for(Some(read), now),
            Duration::from_micros(100)
        );
    }

    #[test]
    fn any_time_after_a_read_then_it_never_sleeps_longer_than_one_frame_period() {
        let idle = idle();
        let read = Instant::now();
        for micros in 0..3000 {
            let slept = idle.sleep_for(Some(read), read + Duration::from_micros(micros));
            assert!(
                slept <= idle.frame_period.max(IdleWait::POLL),
                "{micros}µs: {slept:?}"
            );
        }
    }

    #[test]
    fn the_sample_rate_is_zero_then_it_polls_every_100_microseconds() {
        let idle = IdleWait::new(64, 0);
        let read = Instant::now();
        assert_eq!(idle.sleep_for(Some(read), read), Duration::from_micros(100));
    }

    #[test]
    fn a_long_frame_period_then_the_margin_is_a_quarter_of_it() {
        let idle = IdleWait::new(960, 48_000);
        assert_eq!(idle.margin, Duration::from_millis(5));
    }
}
