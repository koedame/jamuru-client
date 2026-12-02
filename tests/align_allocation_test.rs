//! Lining up the voices on the output callback allocates nothing, also on the callback that
//! takes over a longer delay line (the one that was made for a longer delay off the callback).

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use jamjam::audio::{AlignedMix, CodecType, PeerGain, PeerMeter, PeerMix, ReceivePath};

struct Counting;

thread_local! {
    static COUNTING: Cell<bool> = const { Cell::new(false) };
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    COUNTING.with(|on| {
        if on.get() {
            ALLOCATIONS.with(|n| n.set(n.get() + 1));
        }
    });
}

// SAFETY: every call is passed straight to the system allocator
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc_zeroed(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // A free on the callback counts as well: the line it leaves is freed by whoever asks
        count();
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

const RATE: u32 = 48_000;
const FRAME: usize = 64;

fn payload(seed: f32) -> Vec<u8> {
    let samples: Vec<f32> = (0..FRAME * 2)
        .map(|i| (i as f32 * 0.01 + seed).sin() * 0.3)
        .collect();
    let mut bytes = Vec::new();
    jamjam::audio::encode_packed(&samples, 2, &mut bytes);
    bytes
}

#[test]
fn when_the_voices_are_lined_up_and_longer_delays_are_asked_for_the_callback_allocates_and_frees_nothing(
) {
    let mix = PeerMix::new(16, RATE, FRAME as u32, Arc::new(AtomicU64::new(0)));
    let mut paths = Vec::new();
    let mut gains = Vec::new();
    let mut voices = Vec::new();
    for _ in 0..15 {
        let path = ReceivePath::new(CodecType::Pcm, RATE, FRAME as u32, 2).unwrap();
        let gain = Arc::new(PeerGain::default());
        voices.push(
            mix.add(path.clone(), gain.clone(), Arc::new(PeerMeter::default()))
                .unwrap(),
        );
        paths.push(path);
        gains.push(gain);
    }
    let packet = payload(0.3);
    let mut out = vec![0.0f32; FRAME * 2];
    let mut dry = vec![0.0f32; FRAME * 2];
    let mut aligned_dry = vec![0.0f32; FRAME * 2];
    let mut aligned_heard = vec![0.0f32; FRAME * 2];
    let mut seq = 0u32;
    let mut callback = |paths: &[ReceivePath]| -> u64 {
        for path in paths {
            path.receive(seq, &packet);
        }
        seq += 1;
        ALLOCATIONS.with(|n| n.set(0));
        COUNTING.with(|on| on.set(true));
        mix.mix_into_aligned(
            &mut out,
            100,
            Some(&mut dry),
            Some(AlignedMix {
                dry: &mut aligned_dry,
                heard: &mut aligned_heard,
            }),
        );
        COUNTING.with(|on| on.set(false));
        ALLOCATIONS.with(|n| n.get())
    };

    let mut counted = 0;
    for _ in 0..500 {
        counted += callback(&paths);
    }
    // Asked for, off the callback: some stay short, some need the longest line
    for (i, gain) in gains.iter().enumerate() {
        gain.set_align_delay_ms(if i % 3 == 0 {
            2000.0
        } else {
            20.0 + 5.0 * i as f64
        });
    }
    for _ in 0..2_000 {
        counted += callback(&paths);
    }
    // And asked again, before the line left behind could be freed
    for gain in &gains {
        gain.set_align_delay_ms(150.0);
        gain.set_align_delay_ms(1000.0);
    }
    for _ in 0..2_000 {
        counted += callback(&paths);
    }

    assert_eq!(counted, 0, "allocations and frees on the callback");
}
