#![cfg(target_os = "linux")]

use std::sync::mpsc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{BufferSize, Device, StreamConfig, StreamInstant};

const RUN: Duration = Duration::from_millis(400);
const PERIOD_FRAMES: u32 = 64;

fn null_device() -> Device {
    let id = "alsa:null".parse().expect("a device id");
    cpal::default_host()
        .device_by_id(&id)
        .expect("ALSA offers the null device")
}

fn config() -> StreamConfig {
    StreamConfig {
        channels: 2,
        sample_rate: 48_000,
        buffer_size: BufferSize::Fixed(PERIOD_FRAMES),
    }
}

fn assert_the_instants_follow_the_clock(
    instants: mpsc::Receiver<StreamInstant>,
    elapsed: Duration,
) {
    let instants: Vec<StreamInstant> = instants.try_iter().collect();
    let first = *instants.first().expect("the stream called back");
    let last = *instants.last().expect("the stream called back");
    let covered = last.duration_since(first);

    assert!(
        covered >= RUN / 2 && covered <= elapsed,
        "the callback timestamps cover {covered:?} of a {elapsed:?} run"
    );
}

#[test]
fn an_input_stream_reports_capture_times_that_follow_the_clock() {
    let (sender, receiver) = mpsc::channel();
    let started = Instant::now();
    let stream = null_device()
        .build_input_stream(
            config(),
            move |_: &[i16], info| {
                let _ = sender.send(info.timestamp().callback);
            },
            |error| eprintln!("{error}"),
            None,
        )
        .expect("the input stream opens");
    stream.play().expect("the input stream starts");
    std::thread::sleep(RUN);
    drop(stream);

    assert_the_instants_follow_the_clock(receiver, started.elapsed());
}

#[test]
fn an_output_stream_reports_playback_times_that_follow_the_clock() {
    let (sender, receiver) = mpsc::channel();
    let started = Instant::now();
    let stream = null_device()
        .build_output_stream(
            config(),
            move |samples: &mut [i16], info| {
                samples.fill(0);
                let _ = sender.send(info.timestamp().callback);
            },
            |error| eprintln!("{error}"),
            None,
        )
        .expect("the output stream opens");
    stream.play().expect("the output stream starts");
    std::thread::sleep(RUN);
    drop(stream);

    assert_the_instants_follow_the_clock(receiver, started.elapsed());
}
