//! Listening to and feeding the audio path of a running session.
//!
//! `debug.audio_record` records what passes one of three points, and
//! `debug.audio_tone` puts a sine wave in place of what passes one of two, so
//! that the far end of a call can measure it. The audio paths call [`observe`]
//! and [`inject`] on every frame; both cost one failed `try_lock` when nothing
//! is armed, and never wait, so a device callback is not stalled by a debugger.
//!
//! Only builds with `debug-tools` contain this module.

use std::f32::consts::TAU;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use serde_json::{json, Value};

/// Where in the path a frame is seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Point {
    /// What the input device captured, in the device's picked channels.
    Input,
    /// What is about to be sent: stereo, with volume, pan and mute applied.
    Sent,
    /// What is about to be played: stereo, after the peers are mixed.
    Output,
}

impl Point {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "input" => Some(Self::Input),
            "sent" => Some(Self::Sent),
            "output" => Some(Self::Output),
            _ => None,
        }
    }
}

impl Point {
    fn index(self) -> usize {
        self as usize
    }
}

/// What the audio path of the core calls on each frame.
struct CoreTaps;

impl jamjam::audio::Taps for CoreTaps {
    fn input(&self, samples: &[f32], channels: usize) {
        observe(Point::Input, samples, channels);
    }

    fn sent(&self, stereo: &mut [f32]) {
        inject(Point::Sent, stereo, jamjam::audio::WIRE_CHANNELS);
        observe(Point::Sent, stereo, jamjam::audio::WIRE_CHANNELS);
    }

    fn output(&self, stereo: &mut [f32]) {
        inject(Point::Output, stereo, jamjam::audio::WIRE_CHANNELS);
        observe(Point::Output, stereo, jamjam::audio::WIRE_CHANNELS);
    }
}

/// Puts the taps in the audio path of the core.
pub fn install() {
    jamjam::audio::set_taps(&CoreTaps);
}

/// The longest recording. The method runs at most 25 seconds.
pub const MAX_RECORD_SECONDS: f32 = 20.0;

/// The largest WAV a recording may come back as. A frame carries 1 MiB and the
/// WAV travels as base64.
pub const MAX_WAV_BYTES: usize = 600_000;

/// A run of near-silence at least this long, between signal, is a dropout.
///
/// Shorter than one packet of the smallest frame size (32 samples, 0.67 ms at
/// 48 kHz): a lost or late packet leaves a gap of exactly one frame, and the
/// longer limit this replaced (2 ms) counted a run of 64-sample gaps as none.
const DROPOUT_SECONDS: f32 = 0.0005;

/// Below this a sample counts as silence.
const SILENCE: f32 = 1e-4;

/// The FFT window, the most recent samples of a channel.
const FFT_WINDOW: usize = 1 << 16;

static SAMPLE_RATE: AtomicU32 = AtomicU32::new(48_000);

/// What is armed at each point, one lock per point and kind. The points are
/// called from different threads (the capture callback, the send thread, the
/// output callback) on every frame; behind one shared lock a call that lost
/// the race for it did nothing, so a frame went out with the captured audio in
/// place of the tone, and what the far end heard was not what was armed.
static RECORDINGS: [Mutex<Option<Recording>>; POINTS] = [const { Mutex::new(None) }; POINTS];
static TONES: [Mutex<Option<Tone>>; POINTS] = [const { Mutex::new(None) }; POINTS];
const POINTS: usize = 3;

/// Set while a recording runs; only one at a time.
static RECORDING: AtomicBool = AtomicBool::new(false);

fn lock<T>(slot: &Mutex<T>) -> MutexGuard<'_, T> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

struct Recording {
    point: Point,
    channels: usize,
    sample_rate: u32,
    want_samples: usize,
    samples: Vec<f32>,
}

struct Tone {
    frequency: f32,
    amplitude: f32,
    /// The 1-based channel the tone is on, the others being silent; `None`
    /// puts it on every channel.
    channel: Option<u32>,
    /// Frames still to fill.
    remaining: u64,
    phase: f32,
}

/// The session's sample rate, set when streaming starts. The paths do not each
/// carry it to the call sites.
pub fn set_sample_rate(rate: u32) {
    SAMPLE_RATE.store(rate, Ordering::Relaxed);
}

/// Records `samples` (interleaved, `channels` per frame) if a recording of
/// `point` is armed.
pub fn observe(point: Point, samples: &[f32], channels: usize) {
    let Ok(mut slot) = RECORDINGS[point.index()].try_lock() else {
        return;
    };
    let Some(recording) = slot.as_mut() else {
        return;
    };
    if recording.channels == 0 {
        recording.channels = channels;
        recording.want_samples *= channels;
        // Stereo was reserved when the recording was armed; more channels grow it once.
        let missing = recording
            .want_samples
            .saturating_sub(recording.samples.capacity());
        recording.samples.reserve_exact(missing);
    }
    if recording.channels != channels {
        return;
    }
    let room = recording.want_samples - recording.samples.len();
    recording
        .samples
        .extend_from_slice(&samples[..samples.len().min(room)]);
}

/// Replaces `samples` (interleaved, `channels` per frame) with the armed tone
/// if one is armed for `point`.
pub fn inject(point: Point, samples: &mut [f32], channels: usize) {
    let Ok(mut slot) = TONES[point.index()].try_lock() else {
        return;
    };
    let Some(tone) = slot.as_mut() else {
        return;
    };
    if channels == 0 {
        return;
    }
    let step = TAU * tone.frequency / SAMPLE_RATE.load(Ordering::Relaxed) as f32;
    for frame in samples.chunks_mut(channels) {
        if tone.remaining == 0 {
            break;
        }
        let value = tone.amplitude * tone.phase.sin();
        tone.phase = (tone.phase + step) % TAU;
        tone.remaining -= 1;
        match tone.channel {
            Some(channel) if (channel as usize) <= frame.len() && channel > 0 => {
                frame.fill(0.0);
                frame[channel as usize - 1] = value;
            }
            _ => frame.fill(value),
        }
    }
    if tone.remaining == 0 {
        *slot = None;
    }
}

/// Arms a tone, on every channel or only on `channel` (1-based). It ends by
/// itself after `seconds`; a second call replaces it.
pub fn arm_tone(point: Point, frequency: f32, amplitude: f32, channel: Option<u32>, seconds: f32) {
    let frames = (seconds * SAMPLE_RATE.load(Ordering::Relaxed) as f32) as u64;
    *lock(&TONES[point.index()]) = Some(Tone {
        frequency,
        amplitude,
        channel,
        remaining: frames,
        phase: 0.0,
    });
}

/// Records `point` for `seconds` and analyzes it. The recording starts with the
/// first frame that arrives, so what comes back is `seconds` of a running path;
/// a path that delivers nothing within the time is an error.
pub async fn record(point: Point, seconds: f32, keep_wav: bool) -> Result<Value, String> {
    if RECORDING.swap(true, Ordering::AcqRel) {
        return Err("another recording is running".into());
    }
    let _running = RecordingRuns;
    let rate = SAMPLE_RATE.load(Ordering::Relaxed);
    *lock(&RECORDINGS[point.index()]) = Some(Recording {
        point,
        channels: 0,
        sample_rate: rate,
        // Frames until the first callback says how many channels there are.
        want_samples: (seconds * rate as f32) as usize,
        samples: Vec::with_capacity((seconds * rate as f32) as usize * 2),
    });
    tokio::time::sleep(std::time::Duration::from_secs_f32(seconds + 0.5)).await;
    let recording = lock(&RECORDINGS[point.index()])
        .take()
        .ok_or("the recording was lost")?;
    if recording.channels == 0 {
        return Err(format!(
            "nothing passed the {:?} point: is a session running?",
            recording.point
        ));
    }
    Ok(analyze(&recording, keep_wav))
}

/// Ends the run of a recording, also when the call is dropped before it ends.
struct RecordingRuns;

impl Drop for RecordingRuns {
    fn drop(&mut self) {
        RECORDING.store(false, Ordering::Release);
    }
}

fn analyze(recording: &Recording, keep_wav: bool) -> Value {
    let channels = recording.channels;
    let rate = recording.sample_rate as f32;
    let frames = recording.samples.len() / channels;
    let per_channel: Vec<Value> = (0..channels)
        .map(|channel| {
            let signal: Vec<f32> = recording
                .samples
                .iter()
                .skip(channel)
                .step_by(channels)
                .copied()
                .collect();
            let peak = signal.iter().fold(0.0f32, |m, s| m.max(s.abs()));
            let rms =
                (signal.iter().map(|s| s * s).sum::<f32>() / signal.len().max(1) as f32).sqrt();
            json!({
                "channel": channel + 1,
                "peak": peak,
                "peak_dbfs": dbfs(peak),
                "rms": rms,
                "rms_dbfs": dbfs(rms),
                "dominant_hz": dominant_frequency(&signal, rate),
                "dropouts": dropouts(&signal, rate),
            })
        })
        .collect();
    let mut result = json!({
        "point": format!("{:?}", recording.point).to_lowercase(),
        "sample_rate": recording.sample_rate,
        "channels": channels,
        "frames": frames,
        "seconds": frames as f32 / rate,
        "per_channel": per_channel,
    });
    if keep_wav {
        result["wav_base64"] = match wav(recording) {
            Some(wav) => Value::String(data_encoding::BASE64.encode(&wav)),
            None => Value::Null,
        };
    }
    result
}

fn dbfs(level: f32) -> Option<f32> {
    (level > 0.0).then(|| 20.0 * level.log10())
}

/// The number of runs of near-silence lasting [`DROPOUT_SECONDS`] or more
/// between the first and the last sample that is not silent.
fn dropouts(signal: &[f32], rate: f32) -> u32 {
    let Some(first) = signal.iter().position(|s| s.abs() > SILENCE) else {
        return 0;
    };
    let last = signal
        .iter()
        .rposition(|s| s.abs() > SILENCE)
        .unwrap_or(first);
    let shortest = (DROPOUT_SECONDS * rate) as usize;
    let (mut run, mut count) = (0usize, 0u32);
    for sample in &signal[first..=last] {
        if sample.abs() <= SILENCE {
            run += 1;
        } else {
            if run >= shortest {
                count += 1;
            }
            run = 0;
        }
    }
    count
}

/// The frequency with the most energy in the last [`FFT_WINDOW`] samples, or
/// none for silence.
fn dominant_frequency(signal: &[f32], rate: f32) -> Option<f32> {
    let take = signal.len().min(FFT_WINDOW);
    let n = take.next_power_of_two() / if take.is_power_of_two() { 1 } else { 2 };
    if n < 64 {
        return None;
    }
    let window = &signal[signal.len() - n..];
    let mut re: Vec<f32> = window
        .iter()
        .enumerate()
        .map(|(i, s)| s * (0.5 - 0.5 * (TAU * i as f32 / n as f32).cos()))
        .collect();
    let mut im = vec![0.0f32; n];
    fft(&mut re, &mut im);
    let (bin, power) =
        (1..n / 2)
            .map(|k| (k, re[k] * re[k] + im[k] * im[k]))
            .fold(
                (0, 0.0f32),
                |best, next| if next.1 > best.1 { next } else { best },
            );
    (power > 1e-9).then_some(bin as f32 * rate / n as f32)
}

/// In-place radix-2 FFT; `re.len()` is a power of two.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    let mut len = 2;
    while len <= n {
        let angle = -TAU / len as f32;
        let (wr, wi) = (angle.cos(), angle.sin());
        for start in (0..n).step_by(len) {
            let (mut cr, mut ci) = (1.0f32, 0.0f32);
            for k in 0..len / 2 {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cr - im[b] * ci, re[b] * ci + im[b] * cr);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
                (cr, ci) = (cr * wr - ci * wi, cr * wi + ci * wr);
            }
        }
        len <<= 1;
    }
}

/// 16-bit PCM WAV of the recording, or none if it is over [`MAX_WAV_BYTES`].
fn wav(recording: &Recording) -> Option<Vec<u8>> {
    let data_bytes = recording.samples.len() * 2;
    if data_bytes + 44 > MAX_WAV_BYTES {
        return None;
    }
    let channels = recording.channels as u16;
    let mut out = Vec::with_capacity(data_bytes + 44);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&recording.sample_rate.to_le_bytes());
    out.extend_from_slice(&(recording.sample_rate * channels as u32 * 2).to_le_bytes());
    out.extend_from_slice(&(channels * 2).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for sample in &recording.samples {
        out.extend_from_slice(&((sample.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, rate: f32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|i| 0.5 * (TAU * hz * i as f32 / rate).sin())
            .collect()
    }

    #[test]
    fn a_sine_wave_reports_its_frequency() {
        let signal = sine(1000.0, 48_000.0, 48_000);

        let found = dominant_frequency(&signal, 48_000.0).unwrap();

        assert!((found - 1000.0).abs() < 2.0, "{}", found);
    }

    /// What is armed is shared by the whole process, so the tests that arm
    /// anything take this first.
    static ARMED: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// The tones armed here are shared by the whole process, so one test
    /// covers both shapes in turn.
    #[test]
    fn a_tone_on_one_channel_leaves_the_other_silent_and_a_tone_without_one_fills_both() {
        let _armed = ARMED.blocking_lock();
        set_sample_rate(48_000);
        let mut frames = vec![0.5f32; 8];

        arm_tone(Point::Sent, 1000.0, 0.5, Some(1), 1.0);
        inject(Point::Sent, &mut frames, 2);
        assert!(
            frames.chunks(2).skip(1).any(|frame| frame[0] != 0.0),
            "the tone is on the left"
        );
        assert!(
            frames.chunks(2).all(|frame| frame[1] == 0.0),
            "the right is silent: {frames:?}"
        );

        arm_tone(Point::Sent, 1000.0, 0.5, None, 1.0);
        inject(Point::Sent, &mut frames, 2);
        assert!(frames
            .chunks(2)
            .skip(1)
            .all(|frame| frame[0] != 0.0 && frame[0] == frame[1]));

        // A tone of no length ends at once and leaves nothing armed.
        arm_tone(Point::Sent, 1000.0, 0.5, None, 0.0);
        inject(Point::Sent, &mut frames, 2);
    }

    /// The bug this guards: the tone and the recordings of all three points
    /// shared one lock, and a call that found it taken did nothing. A frame
    /// whose tone was skipped went out as what the microphone had captured, and
    /// where the microphone hears the speakers the far end heard the tone
    /// grow to many times the full scale.
    #[test]
    fn a_tone_is_put_in_every_frame_while_other_points_are_being_recorded_or_injected() {
        let _armed = ARMED.blocking_lock();
        set_sample_rate(48_000);
        arm_tone(Point::Sent, 1000.0, 0.5, None, 1.0);

        for busy in [
            &RECORDINGS[Point::Sent.index()],
            &RECORDINGS[Point::Output.index()],
        ] {
            let _taken = lock(busy);
            let mut frames = vec![9.0f32; 128];
            inject(Point::Sent, &mut frames, 2);
            assert!(frames.iter().all(|s| s.abs() <= 0.5), "{frames:?}");
        }
        let _taken = lock(&TONES[Point::Output.index()]);
        let mut frames = vec![9.0f32; 128];
        inject(Point::Sent, &mut frames, 2);
        assert!(frames.iter().all(|s| s.abs() <= 0.5), "{frames:?}");

        arm_tone(Point::Sent, 1000.0, 0.5, None, 0.0);
        inject(Point::Sent, &mut frames, 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_second_recording_is_turned_away_while_one_runs_and_taken_again_once_it_has_gone() {
        let _armed = ARMED.lock().await;
        set_sample_rate(48_000);

        let first = tokio::spawn(record(Point::Sent, 10.0, false));
        tokio::task::yield_now().await;
        let second = record(Point::Output, 0.1, false).await;
        assert_eq!(second.unwrap_err(), "another recording is running");

        // The call is dropped before its time is up, as a closed connection does.
        first.abort();
        let _ = first.await;
        let third = record(Point::Output, 0.1, false).await;
        assert!(third.unwrap_err().starts_with("nothing passed"));
    }

    #[test]
    fn silence_has_no_dominant_frequency_and_no_dropouts() {
        let signal = vec![0.0; 4800];

        assert_eq!(dominant_frequency(&signal, 48_000.0), None);
        assert_eq!(dropouts(&signal, 48_000.0), 0);
    }

    #[test]
    fn a_gap_inside_a_tone_is_one_dropout() {
        let mut signal = sine(440.0, 48_000.0, 24_000);
        signal[10_000..10_500].fill(0.0);

        assert_eq!(dropouts(&signal, 48_000.0), 1);
    }

    #[test]
    fn a_gap_of_one_packet_inside_a_tone_is_one_dropout() {
        for frame in [32usize, 64, 128] {
            let mut signal = sine(700.0, 48_000.0, 48_000);
            signal[10_000..10_000 + frame].fill(0.0);

            assert_eq!(dropouts(&signal, 48_000.0), 1, "a gap of {} samples", frame);
        }
    }

    #[test]
    fn several_gaps_one_packet_long_are_counted_one_by_one() {
        let mut signal = sine(700.0, 48_000.0, 48_000);
        for start in [4_000usize, 4_128, 20_000] {
            signal[start..start + 64].fill(0.0);
        }

        assert_eq!(dropouts(&signal, 48_000.0), 3);
    }

    #[test]
    fn the_zero_crossings_of_a_tone_are_not_dropouts() {
        for hz in [50.0, 700.0, 4_000.0] {
            assert_eq!(
                dropouts(&sine(hz, 48_000.0, 48_000), 48_000.0),
                0,
                "{} Hz",
                hz
            );
        }
    }

    #[test]
    fn a_clean_tone_has_no_dropouts() {
        assert_eq!(dropouts(&sine(100.0, 48_000.0, 48_000), 48_000.0), 0);
    }

    #[test]
    fn a_wav_holds_the_samples_it_was_given() {
        let recording = Recording {
            point: Point::Sent,
            channels: 2,
            sample_rate: 48_000,
            want_samples: 4,
            samples: vec![0.5, -0.5, 1.0, -1.0],
        };

        let bytes = wav(&recording).unwrap();

        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(bytes.len(), 44 + 8);
        assert_eq!(i16::from_le_bytes([bytes[44], bytes[45]]), 16383);
        assert_eq!(i16::from_le_bytes([bytes[48], bytes[49]]), 32767);
    }

    #[test]
    fn a_recording_too_big_for_a_frame_comes_back_without_a_wav() {
        let recording = Recording {
            point: Point::Input,
            channels: 2,
            sample_rate: 48_000,
            want_samples: 0,
            samples: vec![0.0; MAX_WAV_BYTES],
        };

        assert!(wav(&recording).is_none());
    }

    #[tokio::test(start_paused = true)]
    async fn a_recording_of_the_input_of_what_is_sent_or_of_what_is_played_holds_what_passed_there()
    {
        use jamjam::audio::Taps;
        let _armed = ARMED.lock().await;
        set_sample_rate(48_000);

        for (point, level) in [
            (Point::Input, 0.25),
            (Point::Sent, 0.5),
            (Point::Output, 0.75),
        ] {
            let recording = tokio::spawn(record(point, 0.1, false));
            tokio::task::yield_now().await;
            CoreTaps.input(&[0.25; 64], 2);
            CoreTaps.sent(&mut [0.5; 64]);
            CoreTaps.output(&mut [0.75; 64]);

            let recorded = recording.await.unwrap().unwrap();

            assert_eq!(recorded["per_channel"][0]["peak"], level, "{point:?}");
            assert_eq!(recorded["frames"], 32, "{point:?}");
        }
    }

    #[test]
    fn a_tone_armed_for_what_is_sent_or_played_takes_the_place_of_what_passes_there() {
        use jamjam::audio::Taps;
        let _armed = ARMED.blocking_lock();
        set_sample_rate(48_000);

        for point in [Point::Sent, Point::Output] {
            arm_tone(point, 1000.0, 0.5, None, 1.0);
            let mut frames = [0.0f32; 64];
            match point {
                Point::Sent => CoreTaps.sent(&mut frames),
                _ => CoreTaps.output(&mut frames),
            }
            arm_tone(point, 1000.0, 0.5, None, 0.0);
            CoreTaps.sent(&mut [0.0; 2]);
            CoreTaps.output(&mut [0.0; 2]);

            assert!(frames.iter().any(|s| *s != 0.0), "{point:?}");
        }
    }
}
