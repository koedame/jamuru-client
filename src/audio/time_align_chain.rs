//! The recording and streaming path with voices lined up in time, through the same chain the
//! output callback runs: receive path, mix, delay, recording tap.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64};
use std::sync::Arc;

use uuid::Uuid;

use super::time_align::{plan, Reference, Room, VoiceFacts};
use super::{
    playout_source, AudioPreset, LocalMonitor, PeerGain, PeerMeter, PeerMix, ReceivePath,
    RecordingTap, SwitchedLimiter, VoiceHandle,
};

const RATE: u32 = 48_000;
/// One millisecond of audio in a frame
const FRAME: u32 = 48;
const FRAMES_PER_MS: usize = 48;

fn pcm(samples: &[f32]) -> Vec<u8> {
    let mut bytes = Vec::new();
    crate::audio::encode_packed_exact(samples, 2, &mut bytes);
    bytes
}

struct Player {
    id: Uuid,
    receive: ReceivePath,
    gain: Arc<PeerGain>,
    _voice: VoiceHandle,
    /// How loud their click is
    click: f32,
    /// When their click reaches this app, in ms after the reference's beat
    arrives_ms: usize,
}

fn player(mix: &PeerMix, n: u128, click: f32, arrives_ms: usize) -> Player {
    let receive = ReceivePath::new(
        AudioPreset::ZeroLatency.codec_type(),
        RATE,
        FRAME,
        AudioPreset::ZeroLatency.jitter_buffer_frames(),
    )
    .expect("a PCM receive path");
    receive.follow_peer_channels(2);
    let gain = Arc::new(PeerGain::default());
    let voice = mix
        .add(
            receive.clone(),
            gain.clone(),
            Arc::new(PeerMeter::default()),
        )
        .expect("a free place");
    Player {
        id: Uuid::from_u128(n),
        receive,
        gain,
        _voice: voice,
        click,
        arrives_ms,
    }
}

fn limiter() -> SwitchedLimiter {
    SwitchedLimiter::new(
        RATE,
        Arc::new(AtomicBool::new(false)),
        Arc::new(AtomicU64::new(0)),
    )
}

/// What the three players' facts say of when they reach this app, and the room that says it:
/// the beat is this app's own, and each answers after the line to them, their devices and the
/// line back
fn room(players: &[Player], facts: &[VoiceFacts]) -> Room {
    Room {
        reference: Reference::Myself,
        own_device_ms: Some(0.0),
        own_manual_ms: 0.0,
        extra_ms: 0.0,
        voices: players
            .iter()
            .zip(facts)
            .map(|(player, facts)| (player.id, *facts))
            .collect(),
    }
}

fn facts(from_reference: f64, device: f64, to_me: f64) -> VoiceFacts {
    VoiceFacts {
        to_me_ms: Some(to_me),
        from_reference_ms: Some(from_reference),
        device_ms: Some(device),
        manual_ms: 0.0,
    }
}

struct Run {
    /// What the listener hears, in samples of the left channel
    played: Vec<f32>,
    /// What the recording (`C`) got
    recorded: Vec<f32>,
    /// What `B` got
    recorded_dry: Vec<f32>,
}

/// Plays `total_ms` of the room: every player's click reaches this app when it is due.
fn run(line_up: bool, facts_of: &[VoiceFacts], total_ms: usize) -> Run {
    let mix = PeerMix::new(9, RATE, FRAME, Arc::new(AtomicU64::new(0)));
    let players = [
        player(&mix, 1, 0.2, 42),
        player(&mix, 2, 0.3, 63),
        player(&mix, 3, 0.4, 20),
    ];
    if line_up {
        let plan = plan(&room(&players, facts_of));
        for player in &players {
            player.gain.set_align_delay_ms(plan.voice_ms(&player.id));
        }
        mix.alignment().set_on(true);
    }
    let (b_tap, mut b_consumer) = RecordingTap::for_wiring_tests();
    let (c_tap, mut c_consumer) = RecordingTap::for_wiring_tests();
    let mut source = playout_source(
        mix.clone(),
        Arc::new(AtomicU32::new(100)),
        Arc::new(AtomicU32::new(0)),
        LocalMonitor::new(FRAME),
        limiter(),
        Some((b_tap, c_tap)),
        None,
    );

    let mut played = Vec::new();
    let mut recorded = Vec::new();
    let mut recorded_dry = Vec::new();
    let mut out = vec![0.0f32; mix.frame_samples()];
    for ms in 0..total_ms {
        for player in &players {
            let mut frame = vec![0.0f32; FRAME as usize * 2];
            if ms == player.arrives_ms {
                frame[0] = player.click;
                frame[1] = player.click;
            }
            assert!(player.receive.receive(ms as u32, &pcm(&frame)));
        }
        let samples = source(&mut out);
        played.extend(out[..samples].iter().step_by(2));
        for (consumer, into) in [
            (&mut c_consumer, &mut recorded),
            (&mut b_consumer, &mut recorded_dry),
        ] {
            let queued = consumer.slots();
            let chunk = consumer.read_chunk(queued).expect("what the tap was given");
            let (first, second) = chunk.as_slices();
            into.extend(first.iter().step_by(2));
            // A chunk read in two pieces: the second starts at an even offset as well
            into.extend(second.iter().step_by(2));
            chunk.commit_all();
        }
    }
    Run {
        played,
        recorded,
        recorded_dry,
    }
}

/// Where each sound is, as the sample its energy centres on, and how far apart they are
fn clicks(samples: &[f32]) -> Vec<usize> {
    samples
        .iter()
        .enumerate()
        .filter(|(_, s)| s.abs() > 0.01)
        .map(|(i, _)| i)
        .collect()
}

fn spread(positions: &[usize]) -> usize {
    positions.iter().max().unwrap() - positions.iter().min().unwrap()
}

/// How far apart the clicks of three players may come out of the recording: one sample
const TOLERANCE_SAMPLES: usize = 1;

fn three_players() -> Vec<VoiceFacts> {
    // 10 + 20 + 12 = 42; 30 + 5 + 28 = 63; 4 + 6 + 10 = 20
    vec![
        facts(10.0, 20.0, 12.0),
        facts(30.0, 5.0, 28.0),
        facts(4.0, 6.0, 10.0),
    ]
}

#[test]
fn when_three_players_whose_delays_differ_play_one_beat_the_recording_has_the_clicks_together_and_the_mix_as_played_has_them_apart(
) {
    let lined_up = run(true, &three_players(), 200);
    let as_played = run(false, &three_players(), 200);

    let apart = clicks(&as_played.recorded);
    assert_eq!(apart.len(), 3, "three clicks: {apart:?}");
    assert_eq!(
        spread(&apart),
        (63 - 20) * FRAMES_PER_MS,
        "as they arrive: {apart:?}"
    );

    let together = clicks(&lined_up.recorded);
    assert!(
        spread(&together) <= TOLERANCE_SAMPLES,
        "the clicks are {} samples apart: {together:?}",
        spread(&together)
    );
    let energy: f32 = lined_up.recorded.iter().map(|s| s.abs()).sum();
    assert!(
        (energy - 0.9).abs() < 1e-4,
        "nothing lost or added: {energy}"
    );
}

#[test]
fn when_the_voices_are_lined_up_the_dry_output_has_them_together_as_well() {
    let lined_up = run(true, &three_players(), 200);

    let together = clicks(&lined_up.recorded_dry);
    assert!(
        spread(&together) <= TOLERANCE_SAMPLES,
        "{together:?} apart by {}",
        spread(&together)
    );
}

#[test]
fn when_the_voices_are_lined_up_what_the_listener_hears_is_exactly_what_it_was() {
    let lined_up = run(true, &three_players(), 200);
    let as_played = run(false, &three_players(), 200);

    assert_eq!(lined_up.played, as_played.played);
}

#[test]
fn when_the_voices_are_lined_up_the_latest_one_is_not_held_back() {
    let lined_up = run(true, &three_players(), 200);
    let as_played = run(false, &three_players(), 200);

    let latest_as_played = *clicks(&as_played.recorded).iter().max().unwrap();
    let latest_lined_up = *clicks(&lined_up.recorded).iter().max().unwrap();
    assert_eq!(latest_lined_up, latest_as_played);
}

#[test]
fn when_the_figures_say_a_voice_is_a_third_of_a_millisecond_later_it_is_held_back_that_much_less() {
    // The same three, but the figures for the first say 42.3 ms where its click really arrives
    // at 42: it is held back 0.3 ms (14.4 samples) less than the others, read between two samples
    let facts = vec![
        facts(10.0, 20.0, 12.3),
        facts(30.0, 5.0, 28.0),
        facts(4.0, 6.0, 10.0),
    ];
    let lined_up = run(true, &facts, 200);

    let positions = clicks(&lined_up.recorded);
    let latest = *positions.iter().max().unwrap();
    let earliest = *positions.iter().min().unwrap();
    assert!(
        (13..=16).contains(&(latest - earliest)),
        "the first is {} samples early: {positions:?}",
        latest - earliest
    );
}

/// One player whose click reaches this app at `arrives_ms`, held back by the delays asked for
/// as the run goes on (`(at which ms, delay in ms)`), and where the recording has the click
fn lone_click_recorded_at(
    asked: &[(usize, f64)],
    arrives_ms: usize,
    total_ms: usize,
) -> Vec<usize> {
    let mix = PeerMix::new(9, RATE, FRAME, Arc::new(AtomicU64::new(0)));
    let player = player(&mix, 1, 0.5, arrives_ms);
    mix.alignment().set_on(true);
    let (b_tap, _b_consumer) = RecordingTap::for_wiring_tests();
    let (c_tap, mut c_consumer) = RecordingTap::for_wiring_tests();
    let mut source = playout_source(
        mix.clone(),
        Arc::new(AtomicU32::new(100)),
        Arc::new(AtomicU32::new(0)),
        LocalMonitor::new(FRAME),
        limiter(),
        Some((b_tap, c_tap)),
        None,
    );
    let mut out = vec![0.0f32; mix.frame_samples()];
    let mut recorded = Vec::new();
    for ms in 0..total_ms {
        for (at, delay) in asked {
            if *at == ms {
                player.gain.set_align_delay_ms(*delay);
            }
        }
        let mut frame = vec![0.0f32; FRAME as usize * 2];
        if ms == arrives_ms {
            frame[0] = player.click;
            frame[1] = player.click;
        }
        assert!(player.receive.receive(ms as u32, &pcm(&frame)));
        source(&mut out);
        let queued = c_consumer.slots();
        let chunk = c_consumer
            .read_chunk(queued)
            .expect("what the tap was given");
        let (first, second) = chunk.as_slices();
        recorded.extend(first.iter().step_by(2));
        recorded.extend(second.iter().step_by(2));
        chunk.commit_all();
    }
    clicks(&recorded)
}

#[test]
fn when_a_voice_is_asked_to_be_held_back_by_far_more_than_the_line_it_started_with_it_is_held_back_by_that_much(
) {
    // 1.5 s is asked for after the line was made, so it has to be made longer on the way
    let positions = lone_click_recorded_at(&[(0, 1500.0)], 5, 1700);

    assert_eq!(positions, vec![(5 + 1500) * FRAMES_PER_MS]);
}

#[test]
fn when_a_voice_held_back_a_little_is_asked_for_two_seconds_in_the_middle_of_the_sound_it_comes_out_that_much_later(
) {
    let positions = lone_click_recorded_at(&[(0, 20.0), (300, 2000.0)], 305, 2400);

    assert_eq!(positions, vec![(305 + 2000) * FRAMES_PER_MS]);
}

#[test]
fn when_a_voice_is_asked_for_two_seconds_while_it_holds_a_sound_that_sound_comes_out_that_much_later(
) {
    let positions = lone_click_recorded_at(&[(0, 20.0), (300, 2000.0)], 295, 2400);

    assert_eq!(positions, vec![(295 + 2000) * FRAMES_PER_MS]);
}

/// What lining up costs the output callback, measured:
/// `cargo test --release --lib lining_up_cost -- --ignored --nocapture`.
/// It runs the callback of the chain with three voices and the recording taps, one
/// millisecond of audio at a time, once as played and once lined up, and prints the time one
/// callback takes (the packets of the three voices are received inside the loop, outside the
/// timed span).
#[test]
#[ignore = "a measurement"]
fn lining_up_cost() {
    use std::time::{Duration, Instant};

    const CALLS: usize = 200_000;
    for line_up in [false, true] {
        let mix = PeerMix::new(9, RATE, FRAME, Arc::new(AtomicU64::new(0)));
        let players = [
            player(&mix, 1, 0.2, 42),
            player(&mix, 2, 0.3, 63),
            player(&mix, 3, 0.4, 20),
        ];
        if line_up {
            for (player, ms) in players.iter().zip([21.0, 0.0, 43.0]) {
                player.gain.set_align_delay_ms(ms);
            }
            mix.alignment().set_on(true);
        }
        let (b_tap, mut b_consumer) = RecordingTap::for_wiring_tests();
        let (c_tap, mut c_consumer) = RecordingTap::for_wiring_tests();
        let mut source = playout_source(
            mix.clone(),
            Arc::new(AtomicU32::new(100)),
            Arc::new(AtomicU32::new(0)),
            LocalMonitor::new(FRAME),
            limiter(),
            Some((b_tap, c_tap)),
            None,
        );
        let mut out = vec![0.0f32; mix.frame_samples()];
        let noise: Vec<f32> = (0..FRAME as usize * 2)
            .map(|i| (i as f32 * 0.05).sin() * 0.3)
            .collect();
        let packet = pcm(&noise);
        let mut worst = Duration::ZERO;
        let mut total = Duration::ZERO;
        for call in 0..CALLS {
            for player in &players {
                player.receive.receive(call as u32, &packet);
            }
            let t0 = Instant::now();
            let _ = source(&mut out);
            let spent = t0.elapsed();
            worst = worst.max(spent);
            total += spent;
            for consumer in [&mut c_consumer, &mut b_consumer] {
                let queued = consumer.slots();
                if let Ok(chunk) = consumer.read_chunk(queued) {
                    chunk.commit_all();
                }
            }
        }
        println!(
            "lined up={line_up}: {CALLS} callbacks of 1 ms, mean {:?}, worst {:?}",
            total / CALLS as u32,
            worst
        );
    }
}

fn click_recorded(own_voice: bool, off_and_on: bool) -> Vec<usize> {
    let mix = PeerMix::new(9, RATE, FRAME, Arc::new(AtomicU64::new(0)));
    let player = player(&mix, 1, 0.5, 5);
    let monitor = LocalMonitor::new(FRAME);
    let mut tap = monitor.tap();
    monitor.set_enabled(own_voice);
    let alignment = mix.alignment();
    if own_voice {
        alignment.set_own_delay_ms(100.0);
    } else {
        player.gain.set_align_delay_ms(100.0);
    }
    alignment.set_on(true);
    let (b_tap, _b_consumer) = RecordingTap::for_wiring_tests();
    let (c_tap, mut c_consumer) = RecordingTap::for_wiring_tests();
    let mut source = playout_source(
        mix.clone(),
        Arc::new(AtomicU32::new(100)),
        Arc::new(AtomicU32::new(0)),
        monitor,
        limiter(),
        Some((b_tap, c_tap)),
        None,
    );
    let mut out = vec![0.0f32; mix.frame_samples()];
    let mut recorded = Vec::new();
    for ms in 0..200 {
        if off_and_on && ms == 20 {
            alignment.set_on(false);
        }
        if off_and_on && ms == 40 {
            alignment.set_on(true);
        }
        let mut frame = vec![0.0f32; FRAME as usize * 2];
        let mut own = [0.0f32; FRAME as usize];
        if ms == player.arrives_ms {
            if own_voice {
                own[0] = player.click;
            } else {
                frame[0] = player.click;
                frame[1] = player.click;
            }
        }
        tap.push(&own);
        assert!(player.receive.receive(ms as u32, &pcm(&frame)));
        source(&mut out);
        let queued = c_consumer.slots();
        let chunk = c_consumer
            .read_chunk(queued)
            .expect("what the tap was given");
        let (first, second) = chunk.as_slices();
        recorded.extend(first.iter().step_by(2));
        recorded.extend(second.iter().step_by(2));
        chunk.commit_all();
    }
    clicks(&recorded)
}

#[test]
fn when_lining_up_is_turned_off_and_on_again_no_old_sound_of_a_voice_comes_out_of_the_delay() {
    assert_eq!(
        click_recorded(false, false).len(),
        1,
        "left on, the click comes out of the delay"
    );
    assert_eq!(click_recorded(false, true), Vec::<usize>::new());
}

#[test]
fn when_lining_up_is_turned_off_and_on_again_no_old_sound_of_this_apps_voice_comes_out_of_the_delay(
) {
    assert_eq!(
        click_recorded(true, false).len(),
        1,
        "left on, the click comes out of the delay"
    );
    assert_eq!(click_recorded(true, true), Vec::<usize>::new());
}
