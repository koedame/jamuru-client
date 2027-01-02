//! jamuru - Low-latency P2P audio communication for musicians

use std::collections::{HashMap, HashSet};
use std::io::Write as _;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use tokio::io::{AsyncBufReadExt, BufReader};
use tracing::{info, warn, Level};
use tracing_subscriber::FmtSubscriber;

use jamjam::audio::{
    choose_device, input_devices, output_devices, AudioDevice, AudioPreset, BurstProbe,
    ChooseDeviceError, PlayoutStats, RoundTripReport,
};
use jamjam::audio_session::{self, Command, InputSignal, LinkTarget, Params, Running, Shared};
use jamjam::network::room_driver::{Backend, Driver, Polled, RoomEvent, RoomSession, Timing};
use jamjam::network::{
    audio_mismatch, bind_audio_std, buffer_info, gather_candidates_on, server_clock_offset_secs,
    with_mappings_seen, AddressCandidate, AudioMismatch, AudioVersions, CandidateOrigins,
    ConnectionStats, EnterError, EnterRequest, Entered, EntryFailure, Gathered, LatencyBreakdown,
    LinkClaim, LinkHealth, LinkIdentity, LinkSnapshot, LocalLatencyInfo, NetworkError,
    PeerLatencyInfo, PortMapping, RefusalCode, RoomEntry, RoomInfo, SignalingClient,
    SignalingConnection, SignalingMessage, UpnpResult, CLOCK_SKEW_NOTICE_SECS,
};
use uuid::Uuid;

mod web;

#[derive(Parser)]
#[command(name = "jamuru")]
#[command(about = "Low-latency P2P audio communication for musicians")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,

    /// Enable verbose logging
    #[arg(short, long, global = true)]
    verbose: bool,
}

/// Audio settings shared by every command that opens a session.
///
/// All optional: an unset flag falls back to the preset and then to the
/// config file the GUI writes, so `jamuru` and the app behave the same way
/// without repeating the flags.
#[derive(clap::Args, Clone, Debug)]
struct AudioArgs {
    /// Preset name (see `jamuru preset list`)
    #[arg(long)]
    preset: Option<String>,

    /// Sample rate in Hz (44100, 48000, 96000)
    #[arg(long)]
    sample_rate: Option<u32>,

    /// Frame size in samples (32, 64, 128, 256)
    #[arg(long)]
    frame_size: Option<u32>,

    /// Input device id or name (use 'devices list' to see available devices)
    #[arg(long)]
    input_device: Option<String>,

    /// Output device id or name (use 'devices list' to see available devices)
    #[arg(long)]
    output_device: Option<String>,

    /// Send a sine tone of this frequency instead of capturing from a device
    #[arg(long, value_name = "HZ", conflicts_with = "input_device")]
    input_tone: Option<f32>,

    /// Send a short tone burst every 500 ms instead of capturing from a
    /// device, so the round trip through the whole audio path can be timed
    /// (see `--report-json`)
    #[arg(long, conflicts_with_all = ["input_device", "input_tone"])]
    input_bursts: bool,

    /// Send white noise instead of capturing from a device: audio that cannot
    /// be packed tightly, as a dense instrument is, so a rate limit on the
    /// line is in the way
    #[arg(long, conflicts_with_all = ["input_device", "input_tone", "input_bursts"])]
    input_noise: bool,

    /// Write what would be played to a file instead of an output device
    /// (raw 32-bit float, little-endian, stereo interleaved)
    #[arg(long, value_name = "PATH", conflicts_with = "output_device")]
    output_file: Option<PathBuf>,

    /// Hear your own input as it is captured, without the network delay
    /// (`/monitor` and `/unmonitor` switch it in a room session)
    #[arg(long)]
    monitor: bool,
}

/// How a room session ends and what it leaves behind.
#[derive(clap::Args, Clone, Debug)]
struct RunArgs {
    /// Stop after this many seconds connected (default: run until Ctrl+C)
    #[arg(long, value_name = "SECS")]
    duration: Option<u64>,

    /// Write what the session measured to this file as JSON when it ends
    #[arg(long, value_name = "PATH")]
    report_json: Option<PathBuf>,

    /// How long the peer keeps audio before sending it back, as a peer that
    /// replays what it hears does. Taken off the round trips `--input-bursts` measures
    #[arg(long, value_name = "MS", default_value_t = 0)]
    echo_delay_ms: u64,
}

#[derive(Subcommand)]
enum Commands {
    /// List or choose audio devices
    Devices {
        #[command(subcommand)]
        action: DevicesAction,
    },

    /// List or choose the audio preset
    Preset {
        #[command(subcommand)]
        action: PresetAction,
    },

    /// Create a room on a signaling server and print its invite code
    CreateRoom {
        /// jamuru server URL (e.g., https://example.com). The CLI asks it
        /// where its signaling server is
        #[arg(short, long)]
        server: String,

        /// Room name shown in listings
        #[arg(long, default_value = "CLI Room")]
        room_name: String,

        /// Your display name
        #[arg(short, long, default_value = "CLI User")]
        name: String,

        #[command(flatten)]
        audio: AudioArgs,

        #[command(flatten)]
        run: RunArgs,

        /// Skip audio (chat only mode)
        #[arg(long)]
        chat_only: bool,
    },

    /// Join a room via signaling server
    JoinRoom {
        /// jamuru server URL (e.g., https://example.com). The CLI asks it
        /// where its signaling server is
        #[arg(short, long)]
        server: String,

        /// Room ID or invite code to join
        #[arg(short, long)]
        room: String,

        /// Your display name
        #[arg(short, long, default_value = "CLI User")]
        name: String,

        #[command(flatten)]
        audio: AudioArgs,

        /// Send a single message and exit (non-interactive mode)
        #[arg(short = 'm', long)]
        message: Option<String>,

        /// Timeout in seconds for non-interactive mode (default: 5)
        #[arg(long, default_value = "5")]
        timeout: u64,

        #[command(flatten)]
        run: RunArgs,

        /// Skip audio (chat only mode)
        #[arg(long)]
        chat_only: bool,
    },

    #[command(
        about = "Run as a box without a screen: serve a page that a phone's browser on the same network opens to create or join a room, set volumes and leave"
    )]
    Serve {
        #[arg(short, long, help = "jamuru server URL (e.g., https://example.com)")]
        server: String,

        #[arg(
            long,
            value_name = "ADDR:PORT",
            default_value = "0.0.0.0:7878",
            help = "Address and port the page is served on"
        )]
        listen: SocketAddr,

        #[arg(
            long,
            value_name = "HZ",
            help = "Send a sine tone of this frequency instead of capturing from a device"
        )]
        input_tone: Option<f32>,

        #[arg(
            long,
            value_name = "PATH",
            help = "Write what would be played to a file instead of an output device"
        )]
        output_file: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum DevicesAction {
    /// List all devices
    List,

    /// Choose the devices sessions use, saving them for next time
    Set {
        /// Input device id or name, or 'default' for the system default
        #[arg(long)]
        input: Option<String>,

        /// Output device id or name, or 'default' for the system default
        #[arg(long)]
        output: Option<String>,
    },
}

#[derive(Subcommand)]
enum PresetAction {
    /// List the presets and their latency budgets
    List,

    /// Choose the preset sessions use, saving it for next time
    Use {
        /// Preset name (zero-latency, ultra-low-latency, balanced, high-quality)
        name: String,
    },
}

fn setup_logging(verbose: bool, quiet: Level) {
    let level = if verbose { Level::DEBUG } else { quiet };

    let subscriber = FmtSubscriber::builder()
        .with_max_level(level)
        .with_target(false)
        .finish();

    tracing::subscriber::set_global_default(subscriber).expect("Failed to set tracing subscriber");
}

fn list_devices() {
    println!("Input devices:");
    match input_devices() {
        Ok(devices) => {
            for device in devices {
                let default_marker = if device.is_default { " (default)" } else { "" };
                println!("  - {}  {}{}", device.id.0, device.name, default_marker);
            }
        }
        Err(e) => {
            println!("  Error: {}", e);
        }
    }

    println!("\nOutput devices:");
    match output_devices() {
        Ok(devices) => {
            for device in devices {
                let default_marker = if device.is_default { " (default)" } else { "" };
                println!("  - {}  {}{}", device.id.0, device.name, default_marker);
            }
        }
        Err(e) => {
            println!("  Error: {}", e);
        }
    }
}

/// Audio settings after flags, preset and the saved config have been folded
/// together.
#[derive(Debug, Clone)]
struct AudioSettings {
    sample_rate: u32,
    frame_size: u32,
    /// Id of the device to capture from, as the app saves it (`None`: the
    /// system default)
    input_device: Option<String>,
    /// Id of the device to play to (`None`: the system default)
    output_device: Option<String>,
    preset: AudioPreset,
    /// Stand-in for the input device: a sine tone at this frequency.
    input_tone: Option<f32>,
    /// Stand-in for the input device: a tone burst every 500 ms, whose round
    /// trip is timed.
    input_bursts: bool,
    /// Stand-in for the input device: white noise.
    input_noise: bool,
    /// Stand-in for the output device: the file played audio is written to.
    output_file: Option<PathBuf>,
    /// Whether the session starts with local monitoring on.
    monitor: bool,
    /// How many channels are sent (1 mono, 2 stereo), as the app saves it
    transmit_channels: u32,
    /// Whether what is sent and what is played are held at 0 dBFS, as the app saves it
    input_limiter: bool,
    output_limiter: bool,
    /// Whether the audio packets are marked as voice, as the app saves it
    voice_priority: bool,
    /// Whether the router is asked to forward the audio port, as the app saves it
    open_router_port: bool,
    /// How a WASAPI device is opened (Windows), as the app saves it
    wasapi_mode: jamjam::audio::WasapiMode,
    /// Which channels of a multi-channel interface are read and played on (1-based), as
    /// the app saves them
    input_channels: (u32, Option<u32>),
    output_channels: (u32, Option<u32>),
}

impl AudioArgs {
    /// Resolves the settings: an explicit flag wins, then the named preset,
    /// then what the app saved, then the built-in default.
    fn resolve(&self) -> Result<AudioSettings> {
        let config = saved_config()?;

        let preset = match &self.preset {
            Some(name) => AudioPreset::from_name(name).ok_or_else(|| {
                anyhow::anyhow!(
                    "unknown preset {:?}. `jamuru preset list` shows the available ones",
                    name
                )
            })?,
            None => config.preset,
        };

        // A preset named on the command line sets the frame size with it;
        // otherwise the saved buffer size stands, so the CLI runs at what the
        // GUI is configured for.
        let frame_size = match (self.frame_size, &self.preset) {
            (Some(explicit), _) => explicit,
            (None, Some(_)) => preset.frame_size(),
            (None, None) => config.buffer_size,
        };

        let input_device = match &self.input_device {
            Some(wanted) => Some(device_id_of(
                wanted,
                &input_devices().map_err(anyhow::Error::msg)?,
                "input",
            )?),
            None => config.input_device_id,
        };
        let output_device = match &self.output_device {
            Some(wanted) => Some(device_id_of(
                wanted,
                &output_devices().map_err(anyhow::Error::msg)?,
                "output",
            )?),
            None => config.output_device_id,
        };

        Ok(AudioSettings {
            sample_rate: self.sample_rate.unwrap_or(config.sample_rate),
            frame_size,
            input_device,
            output_device,
            preset,
            input_tone: self.input_tone,
            input_bursts: self.input_bursts,
            input_noise: self.input_noise,
            output_file: self.output_file.clone(),
            monitor: self.monitor,
            transmit_channels: config.transmit_channels,
            input_limiter: config.input_limiter,
            output_limiter: config.output_limiter,
            voice_priority: config.voice_priority,
            open_router_port: config.open_router_port,
            wasapi_mode: config.wasapi_mode,
            input_channels: (config.input_channel_l, config.input_channel_r),
            output_channels: (config.output_channel_l, config.output_channel_r),
        })
    }
}

/// Name that means "no explicit choice", so a device can be un-set without
/// editing config.toml by hand.
const DEFAULT_DEVICE_KEYWORD: &str = "default";

/// Saves the device choice both the CLI and the GUI start from.
fn set_devices(input: Option<String>, output: Option<String>) -> Result<()> {
    if input.is_none() && output.is_none() {
        anyhow::bail!(
            "nothing to set - pass --input and/or --output ('{}' clears the choice)",
            DEFAULT_DEVICE_KEYWORD
        );
    }

    let config = save_device_choice(input.as_deref(), output.as_deref())?;

    println!(
        "input:  {}",
        config
            .input_device_id
            .as_deref()
            .unwrap_or("(system default)")
    );
    println!(
        "output: {}",
        config
            .output_device_id
            .as_deref()
            .unwrap_or("(system default)")
    );
    Ok(())
}

fn save_device_choice(
    input: Option<&str>,
    output: Option<&str>,
) -> Result<jamjam::config::AppConfig> {
    let mut config = saved_config()?;

    if let Some(name) = input {
        let available = input_devices().map_err(anyhow::Error::msg)?;
        config.input_device_id = resolve_device_choice(name, &available, "input")?;
    }
    if let Some(name) = output {
        let available = output_devices().map_err(anyhow::Error::msg)?;
        config.output_device_id = resolve_device_choice(name, &available, "output")?;
    }

    jamjam::config::save_config(&config).map_err(anyhow::Error::msg)?;
    Ok(config)
}

/// What `devices set` saves for `wanted`: nothing for the default keyword,
/// otherwise the id of the device it names.
fn resolve_device_choice(
    wanted: &str,
    available: &[AudioDevice],
    kind: &str,
) -> Result<Option<String>> {
    if wanted == DEFAULT_DEVICE_KEYWORD {
        return Ok(None);
    }
    device_id_of(wanted, available, kind).map(Some)
}

/// The id of the device `wanted` (an id or a name) names. The id is what the
/// app saves and what a session opens, so a name is turned into it here rather
/// than saved: a name saved as is would match no device at session start.
/// Refuses a device the machine does not offer, and a name several devices share.
fn device_id_of(wanted: &str, available: &[AudioDevice], kind: &str) -> Result<String> {
    match choose_device(available, wanted) {
        Ok(device) => Ok(device.id.0.clone()),
        Err(ChooseDeviceError::NotFound(_)) => anyhow::bail!(
            "no {} device has the id or the name {:?}. `jamuru devices list` shows what this machine has",
            kind,
            wanted
        ),
        Err(refused @ ChooseDeviceError::Ambiguous { .. }) => {
            anyhow::bail!("{} device: {}", kind, refused)
        }
    }
}

/// The settings the app saved. A damaged config file is moved aside to
/// `config.toml.bak` (said on stderr) and the defaults are used, so nothing
/// the CLI saves afterwards writes over what the user had.
fn saved_config() -> Result<jamjam::config::AppConfig> {
    let loaded = jamjam::config::load_config_or_set_aside().map_err(anyhow::Error::msg)?;
    if let Some(set_aside) = &loaded.set_aside {
        eprintln!("warning: {set_aside}");
    }
    Ok(loaded.config)
}

/// Prints the presets with the numbers their latency budget fixes for them.
fn list_presets() -> Result<()> {
    let current = saved_config()?.preset;

    println!(
        "  {:<18}{:>7}{:>8}{:>12}{:>10}  CODEC",
        "PRESET", "FRAME", "JITTER", "LATENCY", "BUDGET"
    );
    for preset in AudioPreset::all() {
        println!(
            "{} {:<18}{:>7}{:>8}{:>10.2}ms{:>8.2}ms  {:?}",
            if preset == current { "*" } else { " " },
            preset.name(),
            preset.frame_size(),
            preset.jitter_buffer_frames(),
            preset.designed_app_latency_ms(48000),
            preset.max_app_latency_ms(),
            preset.codec_type()
        );
    }
    println!(
        "\nThe preset in use is marked with *. LATENCY is the design value at 48kHz, \
         BUDGET its ceiling."
    );
    Ok(())
}

/// Saves the preset both the CLI and the GUI start from.
fn use_preset(name: &str) -> Result<()> {
    let preset = save_preset_choice(name)?;

    println!(
        "preset: {} ({} samples/frame, {} jitter frame(s), {:.2}ms designed at 48kHz)",
        preset.name(),
        preset.frame_size(),
        preset.jitter_buffer_frames(),
        preset.designed_app_latency_ms(48000)
    );
    Ok(())
}

fn save_preset_choice(name: &str) -> Result<AudioPreset> {
    let preset = AudioPreset::from_name(name).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown preset {:?}. `jamuru preset list` shows the available ones",
            name
        )
    })?;

    let mut config = saved_config()?;
    config.preset = preset.clone();
    // Streaming reads buffer_size, so leaving it behind would run the session
    // at a frame size this preset never chose.
    config.buffer_size = preset.frame_size();
    jamjam::config::save_config(&config).map_err(anyhow::Error::msg)?;
    Ok(preset)
}

struct Untrusted<'a>(&'a str);

impl std::fmt::Display for Untrusted<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::fmt::Write as _;
        for c in self.0.chars() {
            if c.is_control() || reorders_or_hides(c) {
                write!(f, "{}", c.escape_unicode())?;
            } else {
                f.write_char(c)?;
            }
        }
        Ok(())
    }
}

fn reorders_or_hides(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{061C}'
            | '\u{180E}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{E0000}'..='\u{E007F}'
    )
}

/// Print session statistics with latency breakdown
fn print_session_stats(
    stats: &ConnectionStats,
    local_info: &LocalLatencyInfo,
    peer_info: Option<&PeerLatencyInfo>,
    playout: &PlayoutStats,
    peer_name: Option<&str>,
) {
    let breakdown = LatencyBreakdown::calculate(
        local_info,
        peer_info,
        stats.rtt_ms.unwrap_or(0.0),
        stats.jitter_ms,
    );
    let peer_label = Untrusted(peer_name.unwrap_or("Peer"));

    println!("\n═══════════════════════════════════════════════════════════════");
    println!(" Session Statistics");
    println!("═══════════════════════════════════════════════════════════════");

    // Network stats
    println!("\n Network:");
    match stats.rtt_ms {
        Some(rtt_ms) => println!("   RTT:          {:>7.2} ms", rtt_ms),
        None => println!("   RTT:          measuring..."),
    }
    if let Some(one_way) = stats.one_way {
        println!(
            "   One way:      {:>7.2} ms up / {:.2} ms down (each is off by the gap between the two clocks)",
            one_way.up_ms, one_way.down_ms
        );
    }
    println!("   Jitter:       {:>7.2} ms", stats.jitter_ms);
    println!("   Packet Loss:  {:>7.1} %", stats.packet_loss_rate * 100.0);
    println!("   Uptime:       {:>7} sec", stats.uptime_seconds);

    // Latency breakdown
    println!("\n Latency Breakdown:");

    // Upstream (You -> Peer)
    println!("\n   Upstream (You → {}):", peer_label);
    let frame_ms = local_info.frame_size as f32 / local_info.sample_rate.max(1) as f32 * 1000.0;
    println!(
        "     Capture buffer:    {:>6.2} ms  ({})",
        breakdown.upstream.capture_buffer_ms,
        buffer_info(
            format!(
                "{} samples @ {} Hz",
                local_info.frame_size, local_info.sample_rate
            ),
            breakdown.upstream.capture_buffer_ms,
            frame_ms,
        )
    );
    println!(
        "     Encode ({}):    {:>6.2} ms",
        local_info.codec, breakdown.upstream.encode_ms
    );
    println!(
        "     Network:           {:>6.2} ms  (RTT/2)",
        breakdown.upstream.network_ms
    );

    if breakdown.has_peer_info() {
        println!(
            "     [{}] Jitter buf: {:>6.2} ms",
            peer_label, breakdown.upstream.peer_jitter_buffer_ms
        );
        println!(
            "     [{}] Decode:     {:>6.2} ms",
            peer_label, breakdown.upstream.peer_decode_ms
        );
        println!(
            "     [{}] Playback:   {:>6.2} ms",
            peer_label, breakdown.upstream.peer_playback_buffer_ms
        );
    } else {
        println!("     [{}] (info not available)", peer_label);
    }
    println!("     ─────────────────────────────");
    println!(
        "     Total:             {:>6.2} ms",
        breakdown.upstream_total_ms
    );

    // Downstream (Peer -> You)
    println!("\n   Downstream ({} → You):", peer_label);
    if breakdown.has_peer_info() {
        println!(
            "     [{}] Capture:    {:>6.2} ms",
            peer_label, breakdown.downstream.peer_capture_buffer_ms
        );
        println!(
            "     [{}] Encode:     {:>6.2} ms",
            peer_label, breakdown.downstream.peer_encode_ms
        );
    } else {
        println!("     [{}] (info not available)", peer_label);
    }
    println!(
        "     Network:           {:>6.2} ms  (RTT/2)",
        breakdown.downstream.network_ms
    );
    println!(
        "     Jitter buffer:     {:>6.2} ms",
        breakdown.downstream.jitter_buffer_ms
    );
    println!(
        "     Decode ({}):    {:>6.2} ms",
        local_info.codec, breakdown.downstream.decode_ms
    );
    println!(
        "     Playback buffer:   {:>6.2} ms  ({})",
        breakdown.downstream.playback_buffer_ms,
        buffer_info(
            format!("{} samples", local_info.frame_size),
            breakdown.downstream.playback_buffer_ms,
            frame_ms,
        )
    );
    println!("     ─────────────────────────────");
    println!(
        "     Total:             {:>6.2} ms",
        breakdown.downstream_total_ms
    );

    // Summary
    println!("\n Summary:");
    println!(
        "   Upstream total:    {:>7.2} ms",
        breakdown.upstream_total_ms
    );
    println!(
        "   Downstream total:  {:>7.2} ms",
        breakdown.downstream_total_ms
    );
    println!(
        "   Round-trip total:  {:>7.2} ms",
        breakdown.roundtrip_total_ms
    );

    // What happened to received audio in the play-out buffer - the numbers
    // that show jitter and loss the way the listener heard them.
    println!("\n Play-out:");
    println!("   Played:    {:>10}", playout.frames_played);
    println!("   Concealed: {:>10}", playout.frames_concealed);
    println!("   Late:      {:>10}", playout.frames_late);
    println!("   Resyncs:   {:>10}", playout.resyncs);

    // Packet stats
    println!("\n Packets:");
    println!("   Sent:     {:>10}", stats.packets_sent);
    println!("   Received: {:>10}", stats.packets_received);
    println!("   Bytes sent:     {:>10}", stats.bytes_sent);
    println!("   Bytes received: {:>10}", stats.bytes_received);

    println!("\n═══════════════════════════════════════════════════════════════\n");
}

/// Rounds to six decimals, so a report reads `0.495` and not `0.4950000047683716`
/// (an `f32` widened), and a loss rate of 0.04 % is not rounded away.
fn rounded(value: f64) -> f64 {
    (value * 1_000_000.0).round() / 1_000_000.0
}

fn network_json(stats: &ConnectionStats) -> serde_json::Value {
    serde_json::json!({
        "rtt_ms": stats.rtt_ms.map(|rtt| rounded(f64::from(rtt))),
        "jitter_ms": rounded(f64::from(stats.jitter_ms)),
        "packet_loss_rate": rounded(f64::from(stats.packet_loss_rate)),
        "packets_sent": stats.packets_sent,
        "packets_received": stats.packets_received,
        "samples_clipped": stats.samples_clipped,
    })
}

fn playout_json(playout: &PlayoutStats, delay_frames: u32) -> serde_json::Value {
    serde_json::json!({
        "delay_frames": delay_frames,
        "frames_played": playout.frames_played,
        "frames_concealed": playout.frames_concealed,
        "frames_late": playout.frames_late,
        "resyncs": playout.resyncs,
    })
}

/// The most samples kept of one link's round trips: one a second is an hour
const MAX_SAMPLES_PER_LINK: usize = 3600;

/// What was seen of one link while the session ran, a sample a second
#[derive(Default)]
struct LinkSeries {
    /// The round trip of the link itself (ping and answer), in milliseconds
    rtt_ms: Vec<f32>,
    /// The way from this computer to the peer, timed by the clocks of both ends
    /// ([`jamjam::network::OneWayDelays`]); off by the gap between them
    up_ms: Vec<f32>,
    /// The way from the peer to this computer, off by the same gap in the other direction
    down_ms: Vec<f32>,
    /// Capture to play-out and back, with the buffers and processing of both ends
    /// ([`LatencyBreakdown::roundtrip_total_ms`])
    end_to_end_ms: Vec<f32>,
}

/// What the session saw as it ran, by the name the room knows each participant by
#[derive(Default)]
struct Observed {
    links: HashMap<String, LinkSeries>,
    /// Seconds from entering the room to the link coming up
    connected_after: HashMap<String, f64>,
    /// How many addresses STUN saw the audio socket at when asked again while a link heard
    /// nothing
    restun_seen: usize,
    /// How many times the room was told an address it had not been told
    restun_told_again: u32,
    restun_asked: u32,
    restun_answered: u32,
}

/// Minimum, median, 95th percentile, maximum and standard deviation of `values`, or `null`
/// when there are none
fn spread_json(values: &[f32]) -> serde_json::Value {
    if values.is_empty() {
        return serde_json::Value::Null;
    }
    let mut sorted: Vec<f64> = values.iter().map(|value| f64::from(*value)).collect();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let at = |share: f64| sorted[((sorted.len() - 1) as f64 * share).round() as usize];
    let mean = sorted.iter().sum::<f64>() / sorted.len() as f64;
    let variance = sorted.iter().map(|v| (v - mean).powi(2)).sum::<f64>() / sorted.len() as f64;
    serde_json::json!({
        "samples": sorted.len(),
        "min": rounded(sorted[0]),
        "median": rounded(at(0.5)),
        "p95": rounded(at(0.95)),
        "max": rounded(sorted[sorted.len() - 1]),
        "stdev": rounded(variance.sqrt()),
    })
}

/// The kind of address the link runs on and what it took to come up, never the address
fn route_json(link: &LinkSummary) -> serde_json::Value {
    serde_json::json!({
        "route": link.facts.route,
        "route_confirmed": link.facts.route_confirmed,
        "family": link.addr.map(|addr| if addr.is_ipv6() { "ipv6" } else { "ipv4" }),
        "connect_ms": link.facts.connect_ms,
        "first_audio_ms": link.facts.first_audio_ms,
        "route_moves": link.facts.route_moves,
        "route_reason": link.facts.route_reason,
        "first_sent_unix_ms": link.facts.first_sent_unix_ms,
        "first_heard_unix_ms": link.facts.first_heard_unix_ms,
        "started_unix_ms": link.facts.started_unix_ms,
        "advertised_before_link": link.facts.advertised_before_link,
        "opener_unix_ms": link.facts.opener_unix_ms,
        "candidates_lan": link.facts.candidates_lan,
        "candidates_public": link.facts.candidates_public,
        "sent_to_other": link.facts.sent_to_other,
        "punch_tries": link.facts.punch_tries,
        "punched_first": link.facts.punched_first,
    })
}

/// What a room session measured, as one JSON object.
///
/// `peer`, `network` and `playout` are those of the first peer that was linked, which is the
/// only one in a room of two; `peers` has every link, in the order they were opened.
/// `round_trip` is present only when the session sent `--input-bursts`.
fn session_report(
    settings: &AudioSettings,
    links: &[LinkSummary],
    connected_for: Duration,
    round_trip: Option<(u64, &RoundTripReport)>,
    observed: &Observed,
) -> serde_json::Value {
    let first = links
        .iter()
        .find(|link| link.addr.is_some())
        .or(links.first());
    let stats = first.map(|link| link.stats.clone()).unwrap_or_default();
    let playout = first.map(|link| link.playout).unwrap_or_default();
    let delay_frames = first.map_or(0, |link| link.delay_frames);
    let round_trip = round_trip.map(|(echo_delay_ms, report)| {
        let delay = report.delay.as_ref();
        serde_json::json!({
            "echo_delay_ms": echo_delay_ms,
            "bursts_sent": report.bursts_sent,
            "bursts_expected": report.bursts_expected,
            "bursts_heard": report.bursts_heard,
            "min_ms": delay.map(|d| rounded(d.min_ms)),
            "mean_ms": delay.map(|d| rounded(d.mean_ms)),
            "median_ms": delay.map(|d| rounded(d.median_ms)),
            "p95_ms": delay.map(|d| rounded(d.p95_ms)),
            "max_ms": delay.map(|d| rounded(d.max_ms)),
        })
    });

    serde_json::json!({
        "jamjam_version": env!("CARGO_PKG_VERSION"),
        "finished_at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "peer": first.and_then(|link| link.addr).map(|peer| peer.to_string()),
        "connected_seconds": rounded(connected_for.as_secs_f64()),
        "audio": {
            "preset": settings.preset.name(),
            "codec": format!("{:?}", settings.preset.codec_type()).to_lowercase(),
            "sample_rate": settings.sample_rate,
            "frame_size": settings.frame_size,
        },
        "os": std::env::consts::OS,
        "network": network_json(&stats),
        "playout": playout_json(&playout, delay_frames),
        "peers": links
            .iter()
            .map(|link| {
                let series = observed.links.get(&link.name);
                let breakdown = link
                    .peer_info
                    .is_some()
                    .then(|| breakdown_of(link, settings));
                serde_json::json!({
                    "name": link.name,
                    "addr": link.addr.map(|addr| addr.to_string()),
                    "network": network_json(&link.stats),
                    "playout": playout_json(&link.playout, link.delay_frames),
                    "link": route_json(link),
                    "connected_after_seconds": observed.connected_after.get(&link.name).map(|s| rounded(*s)),
                    "buffer_ms": rounded(f64::from(link.jitter_buffer_delay_us) / 1000.0),
                    "end_to_end_ms": breakdown.map(|b| rounded(f64::from(b.roundtrip_total_ms))),
                    "rtt_spread_ms": series.map_or(serde_json::Value::Null, |s| spread_json(&s.rtt_ms)),
                    "one_way_spread_ms": series.map_or(serde_json::Value::Null, |s| {
                        serde_json::json!({
                            "up": spread_json(&s.up_ms),
                            "down": spread_json(&s.down_ms),
                        })
                    }),
                    "end_to_end_spread_ms": series.map_or(serde_json::Value::Null, |s| spread_json(&s.end_to_end_ms)),
                })
            })
            .collect::<Vec<_>>(),
        "round_trip": round_trip,
        "restun": {
            "seen": observed.restun_seen,
            "told_again": observed.restun_told_again,
            "asked": observed.restun_asked,
            "answered": observed.restun_answered,
        },
    })
}

fn print_audio_settings(settings: &AudioSettings) {
    println!(
        "\nAudio: {} preset, {} Hz, {} samples/frame",
        settings.preset.name(),
        settings.sample_rate,
        settings.frame_size
    );
}

/// A signaling client for `server`, proving this installation's device
/// identity - the one the GUI on this machine uses too.
/// What the CLI tells the server about itself when it enters a room: the same as the app
/// (built by [`jamjam::telemetry::client_info`]) except the WebView version, which the CLI has
/// none of. Audio devices go with it only when the saved settings turn usage reporting on.
async fn client_info() -> jamjam::network::ClientInfo {
    // What this reports is only read, never saved, and a damaged file was already moved aside
    // (and said so) when the audio settings were resolved.
    let config = jamjam::config::load_config_or_set_aside()
        .map(|loaded| loaded.config)
        .unwrap_or_else(|e| {
            warn!("Could not read the saved settings for the client info: {e}");
            jamjam::config::AppConfig::after_damaged_file()
        });
    tokio::task::spawn_blocking(move || {
        jamjam::telemetry::client_info(
            env!("CARGO_PKG_VERSION"),
            jamjam::telemetry::snapshot::app_start(&config),
            &config,
            config.usage_reporting_on(),
            std::sync::Arc::new(jamjam::telemetry::snapshot::audio_env),
            jamjam::audio::LIST_TIMEOUT,
        )
    })
    .await
    .expect("building the room entry information does not panic")
}

fn signaling_client(server: &str) -> SignalingClient {
    let identity = jamjam::identity_store::load_installation_identity();
    SignalingClient::new(server, Arc::new(identity))
}

/// What the user typed at the `chat>` prompt.
enum Input {
    /// Send it to the room.
    Chat(String),
    /// A command that was carried out here; nothing to send.
    Handled,
    /// Print the connection statistics so far.
    Stats,
    /// Leave the session.
    Quit,
}

/// What a line at the prompt can change of a running audio session
struct Controls {
    shared: Shared,
    commands: std_mpsc::Sender<Command>,
}

impl Controls {
    fn mute(&self, on: bool) {
        self.shared.is_muted.store(on, Ordering::SeqCst);
        let _ = self.commands.send(Command::SetMute(on));
    }

    fn set_local_monitoring(&self, on: bool) {
        self.shared.is_monitoring.store(on, Ordering::SeqCst);
        let _ = self.commands.send(Command::SetMonitoring(on));
    }
}

/// Interprets a line as a command or as chat.
///
/// Slash commands exist because a debugging session needs the controls the
/// mixer offers - muting above all - without a second window.
fn handle_input_line(line: &str, audio: Option<&Controls>) -> Input {
    match line {
        "/help" | "/?" => {
            println!("  /mute      stop sending audio");
            println!("  /unmute    resume sending audio");
            println!("  /monitor   hear your own input, without the network delay");
            println!("  /unmonitor stop hearing your own input");
            println!("  /stats     show the connection so far");
            println!("  /quit      leave the room");
            println!("  anything else is sent to the room as chat");
            Input::Handled
        }
        "/mute" | "/unmute" => {
            let Some(audio) = audio else {
                println!("(no audio in this session, nothing to mute)");
                return Input::Handled;
            };
            let mute = line == "/mute";
            audio.mute(mute);
            println!("{}", if mute { "🔇 muted" } else { "🔊 unmuted" });
            Input::Handled
        }
        "/monitor" | "/unmonitor" => {
            let Some(audio) = audio else {
                println!("(no audio in this session, nothing to monitor)");
                return Input::Handled;
            };
            let on = line == "/monitor";
            audio.set_local_monitoring(on);
            println!(
                "{}",
                if on {
                    "🎧 monitoring on"
                } else {
                    "🎧 monitoring off"
                }
            );
            Input::Handled
        }
        "/stats" => Input::Stats,
        "/quit" | "/exit" => Input::Quit,
        other if other.starts_with('/') => {
            println!("unknown command {:?} - /help lists them", other);
            Input::Handled
        }
        other => Input::Chat(other.to_string()),
    }
}

/// Runs a room session: create or join, then chat and (unless `chat_only`)
/// audio with everyone who publishes an address.
///
/// One function for both entry points because everything after the first
/// message is identical. The steps from reaching the server to opening a link to whoever
/// publishes an address - also later, when the creator is alone in the room until someone
/// joins, and again after the connection was lost - are the core's room driver, which the app
/// runs too; this is what it steers here and what the prompt does.
#[allow(clippy::too_many_arguments)]
async fn run_room_session(
    server: String,
    entry: RoomEntry,
    peer_name: String,
    settings: AudioSettings,
    run: RunArgs,
    message: Option<String>,
    timeout_secs: u64,
    chat_only: bool,
) -> Result<()> {
    if chat_only && run.report_json.is_some() {
        anyhow::bail!("--report-json reports the audio, which --chat-only does not open");
    }

    let (chat, mut rx_chat) = tokio::sync::mpsc::unbounded_channel();
    let room_name = match &entry {
        RoomEntry::Create { room_name } => room_name.clone(),
        RoomEntry::Join { .. } => String::new(),
    };
    let backend = Arc::new(CliBackend::new(
        server,
        peer_name.clone(),
        room_name,
        chat,
        true,
    ));

    let probe = settings.input_bursts.then(|| Arc::new(BurstProbe::new()));
    let audio = if chat_only {
        println!("\n📝 Chat-only mode (no audio)");
        None
    } else {
        print_audio_settings(&settings);
        Some(&settings)
    };
    let driver = open_room(backend.clone(), entry, audio, probe.clone()).await?;
    let entered_at = Instant::now();
    let mut observed = Observed::default();

    // Non-interactive: say one thing, wait for a reply, leave. Used by scripts
    // and smoke tests.
    if let Some(msg_to_send) = message {
        let result = tokio::select! {
            result = run_single_message(&backend, &mut rx_chat, &msg_to_send, timeout_secs) => result,
            _ = backend.replaced.notified() => Err(NetworkError::Replaced.into()),
        };
        driver.end().await;
        return result;
    }

    println!("\n💬 Chat enabled. Type a message and press Enter to send.");
    println!("   /help lists the session commands. Ctrl+C to stop.\n");
    print_prompt();

    let stdin = tokio::io::stdin();
    let mut stdin_reader = BufReader::new(stdin).lines();

    let mut connected_at: Option<Instant> = None;
    let mut announce = tokio::time::interval(Duration::from_millis(100));
    announce.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut sample = tokio::time::interval(Duration::from_secs(1));
    sample.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut stdin_open = true;
    let mut outcome = Ok(());
    loop {
        let session_ends = connected_at
            .zip(run.duration)
            .map(|(at, seconds)| at + Duration::from_secs(seconds));
        tokio::select! {
            _ = backend.replaced.notified() => {
                println!();
                outcome = Err(NetworkError::Replaced.into());
                break;
            }
            _ = tokio::signal::ctrl_c() => {
                info!("Shutting down...");
                break;
            }
            _ = tokio::time::sleep_until(session_ends.unwrap_or_else(Instant::now).into()), if session_ends.is_some() => {
                info!("Shutting down...");
                break;
            }
            Some(line) = rx_chat.recv() => {
                println!(
                    "\n💬 {}: {}",
                    Untrusted(&line.sender_name),
                    Untrusted(&line.content)
                );
                print_prompt();
            }
            _ = announce.tick(), if !chat_only => {
                if let Some(session) = backend.audio().as_mut() {
                    for name in session.newly_connected() {
                        connected_at.get_or_insert_with(Instant::now);
                        observed
                            .connected_after
                            .insert(name.clone(), entered_at.elapsed().as_secs_f64());
                        println!("\nConnected to {}. Audio is flowing.\n", Untrusted(&name));
                        print_prompt();
                    }
                }
            }
            _ = sample.tick(), if !chat_only && run.report_json.is_some() => {
                if let Some(session) = backend.audio().as_ref() {
                    session.sample_links(&mut observed);
                }
            }
            line_result = stdin_reader.next_line(), if stdin_open => {
                match line_result {
                    Ok(Some(line)) => {
                        let line = line.trim();
                        if !line.is_empty() {
                            let input = handle_input_line(
                                line,
                                backend.audio().as_ref().map(|session| &session.controls),
                            );
                            match input {
                                Input::Quit => break,
                                Input::Handled => {}
                                Input::Stats => match backend.audio().as_ref() {
                                    Some(session) => session.print_stats(),
                                    None => println!("(no audio in this session, nothing to measure)"),
                                },
                                Input::Chat(text) => {
                                    if let Err(e) = backend.send_chat(&text).await {
                                        warn!("Failed to send chat: {}", e);
                                    } else {
                                        println!("💬 You: {}", text);
                                    }
                                }
                            }
                        }
                        print_prompt();
                    }
                    Ok(None) => {
                        info!("stdin closed");
                        stdin_open = false;
                    }
                    Err(e) => {
                        warn!("stdin error: {}", e);
                        stdin_open = false;
                    }
                }
            }
        }
    }

    if let Some(reports) = close_room(&backend, &driver).await {
        if let Some(path) = &run.report_json {
            let round_trip =
                probe.map(|probe| probe.report(Duration::from_millis(run.echo_delay_ms)));
            let report = session_report(
                &settings,
                &reports,
                connected_at.map_or(Duration::ZERO, |at| at.elapsed()),
                round_trip
                    .as_ref()
                    .map(|report| (run.echo_delay_ms, report)),
                &observed,
            );
            std::fs::write(path, format!("{}\n", report))
                .with_context(|| format!("cannot write {}", path.display()))?;
        }
    }

    outcome
}

async fn open_room(
    backend: Arc<CliBackend>,
    entry: RoomEntry,
    audio: Option<&AudioSettings>,
    probe: Option<Arc<BurstProbe>>,
) -> Result<Driver<CliBackend>> {
    // Audio setup happens before any peer is known: the socket has to be bound and published for
    // the *other* side to have somewhere to send to.
    if let Some(settings) = audio {
        let session = AudioSession::start(settings, backend.identity.clone(), probe).await?;
        *backend.audio() = Some(session);
    }

    let driver = Driver::new(
        Arc::new(RoomSession::new(Timing::default())),
        backend.clone(),
    );
    let entered = match driver.connect_afresh().await {
        Ok(_) => match entry {
            RoomEntry::Create { .. } => driver.create().await,
            RoomEntry::Join { room_id } => driver.join(room_id).await,
        },
        Err(e) => Err(e),
    };
    if let Err(message) = entered {
        let code = driver.snapshot().error_code;
        close_room(&backend, &driver).await;
        return Err(anyhow::Error::msg(EntryFailure { code, message }));
    }
    Ok(driver)
}

async fn close_room(backend: &CliBackend, driver: &Driver<CliBackend>) -> Option<Vec<LinkSummary>> {
    let session = backend.audio().take();
    let reports = match session {
        Some(session) => Some(session.finish(backend.at_a_terminal).await),
        None => None,
    };
    driver.end().await;
    reports
}

fn print_prompt() {
    print!("chat> ");
    let _ = std::io::stdout().flush();
}

/// A line of chat from another participant
struct ChatLine {
    sender_name: String,
    content: String,
}

/// What the room procedure steers in the CLI: one signaling connection, the audio session of the
/// core library, and what is printed of the room.
struct CliBackend {
    server: String,
    peer_name: String,
    /// What a room this CLI creates is called
    room_name: String,
    /// The key the others in the room check our key exchange against
    identity: LinkIdentity,
    /// The connection to the server, by the number [`Backend::connect`] gave it
    connection: tokio::sync::Mutex<Option<(u32, SignalingConnection)>>,
    connections_made: AtomicU32,
    my_peer_id: Mutex<Option<Uuid>>,
    /// The participants of the room, by the name the room knows them by
    names: Mutex<HashMap<Uuid, String>>,
    /// Where what the others say goes
    chat: tokio::sync::mpsc::UnboundedSender<ChatLine>,
    replaced: tokio::sync::Notify,
    /// None in a session without audio, and once it was finished
    audio: Mutex<Option<AudioSession>>,
    at_a_terminal: bool,
}

impl CliBackend {
    fn new(
        server: String,
        peer_name: String,
        room_name: String,
        chat: tokio::sync::mpsc::UnboundedSender<ChatLine>,
        at_a_terminal: bool,
    ) -> Self {
        Self {
            server,
            peer_name,
            room_name,
            identity: LinkIdentity::generate(),
            connection: tokio::sync::Mutex::new(None),
            connections_made: AtomicU32::new(0),
            my_peer_id: Mutex::new(None),
            names: Mutex::new(HashMap::new()),
            chat,
            replaced: tokio::sync::Notify::new(),
            audio: Mutex::new(None),
            at_a_terminal,
        }
    }

    fn print_room(&self, entered: &Entered) {
        if entered.created {
            println!("\nRoom created: {}", entered.room_id);
        } else {
            println!("\nJoined room: {}", entered.room_id);
        }
        println!("Invite code:  {}", entered.invite_code);
        if entered.created {
            println!(
                "Others join with:\n  jamuru join-room --server {} --room {}",
                self.server, entered.invite_code
            );
        }
        println!("Your peer ID: {}", entered.peer_id);
        if !entered.created {
            println!("\nPeers in room ({}):", entered.peers.len());
            for peer in &entered.peers {
                println!(
                    "  - {} (id: {}, addr: {:?}){}",
                    Untrusted(&peer.name),
                    peer.id,
                    peer.get_sorted_candidates().first(),
                    audio_note(peer.audio)
                );
            }
        }
    }

    fn prompt(&self) {
        if self.at_a_terminal {
            print_prompt();
        }
    }

    fn audio(&self) -> MutexGuard<'_, Option<AudioSession>> {
        self.audio.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn names(&self) -> MutexGuard<'_, HashMap<Uuid, String>> {
        self.names.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The connection `conn` names, while it is the one held
    async fn held(
        &self,
        conn: u32,
    ) -> Result<tokio::sync::MappedMutexGuard<'_, SignalingConnection>, String> {
        tokio::sync::MutexGuard::try_map(self.connection.lock().await, |held| match held {
            Some((id, connection)) if *id == conn => Some(connection),
            _ => None,
        })
        .map_err(|_| "Not connected to the signaling server".to_string())
    }

    /// Says one thing to the room
    async fn send_chat(&self, content: &str) -> Result<()> {
        let my_peer_id = self
            .my_peer_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|id| id.to_string())
            .context("not in a room")?;
        let timestamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let mut connection = self.connection.lock().await;
        let (_, connection) = connection.as_mut().context("not connected")?;
        connection
            .send(SignalingMessage::ChatMessage {
                sender_id: my_peer_id,
                sender_name: self.peer_name.clone(),
                content: content.to_string(),
                timestamp,
            })
            .await?;
        Ok(())
    }

    /// Enters a room as `request` says, and prints what the room is
    async fn enter(
        &self,
        conn: u32,
        entry: RoomEntry,
        peer_name: &str,
    ) -> Result<Entered, EntryFailure> {
        let client_info = client_info().await;
        let entered = self
            .held(conn)
            .await?
            .enter_room(EnterRequest {
                entry,
                peer_name: peer_name.to_string(),
                link_key: self.identity.public_key(),
                // The CLI takes no peer messages, so it announces no features.
                features: vec![],
                client_info: Some(client_info),
            })
            .await
            .map_err(|e| match e {
                EnterError::Refused(refusal) => EntryFailure {
                    message: format!("Signaling server refused the request: {}", refusal),
                    code: Some(refusal.code),
                },
                EnterError::Unexpected(other) => {
                    format!("Unexpected response from server: {:?}", other).into()
                }
                EnterError::Connection(e) => e.to_string().into(),
            })?;

        *self.my_peer_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(entered.peer_id);
        self.names().extend(
            entered
                .peers
                .iter()
                .map(|peer| (peer.id, peer.name.clone())),
        );
        if self.at_a_terminal {
            self.print_room(&entered);
        }
        Ok(entered)
    }
}

fn audio_note(theirs: Option<AudioVersions>) -> &'static str {
    match audio_mismatch(AudioVersions::OURS, theirs) {
        Some(AudioMismatch::TheyMustUpdate) => " - no audio: their version is too old",
        Some(AudioMismatch::YouMustUpdate) => {
            " - no audio: this version of jamuru is too old, update to the latest version"
        }
        None => "",
    }
}

impl Backend for CliBackend {
    type Other = SignalingMessage;

    async fn connect(&self) -> Result<u32, NetworkError> {
        info!("Connecting through the jamuru server: {}", self.server);
        let connection = signaling_client(&self.server).connect().await?;
        let conn = self.connections_made.fetch_add(1, Ordering::SeqCst) + 1;
        *self.connection.lock().await = Some((conn, connection));
        Ok(conn)
    }

    async fn disconnect(&self, conn: u32) -> Result<(), String> {
        let mut held = self.connection.lock().await;
        if matches!(held.as_ref(), Some((id, _)) if *id == conn) {
            if let Some((_, connection)) = held.take() {
                connection.close().await.map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    async fn list_rooms(&self, conn: u32) -> Result<Vec<RoomInfo>, String> {
        self.held(conn)
            .await?
            .list_rooms()
            .await
            .map_err(|e| match e {
                EnterError::Refused(refusal) => refusal.message,
                EnterError::Unexpected(_) => "Unexpected response".to_string(),
                EnterError::Connection(e) => e.to_string(),
            })
    }

    async fn create_room(&self, conn: u32, peer_name: &str) -> Result<Entered, EntryFailure> {
        let entry = RoomEntry::Create {
            room_name: self.room_name.clone(),
        };
        self.enter(conn, entry, peer_name).await
    }

    async fn join_room(
        &self,
        conn: u32,
        code: &str,
        peer_name: &str,
    ) -> Result<Entered, EntryFailure> {
        let entry = RoomEntry::Join {
            room_id: code.to_string(),
        };
        self.enter(conn, entry, peer_name).await
    }

    async fn leave_room(&self, conn: u32) -> Result<(), String> {
        self.held(conn)
            .await?
            .send(SignalingMessage::LeaveRoom)
            .await
            .map_err(|e| e.to_string())
    }

    async fn keep_alive(&self, conn: u32, in_room: bool) -> Result<(), String> {
        self.held(conn)
            .await?
            .keep_alive(in_room)
            .await
            .map_err(|e| e.to_string())
    }

    async fn poll_events(&self, conn: u32) -> Result<Vec<Polled<SignalingMessage>>, String> {
        let Ok(mut connection) = self.held(conn).await else {
            return Ok(Vec::new());
        };
        let mut events = Vec::new();
        while let Some(received) = connection.recv_within(Duration::from_millis(50)).await {
            match received {
                Ok(SignalingMessage::PeerJoined { peer }) => {
                    events.push(Polled::Room(RoomEvent::PeerJoined(peer)))
                }
                Ok(SignalingMessage::PeerUpdated { peer }) => {
                    events.push(Polled::Room(RoomEvent::PeerUpdated(peer)))
                }
                Ok(SignalingMessage::PeerLeft { peer_id }) => {
                    events.push(Polled::Room(RoomEvent::PeerLeft(peer_id)))
                }
                Ok(other) => events.push(Polled::Other(other)),
                Err(NetworkError::Replaced) => {
                    events.push(Polled::Room(RoomEvent::Replaced));
                    break;
                }
                Err(e) => {
                    events.push(Polled::Room(RoomEvent::ConnectionLost(e.to_string())));
                    break;
                }
            }
        }
        Ok(events)
    }

    async fn other_event(&self, event: SignalingMessage) {
        let SignalingMessage::ChatMessage {
            sender_id,
            sender_name,
            content,
            ..
        } = event
        else {
            return;
        };
        let mine = self
            .my_peer_id
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .map(|id| id.to_string());
        if mine.as_deref() != Some(sender_id.as_str()) {
            let _ = self.chat.send(ChatLine {
                sender_name,
                content,
            });
        }
    }

    fn room_event(&self, event: &RoomEvent) {
        match event {
            RoomEvent::PeerJoined(peer) => {
                self.names().insert(peer.id, peer.name.clone());
                if self.at_a_terminal {
                    println!(
                        "\n📥 {} joined the room{}",
                        Untrusted(&peer.name),
                        audio_note(peer.audio)
                    );
                    self.prompt();
                }
            }
            RoomEvent::PeerUpdated(peer) => {
                self.names().insert(peer.id, peer.name.clone());
            }
            RoomEvent::PeerLeft(peer_id) => {
                if self.at_a_terminal {
                    println!("\n📤 Peer {} left the room", peer_id);
                    self.prompt();
                }
            }
            RoomEvent::ConnectionLost(_) | RoomEvent::Replaced => {}
        }
    }

    fn peer_name(&self) -> String {
        self.peer_name.clone()
    }

    async fn clock_is_right(&self) -> bool {
        matches!(
            server_clock_offset_secs(&self.server).await,
            Some(offset) if offset.abs() < CLOCK_SKEW_NOTICE_SECS
        )
    }

    /// The links end; the audio session itself goes on, so the socket the room was told stays
    /// the one audio arrives on.
    async fn stop_audio(&self) {
        if let Some(session) = self.audio().as_mut() {
            session.unlink_all();
        }
    }

    fn audio_state(&self) -> (bool, Vec<(Uuid, LinkHealth)>) {
        match self.audio().as_ref() {
            Some(session) => (
                session.controls.shared.is_active.load(Ordering::SeqCst),
                session.link_healths(),
            ),
            None => (false, Vec::new()),
        }
    }

    fn entered_as(&self, id: Uuid) {
        if let Some(session) = self.audio().as_ref() {
            session
                .controls
                .shared
                .set_own_id(id, self.identity.clone());
        }
    }

    fn link_claims(&self) -> Vec<(Uuid, LinkClaim)> {
        match self.audio().as_ref() {
            Some(session) => session.controls.shared.link_claims(),
            None => Vec::new(),
        }
    }

    fn address_moved(&self) -> bool {
        self.audio()
            .as_ref()
            .is_some_and(AudioSession::address_moved)
    }

    /// Tells the room where to send audio. Done before any peer is known, because the peer needs
    /// an address to send to.
    async fn advertise(&self, conn: u32) -> Result<(), String> {
        let Some(message) = self.audio().as_ref().map(AudioSession::advertisement) else {
            return Ok(());
        };
        self.held(conn)
            .await?
            .send(message)
            .await
            .map_err(|e| e.to_string())
    }

    /// The session was started with the process, before any room, so the microphone is heard
    /// already.
    async fn open_audio(&self) -> Result<(), String> {
        Ok(())
    }

    async fn link(
        &self,
        _conn: u32,
        peer: Uuid,
        candidates: Vec<SocketAddr>,
        origins: CandidateOrigins,
        link_key: String,
        advertised_just_now: bool,
    ) -> Result<(), String> {
        let name = named(&self.names(), peer);
        let mut audio = self.audio();
        let Some(session) = audio.as_mut() else {
            return Ok(());
        };
        if self.at_a_terminal {
            println!(
                "\nConnecting to {} ({} address candidate(s))...",
                Untrusted(&name),
                candidates.len()
            );
        }
        session
            .link(
                peer,
                &name,
                candidates,
                origins,
                link_key,
                advertised_just_now,
            )
            .map_err(|e| e.to_string())
    }

    async fn unlink(&self, peer: Uuid) -> Result<(), String> {
        if let Some(session) = self.audio().as_mut() {
            session.unlink(peer);
        }
        Ok(())
    }

    async fn relink(&self, from: Uuid, to: Uuid) -> Result<(), String> {
        if let Some(session) = self.audio().as_mut() {
            session.relink(from, to);
        }
        Ok(())
    }

    fn announce(&self, snapshot: &jamjam::network::room_session::Snapshot) {
        if snapshot.error_code == Some(RefusalCode::Replaced) {
            self.replaced.notify_one();
        }
    }
}

/// What one link looked like when it was asked about or ended
#[derive(Clone)]
struct LinkSummary {
    name: String,
    addr: Option<SocketAddr>,
    stats: ConnectionStats,
    peer_info: Option<PeerLatencyInfo>,
    playout: PlayoutStats,
    /// The play-out delay in force, after any adaptation
    delay_frames: u32,
    /// The delay their play-out buffer holds, in microseconds
    jitter_buffer_delay_us: u32,
    /// The periods the input and the output ran at, in microseconds, read
    /// while the devices were open (a closed device has none)
    os_periods_us: (Option<u32>, Option<u32>),
    /// How the link came up
    facts: LinkSnapshot,
}

impl LinkSummary {
    fn of(
        name: String,
        report: &audio_session::LinkReport,
        os_periods_us: (Option<u32>, Option<u32>),
    ) -> Self {
        Self {
            name,
            addr: report.remote_addr.read().ok().and_then(|addr| *addr),
            stats: report
                .stats
                .read()
                .ok()
                .and_then(|stats| stats.clone())
                .unwrap_or_default(),
            peer_info: report
                .latency_info
                .read()
                .ok()
                .and_then(|info| info.clone()),
            playout: report
                .playout
                .read()
                .map(|playout| *playout)
                .unwrap_or_default(),
            delay_frames: report.delay_frames.load(Ordering::SeqCst),
            jitter_buffer_delay_us: report.jitter_buffer_delay_us.load(Ordering::SeqCst),
            os_periods_us,
            facts: report
                .link_facts
                .read()
                .ok()
                .and_then(|facts| facts.as_ref().map(|facts| facts.snapshot()))
                .unwrap_or_default(),
        }
    }
}

/// The audio half of a session: the audio session of the core library, which the app runs
/// too, steered from the prompt.
///
/// Received audio takes the app's path - decoded on arrival, held in the play-out buffer,
/// concealed when a frame is missing, FEC-recovered where the preset sends FEC - so a problem
/// with jitter or loss sounds here the way it sounds in the app. And, as in
/// the app, there is a link to everyone in the room who has an address, what is played is the
/// mix of them and what is captured goes to each of them.
struct AudioSession {
    controls: Controls,
    /// The audio thread, which ends after [`Command::Stop`]
    thread: std::thread::JoinHandle<()>,
    settings: AudioSettings,
    /// Our key in the room, which each peer's key exchange is checked against
    identity: LinkIdentity,
    /// The candidates the room was told, with the addresses STUN saw the socket at since
    candidates: std::sync::Mutex<Vec<AddressCandidate>>,
    /// How many times the room was told an address it had not been told
    told_again: std::sync::atomic::AtomicU32,
    /// The router's forward of the audio port, which the room's addresses include; closed with
    /// the session
    port_mapping: Option<PortMapping>,
    /// The participants linked to, by the name the room knows them by
    names: HashMap<Uuid, String>,
    /// The links whose coming up has been told
    told_up: HashSet<Uuid>,
}

impl AudioSession {
    /// Binds the audio socket and starts the session on the devices, with no link yet.
    /// `identity` is our key in the room, which each peer's key exchange is checked against.
    ///
    /// With a `probe`, the bursts sent and the bursts played out are stamped on it.
    async fn start(
        settings: &AudioSettings,
        identity: LinkIdentity,
        probe: Option<Arc<BurstProbe>>,
    ) -> Result<Self> {
        // STUN is asked through the socket before anything reads it: the reply would be taken
        // for a datagram of a peer. One socket for the whole session, so every link shares
        // the address the room is told.
        let socket = bind_audio_std(0)?;
        let local_addr = socket.local_addr()?;
        info!("Local UDP socket: {}", local_addr);
        let Gathered {
            candidates,
            port_mapping,
            ..
        } = gather_candidates_on(&socket, settings.open_router_port)
            .await
            .unwrap_or(Gathered {
                candidates: Vec::new(),
                port_mapping: None,
                router: UpnpResult::Off,
            });
        info!("Gathered {} address candidates", candidates.len());

        let shared = Shared::new();
        shared
            .is_monitoring
            .store(settings.monitor, Ordering::SeqCst);
        let input_signal = match (
            settings.input_tone,
            settings.input_bursts,
            settings.input_noise,
        ) {
            (Some(frequency), _, _) => Some(InputSignal::Tone(frequency)),
            (None, true, _) => Some(InputSignal::Bursts),
            (None, false, true) => Some(InputSignal::Noise),
            (None, false, false) => None,
        };
        let Running {
            commands,
            started,
            thread,
        } = audio_session::start(
            Params {
                prepared_socket: socket,
                input_device_id: settings.input_device.clone(),
                output_device_id: settings.output_device.clone(),
                buffer_size: settings.frame_size,
                preset: settings.preset.clone(),
                sample_rate: settings.sample_rate,
                wasapi_mode: settings.wasapi_mode,
                transmit_channels: settings.transmit_channels,
                input_limiter: settings.input_limiter,
                output_limiter: settings.output_limiter,
                voice_priority: settings.voice_priority,
                input_channels: settings.input_channels,
                output_channels: settings.output_channels,
                input_signal,
                output_file: settings.output_file.clone(),
                probe,
            },
            &shared,
            |_| {},
        );
        match tokio::task::spawn_blocking(move || started.recv()).await? {
            Ok(Ok(())) => {}
            Ok(Err(reason)) => anyhow::bail!(reason),
            Err(_) => anyhow::bail!("the audio session ended before it started"),
        }

        Ok(Self {
            controls: Controls { shared, commands },
            thread,
            settings: settings.clone(),
            identity,
            candidates: std::sync::Mutex::new(candidates),
            told_again: std::sync::atomic::AtomicU32::new(0),
            port_mapping,
            names: HashMap::new(),
            told_up: HashSet::new(),
        })
    }

    /// What tells the room where to send audio
    fn advertisement(&self) -> SignalingMessage {
        let mut told = self.candidates.lock().unwrap_or_else(|e| e.into_inner());
        let seen = self
            .controls
            .shared
            .seen_mappings
            .read()
            .map(|seen| seen.clone())
            .unwrap_or_default();
        let merged = with_mappings_seen(&told, &seen);
        let addresses = |candidates: &[AddressCandidate]| -> Vec<SocketAddr> {
            candidates.iter().map(|c| c.address).collect()
        };
        if addresses(&merged) != addresses(&told) {
            self.told_again
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        *told = merged;
        SignalingMessage::UpdatePeerInfo {
            candidates: told.clone(),
            public_addr: told.first().map(|c| c.address),
        }
    }

    /// Whether STUN saw the socket at an address the room was not told
    fn address_moved(&self) -> bool {
        let told = self.candidates.lock().unwrap_or_else(|e| e.into_inner());
        let told: Vec<SocketAddr> = told.iter().map(|c| c.address).collect();
        !self.controls.shared.untold_mappings(&told).is_empty()
    }

    /// Opens an audio link to `peer`, racing `candidates`. It is set up on the audio thread;
    /// [`AudioSession::link_healths`] says how it went.
    fn link(
        &mut self,
        peer: Uuid,
        name: &str,
        candidates: Vec<SocketAddr>,
        origins: CandidateOrigins,
        link_key: String,
        advertised_just_now: bool,
    ) -> Result<()> {
        self.names.insert(peer, name.to_string());
        self.told_up.remove(&peer);
        self.controls
            .commands
            .send(Command::Link(Box::new(LinkTarget {
                peer,
                candidates,
                origins,
                link: (self.identity.clone(), link_key),
                advertised_just_now,
            })))
            .map_err(|_| anyhow::anyhow!("the audio session has ended"))
    }

    fn unlink(&mut self, peer: Uuid) {
        self.told_up.remove(&peer);
        let _ = self.controls.commands.send(Command::Unlink(peer));
    }

    fn relink(&mut self, from: Uuid, to: Uuid) {
        if let Some(name) = self.names.get(&from).cloned() {
            self.names.insert(to, name);
        }
        if self.told_up.remove(&from) {
            self.told_up.insert(to);
        }
        let _ = self.controls.commands.send(Command::Relink { from, to });
    }

    fn unlink_all(&mut self) {
        for (peer, _) in self.controls.shared.link_reports() {
            self.unlink(peer);
        }
    }

    /// How the audio link to each participant is doing
    fn link_healths(&self) -> Vec<(Uuid, LinkHealth)> {
        self.controls.shared.link_healths()
    }

    /// The names of the participants whose link has come up since this was last asked
    fn newly_connected(&mut self) -> Vec<String> {
        let mut names = Vec::new();
        for (peer, report) in self.controls.shared.link_reports() {
            let connected = matches!(report.state(), Some((state, _)) if state == "connected");
            if connected && self.told_up.insert(peer) {
                names.push(named(&self.names, peer));
            }
        }
        names
    }

    /// What each link looks like, one block of statistics per peer
    fn print_stats(&self) {
        let reports = summaries(
            &self.names,
            self.controls.shared.link_reports(),
            jamjam::audio::opened_ways().periods_us(),
        );
        if reports.is_empty() {
            println!("(no peer connected yet, nothing to measure)");
        }
        for report in &reports {
            print_link_stats(report, &self.settings);
        }
    }

    /// Adds what every link looks like now to what the session has seen
    fn sample_links(&self, observed: &mut Observed) {
        observed.restun_seen = self
            .controls
            .shared
            .seen_mappings
            .read()
            .map_or(0, |seen| seen.len());
        observed.restun_asked = self
            .controls
            .shared
            .restun_asked
            .load(std::sync::atomic::Ordering::Relaxed);
        observed.restun_answered = self
            .controls
            .shared
            .restun_answered
            .load(std::sync::atomic::Ordering::Relaxed);
        observed.restun_told_again = self.told_again.load(std::sync::atomic::Ordering::Relaxed);
        let links = summaries(
            &self.names,
            self.controls.shared.link_reports(),
            jamjam::audio::opened_ways().periods_us(),
        );
        for report in links {
            let series = observed.links.entry(report.name.clone()).or_default();
            if series.rtt_ms.len() >= MAX_SAMPLES_PER_LINK {
                continue;
            }
            if let Some(one_way) = report.stats.one_way {
                series.up_ms.push(one_way.up_ms);
                series.down_ms.push(one_way.down_ms);
            }
            if let Some(rtt) = report.stats.rtt_ms {
                series.rtt_ms.push(rtt);
                if report.peer_info.is_some() {
                    series
                        .end_to_end_ms
                        .push(breakdown_of(&report, &self.settings).roundtrip_total_ms);
                }
            }
        }
    }

    async fn finish(self, print: bool) -> Vec<LinkSummary> {
        let Self {
            controls,
            thread,
            settings,
            names,
            port_mapping,
            ..
        } = self;
        // Stopping closes the devices, and with them goes what they ran at
        let os_periods_us = jamjam::audio::opened_ways().periods_us();
        let _ = controls.commands.send(Command::Stop);
        let _ = tokio::task::spawn_blocking(move || thread.join()).await;
        if let Some(port_mapping) = port_mapping {
            port_mapping.close().await;
        }
        let reports = summaries(&names, controls.shared.ended_reports(), os_periods_us);
        if print {
            for report in &reports {
                print_link_stats(report, &settings);
            }
        }
        reports
    }
}

fn named(names: &HashMap<Uuid, String>, peer: Uuid) -> String {
    names
        .get(&peer)
        .cloned()
        .unwrap_or_else(|| peer.to_string())
}

fn summaries(
    names: &HashMap<Uuid, String>,
    reports: Vec<(Uuid, Arc<audio_session::LinkReport>)>,
    os_periods_us: (Option<u32>, Option<u32>),
) -> Vec<LinkSummary> {
    reports
        .into_iter()
        .map(|(peer, report)| LinkSummary::of(named(names, peer), &report, os_periods_us))
        .collect()
}

/// What this end holds of the link: the buffers and processing of the audio session on it
fn local_info_of(report: &LinkSummary, settings: &AudioSettings) -> LocalLatencyInfo {
    let mut local_info =
        LocalLatencyInfo::from_audio_config(settings.frame_size, settings.sample_rate, "pcm");
    local_info.set_jitter_buffer_ms(report.jitter_buffer_delay_us as f32 / 1000.0);
    let (input_us, output_us) = report.os_periods_us;
    local_info.set_os_periods_us(input_us, output_us);
    local_info
}

/// Where the time of the round trip over `report`'s link goes, as the stats print it
fn breakdown_of(report: &LinkSummary, settings: &AudioSettings) -> LatencyBreakdown {
    LatencyBreakdown::calculate(
        &local_info_of(report, settings),
        report.peer_info.as_ref(),
        report.stats.rtt_ms.unwrap_or(0.0),
        report.stats.jitter_ms,
    )
}

fn print_link_stats(report: &LinkSummary, settings: &AudioSettings) {
    let local_info = local_info_of(report, settings);
    print_session_stats(
        &report.stats,
        &local_info,
        report.peer_info.as_ref(),
        &report.playout,
        Some(&report.name),
    );
}

/// Sends one message, waits for a reply, and reports whether one came.
async fn run_single_message(
    backend: &CliBackend,
    rx_chat: &mut tokio::sync::mpsc::UnboundedReceiver<ChatLine>,
    message: &str,
    timeout_secs: u64,
) -> Result<()> {
    println!("📤 Sending: {}", message);
    backend.send_chat(message).await?;

    let deadline = Duration::from_secs(timeout_secs);
    let start = std::time::Instant::now();
    let mut received_response = false;
    println!("⏳ Waiting for response (timeout: {}s)...", timeout_secs);

    while start.elapsed() <= deadline {
        tokio::select! {
            Some(line) = rx_chat.recv() => {
                println!(
                    "📥 {}: {}",
                    Untrusted(&line.sender_name),
                    Untrusted(&line.content)
                );
                received_response = true;
                // A small window for anything that follows.
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            _ = tokio::time::sleep(Duration::from_millis(100)) => {}
        }
    }

    if !received_response {
        println!("⚠️  Timeout: no response received");
    }
    Ok(())
}

fn main() -> Result<()> {
    let runtime = tokio::runtime::Runtime::new().context("cannot start the async runtime")?;
    let result = runtime.block_on(run());
    // Dropping a runtime waits for every blocking thread it started, and the thread reading
    // stdin for the prompt only ends when stdin does. The session is over; whatever is left is
    // not worth waiting for.
    runtime.shutdown_background();
    result
}

async fn run() -> Result<()> {
    let cli = Cli::parse();

    let quiet = match cli.command {
        Commands::Serve { .. } => Level::WARN,
        _ => Level::INFO,
    };
    setup_logging(cli.verbose, quiet);

    match cli.command {
        Commands::Devices { action } => match action {
            DevicesAction::List => list_devices(),
            DevicesAction::Set { input, output } => set_devices(input, output)?,
        },
        Commands::Preset { action } => match action {
            PresetAction::List => list_presets()?,
            PresetAction::Use { name } => use_preset(&name)?,
        },
        Commands::CreateRoom {
            server,
            room_name,
            name,
            audio,
            run,
            chat_only,
        } => {
            run_room_session(
                server,
                RoomEntry::Create { room_name },
                name,
                audio.resolve()?,
                run,
                None,
                0,
                chat_only,
            )
            .await?;
        }
        Commands::JoinRoom {
            server,
            room,
            name,
            audio,
            message,
            timeout,
            run,
            chat_only,
        } => {
            run_room_session(
                server,
                RoomEntry::Join { room_id: room },
                name,
                audio.resolve()?,
                run,
                message,
                timeout,
                chat_only,
            )
            .await?;
        }
        Commands::Serve {
            server,
            listen,
            input_tone,
            output_file,
        } => {
            web::serve(
                server,
                listen,
                web::StandIns {
                    input_tone,
                    output_file,
                },
            )
            .await?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use jamjam::audio::AudioDeviceId;

    #[test]
    fn text_from_someone_else_is_printed_without_its_control_characters() {
        let name = "Mallory\u{1b}]52;c;ZWNobyBoaQ==\u{7}\u{1b}[2J\r\u{9b}x";
        let shown = Untrusted(name).to_string();
        assert!(!shown.chars().any(char::is_control), "{shown:?}");
        assert_eq!(
            shown,
            "Mallory\\u{1b}]52;c;ZWNobyBoaQ==\\u{7}\\u{1b}[2J\\u{d}\\u{9b}x"
        );
    }

    #[test]
    fn text_from_someone_else_cannot_reorder_or_hide_what_is_printed_after_it() {
        let name = "a\u{202E}b\u{2066}c\u{200B}d\u{FEFF}e\u{2060}f\u{2028}g\u{E0041}h\u{AD}i";
        assert_eq!(
            Untrusted(name).to_string(),
            "a\\u{202e}b\\u{2066}c\\u{200b}d\\u{feff}e\\u{2060}f\\u{2028}g\\u{e0041}h\\u{ad}i"
        );
    }

    #[test]
    fn text_from_someone_else_without_control_characters_is_printed_as_it_is() {
        let name = "Ålice 🎸 👩\u{200D}👩\u{200D}👧 \"quoted\" \\ 名前";
        assert_eq!(Untrusted(name).to_string(), name);
    }

    /// A session that is not running: the commands it is sent arrive on the returned receiver.
    fn controls() -> (Controls, std_mpsc::Receiver<Command>) {
        let (commands, sent) = std_mpsc::channel();
        (
            Controls {
                shared: Shared::new(),
                commands,
            },
            sent,
        )
    }

    /// The session commands are what make the CLI usable for debugging without
    /// a second window: they have to be recognised, act, and not be
    /// mistaken for chat.
    #[test]
    fn session_commands_are_recognised_and_act() {
        let (audio, sent) = controls();

        assert!(matches!(
            handle_input_line("/mute", Some(&audio)),
            Input::Handled
        ));
        assert!(
            audio.shared.is_muted.load(Ordering::SeqCst),
            "/mute should mute"
        );
        assert_eq!(sent.try_recv(), Ok(Command::SetMute(true)));

        assert!(matches!(
            handle_input_line("/unmute", Some(&audio)),
            Input::Handled
        ));
        assert!(
            !audio.shared.is_muted.load(Ordering::SeqCst),
            "/unmute should unmute"
        );
        assert_eq!(sent.try_recv(), Ok(Command::SetMute(false)));

        assert!(matches!(
            handle_input_line("/stats", Some(&audio)),
            Input::Stats
        ));
        assert!(matches!(
            handle_input_line("/help", Some(&audio)),
            Input::Handled
        ));
        assert!(matches!(
            handle_input_line("/quit", Some(&audio)),
            Input::Quit
        ));
    }

    /// Anything that is not a command is chat, and an unrecognised command is
    /// not sent to the room by accident.
    #[test]
    fn only_commands_are_intercepted() {
        let (audio, sent) = controls();

        match handle_input_line("hello everyone", Some(&audio)) {
            Input::Chat(text) => assert_eq!(text, "hello everyone"),
            _ => panic!("plain text should be chat"),
        }

        assert!(
            matches!(handle_input_line("/mutee", Some(&audio)), Input::Handled),
            "a mistyped command must not be broadcast as chat"
        );
        assert!(
            !audio.shared.is_muted.load(Ordering::SeqCst) && sent.try_recv().is_err(),
            "a mistyped command must not change anything"
        );
    }

    /// Muting is meaningless in a chat-only session; saying so beats silently
    /// setting a flag nothing reads.
    #[test]
    fn muting_without_audio_reports_that_there_is_nothing_to_mute() {
        assert!(matches!(handle_input_line("/mute", None), Input::Handled));
    }

    /// `/monitor` is the CLI's switch for hearing yourself; it has to reach the
    /// session the audio callbacks read, not just print a line.
    #[test]
    fn monitor_commands_switch_local_monitoring() {
        let (audio, sent) = controls();

        assert!(matches!(
            handle_input_line("/monitor", Some(&audio)),
            Input::Handled
        ));
        assert!(
            audio.shared.is_monitoring.load(Ordering::SeqCst),
            "/monitor should turn monitoring on"
        );
        assert_eq!(sent.try_recv(), Ok(Command::SetMonitoring(true)));

        assert!(matches!(
            handle_input_line("/unmonitor", Some(&audio)),
            Input::Handled
        ));
        assert!(
            !audio.shared.is_monitoring.load(Ordering::SeqCst),
            "/unmonitor should turn monitoring off"
        );
        assert_eq!(sent.try_recv(), Ok(Command::SetMonitoring(false)));
        assert!(
            !audio.shared.is_muted.load(Ordering::SeqCst),
            "monitoring is what you hear; it does not touch what is sent"
        );
    }

    fn settings() -> AudioSettings {
        AudioSettings {
            sample_rate: 48_000,
            frame_size: 128,
            input_device: None,
            output_device: None,
            preset: AudioPreset::Balanced,
            input_tone: None,
            input_bursts: false,
            input_noise: false,
            output_file: None,
            monitor: false,
            transmit_channels: 1,
            input_limiter: true,
            output_limiter: true,
            voice_priority: false,
            open_router_port: false,
            wasapi_mode: Default::default(),
            input_channels: (1, Some(2)),
            output_channels: (1, Some(2)),
        }
    }

    fn link(
        name: &str,
        addr: Option<&str>,
        packets_received: u64,
        frames_played: u64,
    ) -> LinkSummary {
        LinkSummary {
            name: name.to_string(),
            addr: addr.map(|addr| addr.parse().unwrap()),
            stats: ConnectionStats {
                packets_received,
                ..Default::default()
            },
            peer_info: None,
            playout: PlayoutStats {
                frames_played,
                ..Default::default()
            },
            delay_frames: 3,
            jitter_buffer_delay_us: 0,
            os_periods_us: (None, None),
            facts: LinkSnapshot::default(),
        }
    }

    /// The statistics at the end are made after the devices closed, so they go by what was
    /// read while the devices were open
    #[test]
    fn an_output_that_ran_at_a_longer_period_than_the_frame_is_counted_at_that_period_after_it_closed(
    ) {
        let settings = AudioSettings {
            frame_size: 64,
            sample_rate: 48_000,
            ..settings()
        };
        let mut link = link("ben", None, 0, 0);
        link.os_periods_us = (None, Some(2_000));

        let local_info = local_info_of(&link, &settings);

        assert_eq!(local_info.playback_buffer_ms, 2.0);
        assert!((local_info.capture_buffer_ms - 64.0 / 48.0).abs() < 1e-3);
    }

    #[test]
    fn a_session_that_asked_stun_again_reports_how_many_addresses_it_saw_and_how_often_it_told_the_room(
    ) {
        let observed = Observed {
            restun_seen: 2,
            restun_told_again: 1,
            restun_asked: 3,
            restun_answered: 2,
            ..Observed::default()
        };

        let report = session_report(&settings(), &[], Duration::ZERO, None, &observed);

        assert_eq!(report["restun"]["seen"], 2);
        assert_eq!(report["restun"]["told_again"], 1);
        assert_eq!(report["restun"]["asked"], 3);
        assert_eq!(report["restun"]["answered"], 2);
    }

    /// A session with a link to each of the others measured each of them. What a report of a
    /// room of two read - `peer`, `network`, `playout` - is the first one that came up, so the
    /// tools that read it go on reading the same thing; `peers` has all of them.
    #[test]
    fn a_session_linked_to_two_peers_reports_each_and_the_first_that_came_up_at_the_top() {
        let links = [
            link("never-up", None, 0, 0),
            link("ben", Some("192.0.2.2:5000"), 100, 90),
            link("cho", Some("192.0.2.3:6000"), 200, 190),
        ];

        let report = session_report(
            &settings(),
            &links,
            Duration::from_secs(5),
            None,
            &Observed::default(),
        );

        assert_eq!(report["peer"], "192.0.2.2:5000");
        assert_eq!(report["network"]["packets_received"], 100);
        assert_eq!(report["playout"]["frames_played"], 90);
        assert_eq!(report["playout"]["delay_frames"], 3);
        let peers = report["peers"].as_array().expect("a list of peers");
        let names: Vec<&str> = peers
            .iter()
            .map(|peer| peer["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["never-up", "ben", "cho"]);
        assert_eq!(peers[2]["network"]["packets_received"], 200);
        assert_eq!(peers[0]["addr"], serde_json::Value::Null);
    }

    /// What the report says of a link is the kind of address, never the address: the report
    /// leaves the machine in CI, and the participants are not to be found by it.
    #[test]
    fn a_link_is_reported_by_the_kind_of_its_address_and_how_it_came_up() {
        let mut linked = link("ben", Some("[2001:db8::2]:5000"), 100, 90);
        linked.facts = LinkSnapshot {
            route: Some(jamjam::network::LinkRoute::Public),
            route_confirmed: Some(true),
            connect_ms: Some(840),
            first_audio_ms: Some(30),
            route_moves: 2,
            ..LinkSnapshot::default()
        };
        linked.jitter_buffer_delay_us = 5_333;
        let mut observed = Observed::default();
        observed.connected_after.insert("ben".to_string(), 2.5);
        observed.links.insert(
            "ben".to_string(),
            LinkSeries {
                rtt_ms: vec![10.0, 12.0, 11.0],
                up_ms: vec![6.0, 7.0, 6.5],
                down_ms: vec![4.0, 5.0, 4.5],
                end_to_end_ms: vec![30.0, 32.0],
            },
        );

        let report = session_report(&settings(), &[linked], Duration::ZERO, None, &observed);

        let peer = &report["peers"][0];
        assert_eq!(peer["link"]["route"], "public");
        assert_eq!(peer["link"]["route_confirmed"], true);
        assert_eq!(peer["link"]["family"], "ipv6");
        assert_eq!(peer["link"]["connect_ms"], 840);
        assert_eq!(peer["link"]["route_moves"], 2);
        assert_eq!(peer["connected_after_seconds"], 2.5);
        assert_eq!(peer["buffer_ms"], 5.333);
        assert_eq!(peer["rtt_spread_ms"]["min"], 10.0);
        assert_eq!(peer["rtt_spread_ms"]["median"], 11.0);
        assert_eq!(peer["rtt_spread_ms"]["max"], 12.0);
        assert_eq!(peer["end_to_end_spread_ms"]["samples"], 2);
        assert_eq!(peer["one_way_spread_ms"]["up"]["median"], 6.5);
        assert_eq!(peer["one_way_spread_ms"]["down"]["median"], 4.5);
        assert!(
            !peer["link"].to_string().contains("2001:db8"),
            "the address is not in what is said of the link: {}",
            peer["link"]
        );
    }

    #[test]
    fn a_link_is_reported_with_why_it_runs_there_and_when_the_first_packets_went() {
        let mut linked = link("ben", Some("203.0.113.7:5000"), 100, 90);
        linked.facts = LinkSnapshot {
            route: Some(jamjam::network::LinkRoute::Public),
            route_confirmed: Some(false),
            route_reason: Some(jamjam::network::RouteReason::NoAnswerPublic),
            first_sent_unix_ms: Some(1_700_000_000_120),
            first_heard_unix_ms: Some(1_700_000_000_480),
            started_unix_ms: Some(1_700_000_000_000),
            advertised_before_link: true,
            opener_unix_ms: Some(1_700_000_000_050),
            candidates_lan: 1,
            candidates_public: 2,
            sent_to_other: 14,
            punch_tries: 2,
            punched_first: Some(false),
            ..LinkSnapshot::default()
        };

        let report = session_report(
            &settings(),
            &[linked],
            Duration::ZERO,
            None,
            &Observed::default(),
        );

        let facts = &report["peers"][0]["link"];
        assert_eq!(facts["route_reason"], "no_answer_public");
        assert_eq!(facts["first_sent_unix_ms"], 1_700_000_000_120_u64);
        assert_eq!(facts["first_heard_unix_ms"], 1_700_000_000_480_u64);
        assert_eq!(facts["started_unix_ms"], 1_700_000_000_000_u64);
        assert_eq!(facts["advertised_before_link"], true);
        assert_eq!(facts["opener_unix_ms"], 1_700_000_000_050_u64);
        assert_eq!(facts["candidates_lan"], 1);
        assert_eq!(facts["candidates_public"], 2);
        assert_eq!(facts["sent_to_other"], 14);
        assert_eq!(facts["punch_tries"], 2);
        assert_eq!(facts["punched_first"], false);
        assert!(
            !facts.to_string().contains("203.0.113"),
            "the address is not in what is said of the link: {facts}"
        );
    }

    #[test]
    fn when_nothing_was_sampled_the_spread_of_a_link_is_null() {
        let report = session_report(
            &settings(),
            &[link("ben", Some("192.0.2.2:5000"), 1, 1)],
            Duration::ZERO,
            None,
            &Observed::default(),
        );

        assert_eq!(report["peers"][0]["rtt_spread_ms"], serde_json::Value::Null);
        assert_eq!(report["peers"][0]["link"]["family"], "ipv4");
        assert_eq!(report["peers"][0]["link"]["route"], serde_json::Value::Null);
    }

    #[test]
    fn the_spread_of_the_samples_gives_the_minimum_the_median_the_95th_percentile_and_the_maximum()
    {
        let samples: Vec<f32> = (1..=100).map(|n| n as f32).collect();

        let spread = spread_json(&samples);

        assert_eq!(spread["samples"], 100);
        assert_eq!(spread["min"], 1.0);
        assert_eq!(spread["max"], 100.0);
        assert_eq!(spread["median"], 51.0);
        assert_eq!(spread["p95"], 95.0);
        assert!((spread["stdev"].as_f64().unwrap() - 28.866).abs() < 0.01);
    }

    #[test]
    fn a_session_nobody_linked_to_reports_no_peer_and_empty_counters() {
        let report = session_report(&settings(), &[], Duration::ZERO, None, &Observed::default());

        assert_eq!(report["peer"], serde_json::Value::Null);
        assert_eq!(report["network"]["packets_received"], 0);
        assert_eq!(report["playout"]["frames_played"], 0);
        assert_eq!(report["peers"], serde_json::json!([]));
    }

    #[test]
    fn monitoring_without_audio_reports_that_there_is_nothing_to_monitor() {
        assert!(matches!(
            handle_input_line("/monitor", None),
            Input::Handled
        ));
    }

    fn device(id: &str, name: &str) -> AudioDevice {
        AudioDevice {
            id: AudioDeviceId(id.to_string()),
            name: name.to_string(),
            supported_sample_rates: vec![48000],
            supported_channels: vec![2],
            is_default: false,
            is_asio: false,
            is_bluetooth: false,
        }
    }

    /// The app reads a saved device as an id and opens the device whose id it
    /// is. A name saved as it was typed matched no device when a session started.
    #[test]
    fn a_device_chosen_by_name_is_saved_as_its_id() {
        let available = vec![
            device("alsa:hw:0,0", "Built-in Audio"),
            device("alsa:hw:1,0", "USB Interface"),
        ];

        assert_eq!(
            resolve_device_choice("USB Interface", &available, "input").unwrap(),
            Some("alsa:hw:1,0".to_string())
        );
        assert_eq!(
            resolve_device_choice("alsa:hw:1,0", &available, "input").unwrap(),
            Some("alsa:hw:1,0".to_string())
        );
    }

    #[test]
    fn the_default_keyword_saves_no_choice() {
        let available = vec![device("alsa:hw:0,0", "Built-in Audio")];

        assert_eq!(
            resolve_device_choice("default", &available, "output").unwrap(),
            None
        );
    }

    #[test]
    fn a_device_the_machine_does_not_have_is_refused_naming_how_to_list_the_real_ones() {
        let available = vec![device("alsa:hw:0,0", "Built-in Audio")];

        let message = resolve_device_choice("Missing", &available, "input")
            .unwrap_err()
            .to_string();

        assert!(
            message.contains("Missing") && message.contains("devices list"),
            "got {message:?}"
        );
    }

    #[test]
    fn a_name_that_two_devices_share_is_refused_naming_their_ids() {
        let available = vec![device("alsa:hw:2,0", "Twin"), device("alsa:hw:3,0", "Twin")];

        let message = resolve_device_choice("Twin", &available, "output")
            .unwrap_err()
            .to_string();

        assert!(
            message.contains("alsa:hw:2,0") && message.contains("alsa:hw:3,0"),
            "got {message:?}"
        );
    }
}
