//! Audio device enumeration and management

use std::sync::LazyLock;

use cpal::traits::{DeviceTrait, HostTrait};
use serde::{Deserialize, Serialize};

use super::error::AudioError;

pub fn host() -> &'static cpal::Host {
    static KEPT: LazyLock<cpal::Host> = LazyLock::new(cpal::Host::default);
    &KEPT
}

/// Unique identifier for an audio device
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AudioDeviceId(pub String);

/// Identifier that survives restarts and reconnections: cpal's `DeviceId`
/// in its persistable form (for example `alsa:hw:0,0`).
///
/// Not the display name: on ALSA several devices share one name, so the name
/// cannot pick a device.
pub(crate) fn stable_device_id(device: &cpal::Device) -> Option<String> {
    device.id().ok().map(|id| id.to_string())
}

/// Name to show the user for a device
pub(crate) fn display_name(device: &cpal::Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

/// Information about an audio device. Serialized as the app's settings send it
/// to the screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioDevice {
    /// Device identifier
    pub id: AudioDeviceId,
    /// Display name
    pub name: String,
    /// Supported sample rates (Hz)
    pub supported_sample_rates: Vec<u32>,
    /// Channel counts the device offers in this direction. Empty when the
    /// device reports none (unknown, not zero).
    pub supported_channels: Vec<u16>,
    /// Whether this is the default device
    pub is_default: bool,
    /// ASIO support (Windows only)
    pub is_asio: bool,
    /// Whether the device is a Bluetooth one (see [`is_bluetooth`])
    pub is_bluetooth: bool,
}

/// List available input (capture) devices
///
/// Returns all available audio input devices on the system.
///
/// # Errors
/// Returns `AudioError::DeviceOpenFailed` if device enumeration fails.
pub fn list_input_devices() -> Result<Vec<AudioDevice>, AudioError> {
    super::fault::point(super::fault::Call::ListInputs);
    let host = host();
    let default_device = host.default_input_device();
    let default_id = default_device.as_ref().and_then(stable_device_id);

    let devices = host.input_devices().map_err(|e| {
        AudioError::DeviceOpenFailed(format!("Failed to enumerate input devices: {}", e))
    })?;

    let mut result: Vec<AudioDevice> = devices
        .filter_map(|device| {
            let id = stable_device_id(&device)?;
            let name = display_name(&device)?;
            let is_default = default_id.as_ref() == Some(&id);
            let (sample_rates, channels) =
                capabilities(device.supported_input_configs().into_iter().flatten());
            Some(AudioDevice {
                id: AudioDeviceId(id),
                is_bluetooth: is_bluetooth(&device, &name),
                name,
                supported_sample_rates: sample_rates,
                supported_channels: channels,
                is_default,
                is_asio: is_asio_device(&device),
            })
        })
        .collect();
    result.extend(asio_pseudo_devices());

    Ok(result)
}

/// List available output (playback) devices
///
/// Returns all available audio output devices on the system.
///
/// # Errors
/// Returns `AudioError::DeviceOpenFailed` if device enumeration fails.
pub fn list_output_devices() -> Result<Vec<AudioDevice>, AudioError> {
    super::fault::point(super::fault::Call::ListOutputs);
    let host = host();
    let default_device = host.default_output_device();
    let default_id = default_device.as_ref().and_then(stable_device_id);

    let devices = host.output_devices().map_err(|e| {
        AudioError::DeviceOpenFailed(format!("Failed to enumerate output devices: {}", e))
    })?;

    let mut result: Vec<AudioDevice> = devices
        .filter_map(|device| {
            let id = stable_device_id(&device)?;
            let name = display_name(&device)?;
            let is_default = default_id.as_ref() == Some(&id);
            let (sample_rates, channels) =
                capabilities(device.supported_output_configs().into_iter().flatten());
            Some(AudioDevice {
                id: AudioDeviceId(id),
                is_bluetooth: is_bluetooth(&device, &name),
                name,
                supported_sample_rates: sample_rates,
                supported_channels: channels,
                is_default,
                is_asio: is_asio_device(&device),
            })
        })
        .collect();
    result.extend(asio_pseudo_devices());

    Ok(result)
}

/// Finds the input device streaming actually uses: the one matching
/// `device_id`, or the OS default when `device_id` is `None`. The
/// diagnostics tab resolves through this same function so it can't report on
/// a device other than the one streaming would open.
pub fn resolve_input_device(device_id: Option<&AudioDeviceId>) -> Result<cpal::Device, AudioError> {
    let host = host();
    match device_id {
        Some(id) => host
            .input_devices()
            .map_err(|e| AudioError::DeviceOpenFailed(e.to_string()))?
            .find(|d| stable_device_id(d).as_ref() == Some(&id.0))
            .ok_or_else(|| AudioError::DeviceNotFound(id.0.clone())),
        None => host
            .default_input_device()
            .ok_or_else(|| AudioError::DeviceNotFound("No default input device".into())),
    }
}

/// Finds the output device streaming actually uses. Same reasoning as
/// `resolve_input_device`.
pub fn resolve_output_device(
    device_id: Option<&AudioDeviceId>,
) -> Result<cpal::Device, AudioError> {
    let host = host();
    match device_id {
        Some(id) => host
            .output_devices()
            .map_err(|e| AudioError::DeviceOpenFailed(e.to_string()))?
            .find(|d| stable_device_id(d).as_ref() == Some(&id.0))
            .ok_or_else(|| AudioError::DeviceNotFound(id.0.clone())),
        None => host
            .default_output_device()
            .ok_or_else(|| AudioError::DeviceNotFound("No default output device".into())),
    }
}

/// What the id of an ASIO driver starts with, which tells it from a `cpal` device's. `cpal`
/// never opens ASIO devices here (see `audio::asio`), so this prefix is the only way one is
/// reachable at all.
pub(crate) const ASIO_ID_PREFIX: &str = "asio:";

/// Whether `id` names an ASIO driver rather than a `cpal` device.
pub fn is_asio_id(id: &AudioDeviceId) -> bool {
    id.0.starts_with(ASIO_ID_PREFIX)
}

/// The driver name inside an ASIO [`AudioDeviceId`], or `None` if `id` is not one.
pub fn driver_name_of(id: &AudioDeviceId) -> Option<&str> {
    id.0.strip_prefix(ASIO_ID_PREFIX)
}

/// The ASIO driver `input` and `output` should open as one session, if they name the same one:
/// ASIO has one channel set per direction under a single driver, so an input and output that
/// agree on the driver both mean that driver, opened once, rather than two independent streams
/// (see `audio::asio`). `None` when either is unset, they differ, or neither names an ASIO
/// driver at all.
pub fn shared_asio_driver(
    input: Option<&AudioDeviceId>,
    output: Option<&AudioDeviceId>,
) -> Option<String> {
    let (input, output) = (input?, output?);
    if input != output {
        return None;
    }
    driver_name_of(input).map(str::to_string)
}

/// Why what was typed names no single device
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ChooseDeviceError {
    #[error("no device has the id or the name {0:?}")]
    NotFound(String),
    #[error("{wanted:?} is the name of {} devices; choose one by its id: {}", ids.len(), ids.join(", "))]
    Ambiguous { wanted: String, ids: Vec<String> },
}

/// The device whose id is `id`, among the devices on offer.
pub fn find_device<'a>(devices: &'a [AudioDevice], id: &str) -> Option<&'a AudioDevice> {
    devices.iter().find(|device| device.id.0 == id)
}

/// The device in use: the chosen one, or the system default when none is
/// chosen. `None` when neither is on offer (unplugged, or no devices).
pub fn device_in_use<'a>(
    devices: &'a [AudioDevice],
    chosen: Option<&str>,
) -> Option<&'a AudioDevice> {
    match chosen {
        Some(id) => find_device(devices, id),
        None => devices.iter().find(|device| device.is_default),
    }
}

/// The device a person means by `wanted`, which is an id or a display name.
///
/// An id is what the settings save and what [`resolve_input_device`] opens, so
/// it wins over a name that happens to be spelt the same. A name picks a device
/// only when exactly one has it: on ALSA several devices share one name, and
/// guessing among them would open another device than the one meant.
pub fn choose_device<'a>(
    devices: &'a [AudioDevice],
    wanted: &str,
) -> Result<&'a AudioDevice, ChooseDeviceError> {
    if let Some(device) = find_device(devices, wanted) {
        return Ok(device);
    }
    let mut named = devices.iter().filter(|device| device.name == wanted);
    match (named.next(), named.next()) {
        (Some(device), None) => Ok(device),
        (None, _) => Err(ChooseDeviceError::NotFound(wanted.to_string())),
        (Some(first), Some(second)) => Err(ChooseDeviceError::Ambiguous {
            wanted: wanted.to_string(),
            ids: [first, second]
                .into_iter()
                .chain(named)
                .map(|device| device.id.0.clone())
                .collect(),
        }),
    }
}

/// Channel counts `device` offers for input (`input`) or output at
/// `sample_rate`. Empty when the device cannot say.
pub(crate) fn offered_channel_counts(
    device: &cpal::Device,
    input: bool,
    sample_rate: u32,
) -> Vec<u16> {
    let mut counts = Vec::new();
    let mut note = |config: cpal::SupportedStreamConfigRange| {
        if config.min_sample_rate() <= sample_rate && sample_rate <= config.max_sample_rate() {
            counts.push(config.channels());
        }
    };
    if input {
        device
            .supported_input_configs()
            .into_iter()
            .flatten()
            .for_each(&mut note);
    } else {
        device
            .supported_output_configs()
            .into_iter()
            .flatten()
            .for_each(&mut note);
    }
    counts
}

/// The sample format to open `device` with at `channels` channels and
/// `sample_rate` Hz. `f32` when the device does not say what it offers.
pub(crate) fn open_sample_format(
    device: &cpal::Device,
    input: bool,
    channels: u16,
    sample_rate: u32,
) -> cpal::SampleFormat {
    let chosen = if input {
        super::sample_format::format_to_open(
            device.supported_input_configs().into_iter().flatten(),
            channels,
            sample_rate,
        )
    } else {
        super::sample_format::format_to_open(
            device.supported_output_configs().into_iter().flatten(),
            channels,
            sample_rate,
        )
    };
    chosen.unwrap_or(cpal::SampleFormat::F32)
}

/// The period, in frames, to open `device` with when `requested` frames are
/// wanted, at `channels` channels, `sample_rate` Hz and `format`.
///
/// Only Linux moves it: ALSA's `dmix` and `dsnoop` (the system default on a
/// Linux without PipeWire or PulseAudio) run at the one period they were set up
/// with, and `cpal` refuses to open them at any other. Elsewhere the system
/// takes a request it cannot meet as it is.
pub(crate) fn open_period(
    device: &cpal::Device,
    input: bool,
    channels: u16,
    sample_rate: u32,
    format: cpal::SampleFormat,
    requested: u32,
) -> u32 {
    let period = match period_range(device, input, channels, sample_rate, format) {
        Some((min, max)) => requested.clamp(min, max),
        None => requested,
    };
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

/// The periods `device` takes at this rate, channel count and format, asked of
/// ALSA itself: the ranges `cpal` lists cover every rate the device converts to,
/// so behind the `plug` in front of `dmix` they start at its fixed period
/// counted at 4 kHz. The bounds are the ones `cpal` checks a stream against when
/// it opens it, which includes room for two periods in the buffer.
#[cfg(target_os = "linux")]
fn period_range(
    device: &cpal::Device,
    input: bool,
    channels: u16,
    sample_rate: u32,
    format: cpal::SampleFormat,
) -> Option<(u32, u32)> {
    let direction = if input {
        alsa::Direction::Capture
    } else {
        alsa::Direction::Playback
    };
    let pcm = alsa::PCM::new(device.id().ok()?.id(), direction, true).ok()?;
    let params = alsa::pcm::HwParams::any(&pcm).ok()?;
    params.set_access(alsa::pcm::Access::RWInterleaved).ok()?;
    params.set_format(alsa_format(format)?).ok()?;
    params.set_rate(sample_rate, alsa::ValueOr::Nearest).ok()?;
    params.set_channels(u32::from(channels)).ok()?;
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

/// The formats `sample_format::format_to_open` picks from, in the byte order of
/// the machine.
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

#[cfg(not(target_os = "linux"))]
fn period_range(
    _: &cpal::Device,
    _: bool,
    _: u16,
    _: u32,
    _: cpal::SampleFormat,
) -> Option<(u32, u32)> {
    None
}

/// The sample rate to open `input` devices at: `wanted` when the device offers
/// it with at least `needed` channels, otherwise the offered rate nearest to
/// it (the higher one when two are equally near). A device that does not say
/// what it offers gets `wanted` and is left to refuse.
///
/// Windows opens a capture stream in shared mode only in the format the
/// system's sound settings give the device, which cheap interfaces often set
/// to 44100 Hz, so the session's rate is not always one the device opens at.
pub(crate) fn input_open_rate(device: &cpal::Device, wanted: u32, needed: usize) -> u32 {
    rate_to_open(
        device.supported_input_configs().into_iter().flatten(),
        needed,
        wanted,
    )
}

/// The sample rate to open `output` devices at: the rate the device runs at
/// now where opening a stream at another rate would rewrite the device's own
/// clock, otherwise what [`input_open_rate`] picks for an input.
///
/// macOS sets the device's nominal rate to the stream's and waits for the
/// change. A Bluetooth headset in its call mode (AirPods while their
/// microphone is in use) is fixed at 24000 Hz or so, never confirms the
/// change, and the open fails after a second. The rate is also the device's
/// for every other program, so it is left alone.
pub(crate) fn output_open_rate(device: &cpal::Device, wanted: u32, needed: usize) -> u32 {
    let current = device
        .default_output_config()
        .ok()
        .map(|config| config.sample_rate());
    pick_output_rate(
        rate_to_open(
            device.supported_output_configs().into_iter().flatten(),
            needed,
            wanted,
        ),
        current,
        cfg!(target_os = "macos"),
    )
}

fn pick_output_rate(offered: u32, current: Option<u32>, rewrites_device_rate: bool) -> u32 {
    match current {
        Some(current) if rewrites_device_rate => current,
        _ => offered,
    }
}

fn rate_to_open(
    configs: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
    needed: usize,
    wanted: u32,
) -> u32 {
    let mut nearest: Option<u32> = None;
    for config in configs
        .into_iter()
        .filter(|config| config.channels() as usize >= needed)
    {
        let rate = wanted.clamp(config.min_sample_rate(), config.max_sample_rate());
        if rate == wanted {
            return wanted;
        }
        nearest = nearest
            .into_iter()
            .chain([rate])
            .min_by_key(|rate| (rate.abs_diff(wanted), u32::MAX - rate));
    }
    nearest.unwrap_or(wanted)
}

/// Sample rates and channel counts offered by `configs`, the stream
/// configurations of one direction of a device.
///
/// Only that direction: an interface with 2 inputs and 8 outputs must not
/// offer input channel 7. A device that reports nothing (one that is busy, or
/// whose driver cannot say) gets no channel counts - unknown, not stereo - so
/// a channel chosen earlier is not refused on a guess.
fn capabilities(
    configs: impl IntoIterator<Item = cpal::SupportedStreamConfigRange>,
) -> (Vec<u32>, Vec<u16>) {
    let mut sample_rates = Vec::new();
    let mut channels = Vec::new();

    for config in configs {
        // Add common sample rates that fall within the supported range
        for rate in &[44100u32, 48000, 96000, 192000] {
            if *rate >= config.min_sample_rate()
                && *rate <= config.max_sample_rate()
                && !sample_rates.contains(rate)
            {
                sample_rates.push(*rate);
            }
        }
        let ch = config.channels();
        if !channels.contains(&ch) {
            channels.push(ch);
        }
    }

    sample_rates.sort();
    channels.sort();

    // Provide defaults if nothing was detected
    if sample_rates.is_empty() {
        sample_rates = vec![44100, 48000];
    }

    (sample_rates, channels)
}

/// Whether `device` is a Bluetooth one, which adds tens of milliseconds of
/// its own and drops to a narrow-band call mode while its microphone is in
/// use, so it does not suit a session that is after the lowest latency and
/// the best quality.
///
/// `cpal` names the connection on Windows (WASAPI), PipeWire and Android, but
/// not on macOS, where it leaves AirPods as an unknown interface. There
/// CoreAudio is asked for the device's transport type; the device's name is
/// the last resort for a device whose transport cannot be read.
pub(crate) fn is_bluetooth(device: &cpal::Device, name: &str) -> bool {
    let interface = device
        .description()
        .map(|description| description.interface_type())
        .unwrap_or_default();
    #[cfg(target_os = "macos")]
    if let Ok(id) = device.id() {
        match super::transport::is_bluetooth(id.id()) {
            Some(bluetooth) => return bluetooth,
            None => tracing::warn!("{}", transport_unknown_warning(interface)),
        }
    }
    looks_bluetooth(interface, name)
}

/// The log line for a device whose transport type CoreAudio would not give.
///
/// It names neither the device's ID (a Bluetooth device's UID looks like its
/// address) nor its name (it may hold its owner's): the line is written while
/// the devices are being listed, before the log's redaction knows them, so
/// whatever it held would reach the file, and the report, as it is.
#[cfg(any(target_os = "macos", test))]
fn transport_unknown_warning(interface: cpal::InterfaceType) -> String {
    format!(
        "CoreAudio did not report the transport type of a device (cpal: {interface:?}); going by the device name"
    )
}

/// Whether a CoreAudio transport type (`kAudioDevicePropertyTransportType`,
/// a four-character code) is Bluetooth or Bluetooth LE.
#[cfg(any(target_os = "macos", test))]
pub(super) fn is_bluetooth_transport(transport: u32) -> bool {
    const BLUETOOTH: u32 = u32::from_be_bytes(*b"blue");
    const BLUETOOTH_LE: u32 = u32::from_be_bytes(*b"blea");
    transport == BLUETOOTH || transport == BLUETOOTH_LE
}

fn looks_bluetooth(interface: cpal::InterfaceType, name: &str) -> bool {
    match interface {
        cpal::InterfaceType::Bluetooth => true,
        cpal::InterfaceType::Unknown => {
            let name = name.to_lowercase();
            BLUETOOTH_NAME_MARKS.iter().any(|mark| name.contains(mark))
        }
        _ => false,
    }
}

/// Lower-case parts of the names Bluetooth audio devices go by when the
/// system does not say how they are connected (macOS when CoreAudio cannot be
/// read, and any host that reports an unknown interface).
const BLUETOOTH_NAME_MARKS: &[&str] = &["bluetooth", "airpods", "hands-free", "handsfree", "beats"];

/// Check if device is an ASIO device (Windows only)
#[cfg(target_os = "windows")]
fn is_asio_device(device: &cpal::Device) -> bool {
    display_name(device).is_some_and(|n| n.contains("ASIO"))
}

#[cfg(not(target_os = "windows"))]
fn is_asio_device(_device: &cpal::Device) -> bool {
    false
}

/// ASIO drivers, one [`AudioDevice`] each, usable as both an input and an
/// output device (see `asio::list_drivers`). `cpal` never sees these: on
/// Windows it only opens WASAPI, so this is the only place they are listed.
#[cfg(target_os = "windows")]
fn asio_pseudo_devices() -> Vec<AudioDevice> {
    super::asio::list_drivers()
}

#[cfg(not(target_os = "windows"))]
fn asio_pseudo_devices() -> Vec<AudioDevice> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Device enumeration must not panic, and whatever it returns must be
    /// usable: a device with an empty id cannot be selected later.
    ///
    /// The list itself may legitimately be empty (CI runners have no audio
    /// hardware), so its length is not asserted.
    #[test]
    fn test_listed_devices_are_selectable() {
        let inputs = list_input_devices().unwrap_or_default();
        let outputs = list_output_devices().unwrap_or_default();

        for device in inputs.iter().chain(outputs.iter()) {
            assert!(
                !device.id.0.is_empty(),
                "device {:?} has no id and could not be selected",
                device
            );
            assert!(
                !device.name.is_empty(),
                "device {:?} has no name to show the user",
                device
            );
        }
    }

    #[test]
    fn a_device_id_with_the_asio_prefix_is_recognized_as_one_and_the_driver_name_is_read_out() {
        let asio = AudioDeviceId(format!("{ASIO_ID_PREFIX}Focusrite USB ASIO"));

        assert!(is_asio_id(&asio));
        assert_eq!(driver_name_of(&asio), Some("Focusrite USB ASIO"));
        let wasapi = AudioDeviceId("wasapi:{gu-id}".to_string());
        assert!(!is_asio_id(&wasapi));
        assert_eq!(driver_name_of(&wasapi), None);
    }

    #[test]
    fn the_same_asio_driver_on_both_sides_is_the_shared_driver() {
        let asio = AudioDeviceId("asio:Focusrite USB ASIO".to_string());
        assert_eq!(
            shared_asio_driver(Some(&asio), Some(&asio)),
            Some("Focusrite USB ASIO".to_string())
        );
    }

    #[test]
    fn two_different_asio_drivers_are_not_a_shared_driver() {
        let a = AudioDeviceId("asio:Focusrite USB ASIO".to_string());
        let b = AudioDeviceId("asio:RME Fireface".to_string());
        assert_eq!(shared_asio_driver(Some(&a), Some(&b)), None);
    }

    #[test]
    fn a_non_asio_device_on_either_side_is_not_a_shared_driver() {
        let asio = AudioDeviceId("asio:Focusrite USB ASIO".to_string());
        let wasapi = AudioDeviceId("wasapi:{some-guid}".to_string());
        assert_eq!(shared_asio_driver(Some(&asio), Some(&wasapi)), None);
        assert_eq!(shared_asio_driver(Some(&wasapi), Some(&wasapi)), None);
    }

    #[test]
    fn with_no_device_on_either_side_there_is_no_shared_driver() {
        let asio = AudioDeviceId("asio:Focusrite USB ASIO".to_string());
        assert_eq!(shared_asio_driver(None, Some(&asio)), None);
        assert_eq!(shared_asio_driver(Some(&asio), None), None);
        assert_eq!(shared_asio_driver(None, None), None);
    }

    fn device(id: &str, name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            id: AudioDeviceId(id.to_string()),
            name: name.to_string(),
            supported_sample_rates: vec![48000],
            supported_channels: vec![2],
            is_default,
            is_asio: false,
            is_bluetooth: false,
        }
    }

    fn offered() -> Vec<AudioDevice> {
        vec![
            device("alsa:hw:0,0", "Built-in Audio", true),
            device("alsa:hw:1,0", "USB Interface", false),
            device("alsa:hw:2,0", "Twin", false),
            device("alsa:hw:3,0", "Twin", false),
        ]
    }

    #[test]
    fn when_an_id_is_given_that_device_is_chosen() {
        let devices = offered();

        let chosen = choose_device(&devices, "alsa:hw:1,0").unwrap();

        assert_eq!(chosen.name, "USB Interface");
    }

    #[test]
    fn when_a_name_is_given_that_only_one_device_has_that_device_is_chosen() {
        let devices = offered();

        let chosen = choose_device(&devices, "USB Interface").unwrap();

        assert_eq!(chosen.id.0, "alsa:hw:1,0");
    }

    #[test]
    fn when_a_name_is_given_that_several_devices_have_none_is_chosen_and_the_ids_are_named() {
        let devices = offered();

        let refused = choose_device(&devices, "Twin").unwrap_err();

        assert_eq!(
            refused,
            ChooseDeviceError::Ambiguous {
                wanted: "Twin".to_string(),
                ids: vec!["alsa:hw:2,0".to_string(), "alsa:hw:3,0".to_string()],
            }
        );
        let message = refused.to_string();
        assert!(message.contains("alsa:hw:2,0") && message.contains("alsa:hw:3,0"));
    }

    #[test]
    fn when_the_text_is_one_device_s_id_and_another_device_s_name_the_id_wins() {
        let mut devices = offered();
        devices.push(device("alsa:other", "alsa:hw:1,0", false));

        let chosen = choose_device(&devices, "alsa:hw:1,0").unwrap();

        assert_eq!(chosen.name, "USB Interface");
    }

    #[test]
    fn when_nothing_has_that_id_or_name_it_is_refused() {
        let devices = offered();

        assert_eq!(
            choose_device(&devices, "no-such-device").unwrap_err(),
            ChooseDeviceError::NotFound("no-such-device".to_string())
        );
    }

    #[test]
    fn when_no_device_is_chosen_the_default_is_in_use_and_a_chosen_one_that_is_gone_leaves_none() {
        let devices = offered();

        assert_eq!(
            device_in_use(&devices, None).map(|d| d.id.0.as_str()),
            Some("alsa:hw:0,0")
        );
        assert_eq!(
            device_in_use(&devices, Some("alsa:hw:1,0")).map(|d| d.name.as_str()),
            Some("USB Interface")
        );
        assert_eq!(device_in_use(&devices, Some("alsa:unplugged")), None);
    }

    /// The screen reads the device list as the app has always sent it: the id
    /// as a plain string beside the other fields.
    #[test]
    fn a_device_is_sent_to_the_screen_with_its_id_as_a_plain_string() {
        let sent = serde_json::to_value(device("alsa:hw:1,0", "USB Interface", false)).unwrap();

        assert_eq!(
            sent,
            serde_json::json!({
                "id": "alsa:hw:1,0",
                "name": "USB Interface",
                "supported_sample_rates": [48000],
                "supported_channels": [2],
                "is_default": false,
                "is_asio": false,
                "is_bluetooth": false,
            })
        );
    }

    fn config(channels: u16) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(
            channels,
            44100,
            48000,
            cpal::SupportedBufferSize::Unknown,
            cpal::SampleFormat::F32,
        )
    }

    #[test]
    fn a_direction_offers_the_channel_counts_of_its_own_configs() {
        let (_, channels) = capabilities([config(8), config(2), config(8)]);
        assert_eq!(channels, vec![2, 8]);
    }

    /// A device that cannot say what it offers must not look like a stereo
    /// one: the settings would then refuse a channel chosen on it earlier.
    #[test]
    fn a_device_that_reports_no_configs_has_unknown_channel_counts() {
        let (_, channels) = capabilities([]);
        assert!(channels.is_empty());
    }

    fn config_at(channels: u16, min: u32, max: u32) -> cpal::SupportedStreamConfigRange {
        cpal::SupportedStreamConfigRange::new(
            channels,
            min,
            max,
            cpal::SupportedBufferSize::Unknown,
            cpal::SampleFormat::F32,
        )
    }

    #[test]
    fn when_the_device_offers_the_wanted_rate_it_is_opened_at_that_rate() {
        assert_eq!(rate_to_open([config_at(2, 44100, 96000)], 2, 48000), 48000);
    }

    #[test]
    fn when_the_device_offers_only_44100_it_is_opened_at_44100() {
        assert_eq!(rate_to_open([config_at(2, 44100, 44100)], 2, 48000), 44100);
    }

    #[test]
    fn when_two_offered_rates_are_equally_near_the_higher_one_is_used() {
        let configs = [config_at(2, 44000, 44000), config_at(2, 52000, 52000)];
        assert_eq!(rate_to_open(configs, 2, 48000), 52000);
    }

    #[test]
    fn when_opening_would_rewrite_the_device_rate_the_output_opens_at_the_rate_it_runs_at() {
        assert_eq!(pick_output_rate(48000, Some(24000), true), 24000);
    }

    #[test]
    fn when_the_device_already_runs_at_the_wanted_rate_the_output_opens_at_it() {
        assert_eq!(pick_output_rate(48000, Some(48000), true), 48000);
    }

    #[test]
    fn when_opening_does_not_rewrite_the_device_rate_the_output_opens_at_an_offered_rate() {
        assert_eq!(pick_output_rate(48000, Some(44100), false), 48000);
    }

    #[test]
    fn when_the_device_does_not_say_its_rate_the_output_opens_at_an_offered_rate() {
        assert_eq!(pick_output_rate(44100, None, true), 44100);
    }

    #[test]
    fn a_rate_offered_only_with_too_few_channels_is_not_chosen() {
        let configs = [config_at(2, 48000, 48000), config_at(8, 44100, 44100)];
        assert_eq!(rate_to_open(configs, 6, 48000), 44100);
    }

    #[test]
    fn a_device_that_offers_nothing_is_asked_for_the_wanted_rate() {
        assert_eq!(rate_to_open([], 2, 48000), 48000);
    }

    #[test]
    fn when_the_system_says_the_device_is_bluetooth_it_is_bluetooth() {
        assert!(looks_bluetooth(
            cpal::InterfaceType::Bluetooth,
            "Headphones"
        ));
    }

    #[test]
    fn when_coreaudio_says_the_transport_is_bluetooth_or_bluetooth_le_it_is_bluetooth() {
        assert!(is_bluetooth_transport(0x626c_7565)); // 'blue'
        assert!(is_bluetooth_transport(0x626c_6561)); // 'blea'
    }

    #[test]
    fn when_coreaudio_says_the_transport_is_usb_built_in_or_virtual_it_is_not_bluetooth() {
        assert!(!is_bluetooth_transport(0x7573_6220)); // 'usb '
        assert!(!is_bluetooth_transport(0x626c_746e)); // 'bltn'
        assert!(!is_bluetooth_transport(0x7669_7274)); // 'virt'
        assert!(!is_bluetooth_transport(0));
    }

    #[test]
    fn when_coreaudio_does_not_report_the_transport_the_log_line_names_no_device() {
        let line = transport_unknown_warning(cpal::InterfaceType::Unknown);

        assert!(line.contains("Unknown"), "{line}");
        assert!(!line.contains("coreaudio:"), "{line}");
    }

    #[test]
    fn when_the_system_does_not_say_but_the_name_is_airpods_the_device_is_bluetooth() {
        assert!(looks_bluetooth(
            cpal::InterfaceType::Unknown,
            "Taro's AirPods Pro"
        ));
        assert!(looks_bluetooth(
            cpal::InterfaceType::Unknown,
            "Hands-Free AG Audio"
        ));
    }

    #[test]
    fn when_the_system_says_the_device_is_usb_a_bluetooth_looking_name_does_not_make_it_bluetooth()
    {
        assert!(!looks_bluetooth(
            cpal::InterfaceType::Usb,
            "Bluetooth Dongle Interface"
        ));
    }

    #[test]
    fn when_the_device_is_unknown_and_its_name_is_ordinary_it_is_not_bluetooth() {
        assert!(!looks_bluetooth(
            cpal::InterfaceType::Unknown,
            "Scarlett 2i2 USB"
        ));
        assert!(!looks_bluetooth(
            cpal::InterfaceType::Unknown,
            "MacBook Pro Microphone"
        ));
    }

    /// A device id that no longer exists must be an error, not a silent
    /// fallback to the OS default - otherwise a disconnected configured
    /// device would look like it's still in use.
    #[test]
    fn test_resolve_input_device_errors_on_unknown_id_instead_of_falling_back() {
        let unknown = AudioDeviceId("this-device-id-does-not-exist".to_string());
        assert!(resolve_input_device(Some(&unknown)).is_err());
    }

    #[test]
    fn test_resolve_output_device_errors_on_unknown_id_instead_of_falling_back() {
        let unknown = AudioDeviceId("this-device-id-does-not-exist".to_string());
        assert!(resolve_output_device(Some(&unknown)).is_err());
    }
}
