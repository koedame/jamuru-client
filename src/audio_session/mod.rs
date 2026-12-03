//! The audio session of a client: the devices, the thread that serves them, the send thread and
//! the audio links to the other participants. The app and the CLI run the same one; they differ
//! in who steers it and what they show of it.
//!
//! A session runs on a thread of its own, with its own current-thread runtime that carries the
//! network as well, at real-time priority. It is started with [`start`], steered with
//! [`Command`]s, and read through the [`Shared`] it publishes to. Opening a device, which a hung
//! driver can make take as long as it likes, is done off that thread (`audio::slot`).
//!
//! Performance optimizations for 32-sample buffers:
//! - Uses rtrb (real-time safe ring buffer) instead of tokio channels
//! - Zero allocation in audio callbacks
//! - Pre-allocated stereo conversion buffer

mod links;
mod run;
mod send;
mod shared;
pub mod socket_buffers;
mod stand_in;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc as std_mpsc;
use std::sync::Arc;
use std::thread::JoinHandle;

use uuid::Uuid;

use crate::audio::{AudioPreset, BurstProbe, WasapiMode};
use crate::network::{CandidateOrigins, LinkIdentity};

pub use shared::{BandwidthSnapshot, Flights, LinkReport, LinkReports, Shared, MAX_LINKS};

/// The `connection_error` of a link that was not made because the peer gave the server no key to
/// check its key exchange by: its app is too old. A code for the screen to recognise, not text.
pub const PEER_APP_TOO_OLD: &str = "peer_app_too_old";

/// A participant to open an audio link to
#[derive(Debug, Clone)]
pub struct LinkTarget {
    pub peer: Uuid,
    /// Their addresses, best first. All are raced, so one on the same network
    /// is reached directly instead of only through its public address.
    pub candidates: Vec<SocketAddr>,
    /// How each of them came to be published (a host address, what STUN saw, a port their router
    /// forwards). Says what the link rests on once it is up; not part of which link this is.
    pub origins: CandidateOrigins,
    /// Our key in the room and the key the server gave for them: with them
    /// the link is checked to be theirs (`Connection::verify_peer`). A peer
    /// the server gave no key for is not linked to.
    pub link: (LinkIdentity, Option<String>),
    /// This app told the room its address just before (it entered the room): they learn of it
    /// only now, so the first probe waits for them longer (`Connection::advertised_just_now`)
    pub advertised_just_now: bool,
}

impl PartialEq for LinkTarget {
    fn eq(&self, other: &Self) -> bool {
        let keys = |target: &Self| (target.link.0.public_key(), target.link.1.clone());
        self.peer == other.peer && self.candidates == other.candidates && keys(self) == keys(other)
    }
}

/// Commands sent to the audio thread
#[derive(Debug, PartialEq)]
pub enum Command {
    Stop,
    SetInputDevice(Option<String>),
    /// Capture 1 (mono) or 2 (stereo) channels from now on
    SetTransmitChannels(u32),
    /// Capture from these input device channels (1-based settings) from now on
    SetInputChannels(u32, Option<u32>),
    /// Play on these output device channels (1-based settings) from now on
    SetOutputChannels(u32, Option<u32>),
    SetOutputDevice(Option<String>),
    /// Hold what is sent at 0 dBFS, or stop doing so
    SetInputLimiter(bool),
    /// Hold what is played at 0 dBFS, or stop doing so
    SetOutputLimiter(bool),
    SetMute(bool),
    SetMonitoring(bool),
    SetMasterVolume(f32),
    SetLocalVolume(f32),
    SetLocalPan(i32),
    /// Rebuild the receive jitter buffer at a new depth
    SetJitterBufferFrames(u32),
    /// Resume probing on every link automatic recovery gave up on
    Reconnect,
    /// Open an audio link to a participant
    Link(Box<LinkTarget>),
    /// Close the audio link to a participant. The others go on.
    Unlink(Uuid),
    /// The participant `from` is the one now known as `to` (the room gave them a new id when
    /// they entered again): the link, and where their fader stands, go on under the new id.
    Relink {
        from: Uuid,
        to: Uuid,
    },
}

/// What is captured in place of an input device
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum InputSignal {
    /// A sine tone of this frequency in Hz
    Tone(f32),
    /// A short tone burst every 500 ms, whose round trip a [`BurstProbe`] times
    Bursts,
    /// White noise, which an encoder cannot pack tightly, so the app sends as much as a dense
    /// instrument does (a line's rate limit is only in the way when the app sends that much)
    Noise,
}

/// What a session is started with
pub struct Params {
    /// The socket every link goes through, the one whose address the room was told
    pub prepared_socket: std::net::UdpSocket,
    /// Id of the device to capture from, as the app saves it (`None`: the system default)
    pub input_device_id: Option<String>,
    /// Id of the device to play to (`None`: the system default)
    pub output_device_id: Option<String>,
    pub buffer_size: u32,
    pub preset: AudioPreset,
    pub sample_rate: u32,
    /// How a WASAPI device is opened (Windows)
    pub wasapi_mode: WasapiMode,
    /// How many channels are sent: 1 (mono) or 2 (stereo)
    pub transmit_channels: u32,
    /// Whether what is sent is held at 0 dBFS
    pub input_limiter: bool,
    /// Whether what is played is held at 0 dBFS
    pub output_limiter: bool,
    /// Whether the audio packets are marked as voice
    pub voice_priority: bool,
    /// Which channels of a multi-channel interface are read (1-based)
    pub input_channels: (u32, Option<u32>),
    /// Which channels of a multi-channel interface are played on (1-based)
    pub output_channels: (u32, Option<u32>),
    /// Stand-in for the input device, to run where there is no sound card
    pub input_signal: Option<InputSignal>,
    /// Stand-in for the output device: the file what would be played is written to (raw 32-bit
    /// float, little-endian, stereo interleaved)
    pub output_file: Option<PathBuf>,
    /// Stamps the bursts sent and the bursts played out, to time the round trip
    pub probe: Option<Arc<BurstProbe>>,
}

/// A session that was started
pub struct Running {
    /// Where the commands go
    pub commands: std_mpsc::Sender<Command>,
    /// Says whether the session could open what it needs: `Ok` once it has, the reason once it
    /// could not. A session that failed to start has ended.
    pub started: std_mpsc::Receiver<Result<(), String>>,
    /// The audio thread. Ends after [`Command::Stop`].
    pub thread: JoinHandle<()>,
}

/// Starts an audio session on a thread of its own, with no links yet.
///
/// `shared` is marked active before the thread is spawned, and cleared by it as the very last
/// thing it does. `on_end` is told how the session ended, on that thread, before the links are
/// forgotten.
pub fn start(
    params: Params,
    shared: &Shared,
    on_end: impl FnOnce(&Result<(), String>) + Send + 'static,
) -> Running {
    let (commands, cmd_rx) = std_mpsc::channel::<Command>();
    let (ready_tx, started) = std_mpsc::channel::<Result<(), String>>();
    let shared = shared.clone();

    // Mark as active BEFORE spawning the thread to avoid a race condition
    shared.is_active.store(true, Ordering::SeqCst);

    let thread = std::thread::spawn(move || {
        // Set real-time priority immediately upon thread start
        crate::audio::priority::set_current_thread_realtime_priority("session");

        // Create tokio runtime for this thread
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("Failed to create tokio runtime");

        rt.block_on(async move {
            let result = run::run(params, cmd_rx, &shared, &ready_tx).await;
            if let Err(e) = &result {
                let _ = ready_tx.send(Err(e.clone()));
            }
            on_end(&result);
            // What was heard in the room ended with the session
            shared.recorder.session_ended();
            // The links ended with the session
            if let Ok(mut links) = shared.links.write() {
                links.clear();
            }
            shared.is_active.store(false, Ordering::SeqCst);
        });
    });

    Running {
        commands,
        started,
        thread,
    }
}
