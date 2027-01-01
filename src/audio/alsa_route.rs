use std::sync::Mutex;

#[cfg(target_os = "linux")]
use cpal::traits::DeviceTrait;
use serde::Serialize;

use super::device::AudioDeviceId;
use super::open::DeviceSide;

const LONG_PERIOD_US: u64 = 5_000;

pub(crate) fn period_taken(range: Option<(u32, u32)>, requested: u32) -> u32 {
    range.map_or(requested, |(min, max)| requested.clamp(min, max))
}

pub(crate) fn direct_is_shorter(
    chosen: Option<(u32, u32)>,
    chosen_frames: u32,
    direct: Option<(u32, u32)>,
    direct_frames: u32,
) -> bool {
    if chosen.is_none() || direct.is_none() {
        return false;
    }
    let chosen_period = period_taken(chosen, chosen_frames);
    chosen_period > chosen_frames && period_taken(direct, direct_frames) < chosen_period
}

pub(crate) fn open_period(
    device: &cpal::Device,
    input: bool,
    channels: u16,
    sample_rate: u32,
    format: cpal::SampleFormat,
    requested: u32,
) -> u32 {
    let range = period_range(device, input, channels, sample_rate, format);
    let period = period_taken(range, requested);
    if period != requested {
        tracing::info!(
            "The {} device does not take a period of {} frames, so it opens with {}",
            if input { "input" } else { "output" },
            requested,
            period
        );
    }
    period
}

#[cfg(target_os = "linux")]
pub(crate) fn period_range(
    device: &cpal::Device,
    input: bool,
    channels: u16,
    sample_rate: u32,
    format: cpal::SampleFormat,
) -> Option<(u32, u32)> {
    let pcm = alsa::PCM::new(device.id().ok()?.id(), direction(input), true).ok()?;
    let params = alsa::pcm::HwParams::any(&pcm).ok()?;
    params.set_access(alsa::pcm::Access::RWInterleaved).ok()?;
    params.set_format(alsa_format(format)?).ok()?;
    params.set_rate(sample_rate, alsa::ValueOr::Nearest).ok()?;
    params.set_channels(u32::from(channels)).ok()?;
    bounds_with_two_periods_in_the_buffer(&params)
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn period_range(
    _: &cpal::Device,
    _: bool,
    _: u16,
    _: u32,
    _: cpal::SampleFormat,
) -> Option<(u32, u32)> {
    None
}

#[cfg(target_os = "linux")]
fn direction(input: bool) -> alsa::Direction {
    if input {
        alsa::Direction::Capture
    } else {
        alsa::Direction::Playback
    }
}

#[cfg(target_os = "linux")]
fn bounds_with_two_periods_in_the_buffer(params: &alsa::pcm::HwParams<'_>) -> Option<(u32, u32)> {
    let min = params.get_period_size_min().ok()?.max(1);
    let max = params.get_period_size_max().ok()?;
    let max = match params.get_buffer_size_max() {
        Ok(buffer) if buffer > 0 => max.min(buffer / 2),
        _ => max,
    };
    if max < min {
        return None;
    }
    Some((
        u32::try_from(min).ok()?,
        u32::try_from(max).unwrap_or(u32::MAX),
    ))
}

#[cfg(target_os = "linux")]
fn alsa_format(format: cpal::SampleFormat) -> Option<alsa::pcm::Format> {
    use alsa::pcm::Format;
    match format {
        cpal::SampleFormat::F32 => Some(Format::float()),
        cpal::SampleFormat::I32 => Some(Format::s32()),
        cpal::SampleFormat::I24 => Some(Format::s24()),
        cpal::SampleFormat::I16 => Some(Format::s16()),
        _ => None,
    }
}

#[cfg(target_os = "linux")]
fn hardware_of(name: &str, input: bool) -> Option<(i32, u32)> {
    let pcm = alsa::PCM::new(name, direction(input), true).ok()?;
    let info = pcm.info().ok()?;
    let card = info.get_card();
    (card >= 0).then(|| (card, info.get_device()))
}

#[cfg(target_os = "linux")]
pub(crate) fn direct_route(id: &AudioDeviceId, input: bool) -> Option<AudioDeviceId> {
    let name = id.0.strip_prefix("alsa:")?;
    if name.starts_with("hw:") || name.starts_with("plughw:") {
        return None;
    }
    let (card, device) = hardware_of(name, input)?;
    Some(AudioDeviceId(format!(
        "alsa:plughw:CARD={card},DEV={device}"
    )))
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn direct_route(_: &AudioDeviceId, _: bool) -> Option<AudioDeviceId> {
    None
}

#[cfg(target_os = "linux")]
fn other_cards_taking(
    id: &AudioDeviceId,
    input: bool,
    sample_rate: u32,
    frames: u32,
) -> Vec<String> {
    let own_card =
        id.0.strip_prefix("alsa:")
            .and_then(|name| hardware_of(name, input))
            .map(|(card, _)| card);
    let mut names: Vec<String> = Vec::new();
    for card in alsa::card::Iter::new().filter_map(Result::ok) {
        let index = card.get_index();
        if Some(index) == own_card {
            continue;
        }
        let Ok(ctl) = alsa::Ctl::new(&format!("hw:{index}"), false) else {
            continue;
        };
        for device in alsa::ctl::DeviceIter::new(&ctl) {
            let Ok(info) = ctl.pcm_info(device as u32, 0, direction(input)) else {
                continue;
            };
            let name = match (card.get_name(), info.get_name()) {
                (Ok(card), Ok(device)) => format!("{card}, {device}"),
                (Ok(card), Err(_)) => card,
                (Err(_), _) => continue,
            };
            let address = format!("hw:{index},{device}");
            if hardware_takes(&address, input, sample_rate, frames) && !names.contains(&name) {
                names.push(name);
            }
        }
    }
    names
}

#[cfg(target_os = "linux")]
fn hardware_takes(name: &str, input: bool, sample_rate: u32, frames: u32) -> bool {
    let range = || {
        let pcm = alsa::PCM::new(name, direction(input), true).ok()?;
        let params = alsa::pcm::HwParams::any(&pcm).ok()?;
        params.set_rate(sample_rate, alsa::ValueOr::Nearest).ok()?;
        bounds_with_two_periods_in_the_buffer(&params)
    };
    range().is_some_and(|range| period_taken(Some(range), frames) == frames)
}

#[cfg(not(target_os = "linux"))]
fn other_cards_taking(_: &AudioDeviceId, _: bool, _: u32, _: u32) -> Vec<String> {
    Vec::new()
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct LongPeriod {
    pub side: DeviceSide,
    pub delay_ms: f32,
    pub alternatives: Vec<String>,
}

static LONG_PERIODS: Mutex<[Option<(u64, LongPeriod)>; 2]> = Mutex::new([None, None]);

pub(crate) struct NotedLongPeriod {
    side: DeviceSide,
    note: u64,
}

impl Drop for NotedLongPeriod {
    fn drop(&mut self) {
        let mut long = LONG_PERIODS.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut long[slot(self.side)];
        if slot.as_ref().is_some_and(|(note, _)| *note == self.note) {
            *slot = None;
        }
    }
}

fn slot(side: DeviceSide) -> usize {
    match side {
        DeviceSide::Input => 0,
        DeviceSide::Output => 1,
    }
}

pub(crate) fn note_long_period(
    side: DeviceSide,
    note: u64,
    id: &AudioDeviceId,
    sample_rate: u32,
    frames: u32,
    period: u32,
) -> Option<NotedLongPeriod> {
    let period_us = u64::from(period) * 1_000_000 / u64::from(sample_rate.max(1));
    if period <= frames || period_us <= LONG_PERIOD_US {
        return None;
    }
    let told = LongPeriod {
        side,
        delay_ms: period_us as f32 / 1000.0,
        alternatives: other_cards_taking(id, side == DeviceSide::Input, sample_rate, frames),
    };
    let mut long = LONG_PERIODS.lock().unwrap_or_else(|e| e.into_inner());
    let slot = &mut long[slot(side)];
    if slot.as_ref().is_none_or(|(current, _)| *current < note) {
        *slot = Some((note, told));
    }
    Some(NotedLongPeriod { side, note })
}

pub fn long_periods() -> Vec<LongPeriod> {
    let long = LONG_PERIODS.lock().unwrap_or_else(|e| e.into_inner());
    long.iter()
        .flatten()
        .map(|(_, period)| period.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIXED_AT_1024: Option<(u32, u32)> = Some((1024, 1024));
    const ANY_PERIOD: Option<(u32, u32)> = Some((16, 8192));

    #[test]
    fn when_the_chosen_way_runs_at_one_long_period_the_card_opens_directly() {
        for frames in [64, 128, 256] {
            assert!(
                direct_is_shorter(FIXED_AT_1024, frames, ANY_PERIOD, frames),
                "{frames} frames"
            );
        }
    }

    #[test]
    fn when_the_chosen_way_takes_the_buffer_size_it_is_opened_as_before() {
        for frames in [64, 128, 256] {
            assert!(!direct_is_shorter(ANY_PERIOD, frames, ANY_PERIOD, frames));
            assert_eq!(period_taken(ANY_PERIOD, frames), frames);
        }
    }

    #[test]
    fn when_the_card_cannot_be_opened_directly_the_chosen_way_is_kept_at_its_period() {
        assert!(!direct_is_shorter(FIXED_AT_1024, 64, None, 64));
        assert_eq!(period_taken(FIXED_AT_1024, 64), 1024);
    }

    #[test]
    fn when_the_chosen_way_does_not_say_its_periods_it_is_kept() {
        assert!(!direct_is_shorter(None, 64, ANY_PERIOD, 64));
    }

    #[test]
    fn when_the_card_gets_no_shorter_period_than_the_chosen_way_it_is_not_taken() {
        assert!(!direct_is_shorter(FIXED_AT_1024, 64, FIXED_AT_1024, 64));
    }

    #[test]
    fn when_the_card_directly_needs_a_larger_floor_it_still_counts_as_shorter() {
        assert!(direct_is_shorter(FIXED_AT_1024, 64, ANY_PERIOD, 96));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn when_the_device_is_already_opened_directly_there_is_no_other_route() {
        for id in ["alsa:hw:CARD=0,DEV=0", "alsa:plughw:CARD=Audio,DEV=0"] {
            assert_eq!(direct_route(&AudioDeviceId(id.into()), false), None);
        }
    }

    #[test]
    fn when_a_side_runs_at_a_long_period_it_is_told_until_its_stream_is_closed() {
        let id = AudioDeviceId("alsa:hw:CARD=99,DEV=0".into());
        assert!(note_long_period(DeviceSide::Input, 1, &id, 48_000, 64, 128).is_none());
        assert!(note_long_period(DeviceSide::Input, 2, &id, 48_000, 1024, 1024).is_none());

        let noted = note_long_period(DeviceSide::Input, 3, &id, 48_000, 64, 1024);

        let told = long_periods()
            .into_iter()
            .find(|period| period.side == DeviceSide::Input)
            .expect("the long period is told");
        assert_eq!(told.delay_ms.round(), 21.0);
        drop(noted);
        assert!(long_periods()
            .iter()
            .all(|period| period.side != DeviceSide::Input));
    }
}
