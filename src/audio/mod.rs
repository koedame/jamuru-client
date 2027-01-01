//! Audio engine module
//!
//! Handles audio capture, playback, and local monitoring.

mod alsa_card;
mod alsa_route;
#[cfg(target_os = "windows")]
mod asio;
#[cfg(any(target_os = "windows", test))]
mod asio_roster;
mod buffer_fit;
mod channels;
pub(crate) mod codec;
mod conceal;
pub mod delay_meter;
mod depth_rate;
mod device;
pub mod device_loop;
mod driver;
mod engine;
mod error;
pub mod fault;
mod flight;
mod heartbeat;
mod levels;
mod limiter;
mod listing;
pub mod mic_access;
mod monitor;
mod open;
mod packed;
mod peer_buffer;
mod peer_mix;
mod playout;
mod plc;
mod preset;
pub(crate) mod priority;
mod probe;
mod resampler;
mod room_recorder;
mod sample_format;
mod seam;
mod slot;
mod stream;
mod stretch;
mod taps;
pub mod time_align;
#[cfg(test)]
mod time_align_chain;
#[cfg(target_os = "macos")]
mod transport;
mod virtual_output;
#[cfg(target_os = "windows")]
mod wasapi;
mod wasapi_mode;

pub use alsa_route::{long_periods, LongPeriod};
#[cfg(target_os = "windows")]
pub use asio::AsioDuplex;
pub use buffer_fit::opened_asio_buffer_frames;
pub use channels::{capture_attempts, channel_count, pair_in_use, OutputRoute};
pub use codec::{
    create_codec, encode_pcm24, AudioCodec, CodecConfig, CodecError, CodecType, OpusCodec,
    PcmCodec, PCM_BYTES_PER_SAMPLE,
};
pub use conceal::Concealer;
pub use device::{
    choose_device, device_in_use, driver_name_of, find_device, host, is_asio_id,
    list_input_devices, list_output_devices, resolve_input_device, resolve_output_device,
    shared_asio_driver, AudioDevice, AudioDeviceId, ChooseDeviceError,
};
pub(crate) use device::{is_bluetooth, stable_device_id};
pub(crate) use driver::give_up_opens_when;
pub use driver::{bounded, LIST_TIMEOUT, OPEN_TIMEOUT};
pub use engine::{
    AudioConfig, AudioEngine, AudioEvent, BitDepth, CaptureConfig, PlaybackConfig,
    LINUX_MIN_OUTPUT_PERIOD,
};
pub use error::AudioError;
pub use flight::{
    Event as FlightEvent, FlightRecorder, Kind as FlightKind, Report as FlightReport,
    CAPACITY as FLIGHT_CAPACITY,
};
pub use heartbeat::{
    Heartbeat, StallGuard, Verdict, XrunStorm, MAX_REOPENS, STALL_AFTER, STORM_WINDOW, STORM_XRUNS,
};
pub use levels::{balance_gains, capture_to_wire, mono_to_wire, pan_received, rms_level, GainRamp};
pub use limiter::{
    Limiter, SwitchedLimiter, CEILING as LIMITER_CEILING, RELEASE_MS as LIMITER_RELEASE_MS,
};
pub use listing::{
    a_listing_is_hung, input_devices, observe_listed_devices, output_devices, Devices,
};
pub use monitor::{LocalMonitor, MonitorTap, MONITOR_MARGIN_FRAMES};
#[cfg(target_os = "windows")]
pub use open::open_asio;
pub use open::{
    capture_or_silence, clear_device_problem, device_name, discard_queued, microphone_allows_input,
    note_device_problem, note_trouble, on_captured_frame, playout_source, start_capture_ring,
    start_playout, CaptureRing, DeviceProblem, DeviceSide, DeviceTrouble, MIC_ANSWER_WAIT,
};
pub use packed::{
    decode_packed, encode_packed, encode_packed_exact, verbatim_len, PACKED_HEADER_BYTES,
    SIZE_STEPS,
};
pub use peer_buffer::{
    ring_frames, Driver as PeerBufferDriver, GrantView, Own as OwnBuffer, PeerBufferControl,
    Terms as BufferTerms, View as PeerBufferView, MAX_BUFFER_MS10, MAX_TOLERANCE_TENTHS,
};
pub use peer_mix::{AlignedMix, PeerGain, PeerMeter, PeerMix, VoiceHandle};
pub use playout::{
    PlayoutBuffer, PlayoutConfig, PlayoutRead, PlayoutResult, PlayoutStats, WriteOutcome,
    ADAPT_INTERVAL,
};
pub use plc::PcmPlc;
pub use preset::{AudioPreset, BUDGET_SAMPLE_RATE};
pub use probe::{BurstProbe, BurstSignal, DelayStats, RoundTripReport};
pub use resampler::{AudioResampler, CaptureResampler, FastResampler, ResamplerError};
pub use room_recorder::{
    EndReason as RecordingEnd, FileTap, Finished as FinishedRecording, Report as RecordingReport,
    RoomRecorder, StartError as RecordingStartError, MAX_DATA_BYTES as MAX_RECORDING_BYTES,
};
#[cfg(target_os = "windows")]
pub use slot::AsioSwitch;
pub use slot::DeviceSlot;
pub use stream::{PeerRateChange, ReceivePath, WIRE_CHANNELS};
pub use stretch::{StretchStats, Stretcher};
pub(crate) use taps::taps;
pub use taps::{set_taps, Taps};
pub use virtual_output::{
    RecordingFeed, RecordingTap, VirtualOutputSink, CHANNELS as VIRTUAL_OUTPUT_CHANNELS,
    NODE_NAME_OUT,
};
pub use wasapi_mode::{
    advise, is_wasapi_id, opened_ways, read_endpoints, Advice, Endpoint, EndpointCaps, Endpoints,
    ModeAdvice, OpenFailure, OpenedWay, OpenedWays, Reason as WasapiReason, SharedPeriods,
    Verdict as WasapiVerdict, WasapiMode, WasapiSettings,
};
