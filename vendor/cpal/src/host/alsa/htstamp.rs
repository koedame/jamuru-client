use std::ffi::c_void;

#[cfg(target_endian = "big")]
compile_error!("the ALSA timestamp reader assumes a little-endian target");

const _: () = assert!(std::mem::size_of::<alsa::pcm::Status>() >= 152);

const UNWRITTEN: u32 = u32::MAX;

#[repr(C, align(8))]
struct Slot([u32; 4]);

type Getter = unsafe extern "C" fn(*const c_void, *mut Slot);

extern "C" {
    fn snd_pcm_status_get_htstamp(status: *const c_void, stamp: *mut Slot);
    fn snd_pcm_status_get_trigger_htstamp(status: *const c_void, stamp: *mut Slot);
    fn snd_pcm_status_get_audio_htstamp(status: *const c_void, stamp: *mut Slot);
}

pub(super) fn htstamp(status: &alsa::pcm::Status) -> i64 {
    read(status, snd_pcm_status_get_htstamp)
}

pub(super) fn trigger_htstamp(status: &alsa::pcm::Status) -> i64 {
    read(status, snd_pcm_status_get_trigger_htstamp)
}

pub(super) fn audio_htstamp(status: &alsa::pcm::Status) -> i64 {
    read(status, snd_pcm_status_get_audio_htstamp)
}

fn read(status: &alsa::pcm::Status, get: Getter) -> i64 {
    let mut slot = Slot([UNWRITTEN; 4]);
    unsafe { get(std::ptr::from_ref(status).cast(), &mut slot) };
    nanos(slot.0)
}

fn nanos([first, second, third, _]: [u32; 4]) -> i64 {
    let (seconds, nanoseconds) = if third == UNWRITTEN {
        (i64::from(first as i32), second)
    } else {
        ((u64::from(second) << 32 | u64::from(first)) as i64, third)
    };
    seconds * 1_000_000_000 + i64::from(nanoseconds)
}
