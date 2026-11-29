/**
 * Tauri IPC wrapper functions
 *
 * Provides typed interfaces for communicating with the Rust backend.
 */

import { invoke } from "./invoke";

/**
 * Someone else in the room. Their addresses stay in the backend.
 */
export interface Participant {
  id: string;
  name: string;
  /**
   * What their app can do beyond the base protocol ("peer_message": it takes
   * messages from other apps). Empty for an app or server that predates it.
   */
  features?: string[];
  /**
   * The room no longer lists them but their audio still arrives. They stay in the list, with
   * a fader, for as long as they are heard. Absent from an app that predates it.
   */
  departed?: boolean;
}

/**
 * Reaction on a chat message
 */
export interface Reaction {
  /** The emoji used for this reaction */
  emoji: string;
  /** List of user IDs who reacted with this emoji */
  user_ids: string[];
  /** Total count of this reaction */
  count: number;
}

/**
 * Chat message from signaling
 */
export interface ChatMessage {
  id: string;
  sender_id: string;
  sender_name: string;
  content: string;
  timestamp: number;
  is_system: boolean;
  /**
   * "join"/"leave" for a system message representing that room event, else null.
   * System messages carry no text (`content` is empty): the UI renders the
   * sentence from this and `sender_name`, so it follows the UI language.
   */
  system_kind: SystemKind | null;
  /** For a settings help line: who helped (`sender_name` is who was helped) */
  helper_name?: string | null;
  /** For "settings_help_changed": the setting that changed, as a SettingChange names it */
  setting?: string | null;
  /** Reactions on this message */
  reactions?: Reaction[];
}

/** What a system chat line is about */
export type SystemKind =
  | "join"
  | "leave"
  | "settings_help_started"
  | "settings_help_changed"
  | "settings_help_ended"
  | "recording_started"
  | "recording_stopped";

// ============================================================================
// Helping with settings
// ============================================================================

/** Which side of a help this app is on */
export type HelpRole = "helper" | "helped";

/**
 * Why a help ended: this app stopped it, the peer did, the peer left, or it
 * sat idle so long that this app (the helped one) ended it
 */
export type HelpEndReason = "stopped" | "peer_stopped" | "peer_left" | "timed_out";

/**
 * Why the app being helped did not apply a change, as the closed set of
 * reasons its `settings_change` answers with (the error's `message`).
 */
export type HelpRefusal = "device_gone" | "invalid_value" | "unavailable";

/**
 * Something about helping with settings to show. Peer ids are the room's
 * participant ids.
 */
export type HelpEvent =
  | { type: "asked"; peer: string; peer_name: string }
  | { type: "taken"; peer: string; peer_name: string }
  | { type: "started"; role: HelpRole; peer: string; peer_name: string }
  | { type: "declined"; role: HelpRole; peer: string; busy: boolean }
  | { type: "ended"; role: HelpRole; peer: string; reason: HelpEndReason };

/** The feature an app announces when it can take part in settings help */
export const PEER_MESSAGE_FEATURE = "peer_message";

/** Ask `peerId` to help with this app's audio settings */
export async function settingsHelpAsk(connId: number, peerId: string): Promise<void> {
  return invoke("settings_help_ask", { connId, peerId });
}

/**
 * Answer `peerId`'s ask for help with their settings - the one the user was
 * shown. Yes tells them to start; no tells them it is not a good time.
 */
export async function settingsHelpAnswer(connId: number, peerId: string, accept: boolean): Promise<void> {
  return invoke("settings_help_answer", { connId, peerId, accept });
}

/** Start the help with `peerId`, who said yes to this app's ask */
export async function settingsHelpBegin(connId: number, peerId: string): Promise<void> {
  return invoke("settings_help_begin", { connId, peerId });
}

/** Stop helping ("helper") or being helped ("helped") */
export async function settingsHelpStop(connId: number, role: HelpRole): Promise<void> {
  return invoke("settings_help_stop", { connId, role });
}

/** Who a helper's window is helping */
export interface HelpWindowInfo {
  peer_name: string;
}

/** Who this window helps; rejects in a window that helps no one */
export async function helpWindowInfo(): Promise<HelpWindowInfo> {
  return invoke("help_window_info");
}

/** Heard with a {@link HelpEntry} each time the help does something */
export const HELP_LOG_EVENT = "help:log";

/** Heard with `{ remaining_ms }`: how long until a help that sits idle ends by itself */
export const HELP_REMAINING_EVENT = "help:remaining";

/** Heard by the main window when the log window's Stop was pressed */
export const HELP_STOP_REQUESTED_EVENT = "help:stop-requested";
/** The record of the help began, ended or was cleared: read it again */
export const HELP_RECORD_CHANGED_EVENT = "help:record-changed";

/** One line of what a help did; `at_ms` is milliseconds since the Unix epoch */
export type HelpEntry = { at_ms: number } & (
  | { kind: "started" }
  | { kind: "setting_changed"; setting: string }
  | { kind: "muted" }
  | { kind: "unmuted" }
  | { kind: "restored" }
);

/** What a help did: the one going on, or the last one that ended */
export interface HelpRecord {
  helper_name: string;
  entries: HelpEntry[];
  /** The settings it changed, by name, each once */
  changed: string[];
  active: boolean;
  /** Until it ends for lack of anything being done; null once it is over */
  remaining_ms: number | null;
  /** Whether the settings can be put back as they were before it */
  can_undo: boolean;
}

/** What putting the settings back did */
export interface HelpUndoResult {
  restored: string[];
  failed: { setting: string; reason: HelpRefusal }[];
}

/** What the help in progress, or the last one, did; null when there has been none */
export async function helpRecordGet(): Promise<HelpRecord | null> {
  return invoke("help_record_get");
}

/** Put the audio settings back as they were before the last help */
export async function helpUndo(): Promise<HelpUndoResult> {
  return invoke("help_undo");
}

/** Done with the record of the last help: forget it */
export async function helpRecordDismiss(): Promise<void> {
  return invoke("help_record_dismiss");
}

/** Open the window that shows what the help did, or bring it forward */
export async function helpLogWindowOpen(): Promise<void> {
  return invoke("help_log_window_open");
}

/** Ask the main window to stop the help (the log window cannot emit events itself) */
export async function helpStopRequest(): Promise<void> {
  return invoke("help_stop_request");
}

/** One part of the screen and a place in it, from 0 to 1 across and down the part */
export interface PresenceTarget {
  /** The part's name; reads the same on both screens (`presence.ts`) */
  id: string;
  x: number;
  y: number;
}

/** Where one person of a settings help is looking: the part under the pointer and the part with the focus */
export interface Presence {
  hover: PresenceTarget | null;
  focus: PresenceTarget | null;
  /** Whether the helper has the settings panel open; only the helper says it */
  panel?: boolean;
}

/** Whether the helped app's screen took what the helper sent */
export interface PresenceAck {
  delivered: boolean;
}

/** What the helped app's screen hears of the helper's presence */
export const HELP_PRESENCE_FROM_HELPER = "help:presence-in";

/** What the helper's window hears of the helped person's presence */
export const HELP_PRESENCE_FROM_HELPED = "help:presence";

/** The helper's window tells the helped app where it is looking (goes through the relay) */
export async function helpPresence(presence: Presence): Promise<PresenceAck> {
  return invoke("help_presence", { presence });
}

/** The helped app's screen tells the helper's window where it is looking */
export async function helpPresencePublish(presence: Presence): Promise<void> {
  return invoke("help_presence_publish", { presence });
}

/** What this build is and what it runs on (coarse facts only; no machine or user names) */
export interface AppEnvironment {
  app_version: string;
  /** "release", "beta", "e2e" or "dev" (a debug build) */
  build: string;
  os: string;
  arch: string;
  os_version: string | null;
  ram_gb: number | null;
  audio_host: string;
}

export async function appEnvironment(): Promise<AppEnvironment> {
  return invoke("app_environment");
}

// ============================================================================
// The session: connecting, entering and leaving a room
// ============================================================================

/** How far the app has got. */
export type SessionPhase =
  | "connecting_server"
  | "server_connected"
  | "creating"
  | "joining"
  | "connected"
  | "error";

/** The room this app is in. */
export interface SessionRoom {
  room_id: string;
  /** The code others can join with. Empty from a server that reports none. */
  invite_code: string;
  /** This app's id in the room */
  peer_id: string;
  /** The name this app joined with */
  peer_name: string;
  participants: Participant[];
}

/** The whole session at one moment. The backend owns it; the screen draws it. */
export interface SessionSnapshot {
  /** Rises with every change, so an old snapshot heard after a newer one can be told */
  revision: number;
  phase: SessionPhase;
  /** The connection the room's commands (chat, help) are addressed to; null with no server connection */
  connection_id: number | null;
  /** The invite code of the room the server offers for trying a connection, or null when it offers none */
  test_room_invite_code: string | null;
  joining_code: string | null;
  /** Why `phase` is "error" */
  error: string | null;
  room: SessionRoom | null;
  /** Getting the signaling connection back after it dropped in a room */
  signaling_reconnect: "idle" | "reconnecting" | "failed";
  signaling_reconnect_error: string | null;
  /** The participants there is an audio link to, in the order the links were opened */
  streaming_peer_ids: string[];
  /** The first of `streaming_peer_ids`: in a room of two, the participant the audio goes to */
  streaming_peer_id: string | null;
}

/** Event the backend sends with the new snapshot whenever the session changes */
export const SESSION_CHANGED = "session:changed";

/** Event carrying something about helping with settings that the screen shows */
export const SESSION_SETTINGS_HELP = "session:settings-help";

/** The session as it is */
export async function sessionGet(): Promise<SessionSnapshot> {
  return invoke("session_get");
}

/**
 * Drop the connection there is and connect to the server again from scratch.
 * The server is the one in the config file, otherwise the build's default.
 * Returns when the connection is made or has failed.
 */
export async function sessionConnect(): Promise<SessionSnapshot> {
  return invoke("session_connect");
}

/** Create a room and enter it */
export async function sessionCreate(): Promise<SessionSnapshot> {
  return invoke("session_create");
}

/**
 * Join the room `code` names: an invite code, or a room id from a link.
 * The name is the one in the settings. With `muted`, the microphone is
 * muted from the moment of entering, until the person unmutes it.
 */
export async function sessionJoin(
  code: string,
  options: { muted?: boolean } = {}
): Promise<SessionSnapshot> {
  return invoke("session_join", { code, ...options });
}

/** Leave the room and go back to the room list */
export async function sessionLeave(): Promise<SessionSnapshot> {
  return invoke("session_leave");
}

// ============================================================================
// Recording the room
// ============================================================================

/** How a recording that ended came to an end */
export type RecordingEndedBy = "stopped" | "session_ended" | "size_limit" | "write_failed";

/** A recording that ended. Files are named, not given as paths. */
export interface RecordingEnded {
  /** A new number for each recording that ends */
  id: number;
  file_name: string;
  /** The microphone's file, if it was recorded on its own */
  self_file_name: string | null;
  seconds: number;
  /** Stereo frames missing from the file because the disk writer fell behind */
  dropped_frames: number;
  ended_by: RecordingEndedBy;
  /** What went wrong, for "write_failed" */
  error: string | null;
}

/** How the recording is doing */
export interface RecordingStatus {
  recording: boolean;
  seconds: number;
  dropped_frames: number;
  file_name: string | null;
  /** The latest recording that ended, until the next one starts */
  last: RecordingEnded | null;
  /** The participants who say they record the room, by id */
  peers: string[];
}

/** Start recording what the person hears; with `withSelf`, their microphone too, in a file of its own */
export async function recordingStart(withSelf: boolean): Promise<RecordingStatus> {
  return invoke("recording_start", { withSelf });
}

/** Stop the recording, if one runs */
export async function recordingStop(): Promise<RecordingStatus> {
  return invoke("recording_stop");
}

/** How the recording is doing */
export async function recordingStatus(): Promise<RecordingStatus> {
  return invoke("recording_status");
}

/** Open the folder the recordings are in */
export async function recordingOpenFolder(): Promise<void> {
  return invoke("recording_open_folder");
}

/** Whose beat the recorded and streamed voices are lined up to */
export type AlignmentReference = { kind: "nobody" | "self" } | { kind: "peer"; peer: string };

/** What the screen changes about the lining up of voices; what it leaves out stays */
export interface AlignmentChange {
  on?: boolean;
  reference?: AlignmentReference;
  /** Held back on every voice, in ms */
  extra_ms?: number;
  /** A correction by hand for this app's own voice, in ms */
  own_manual_ms?: number;
  /** A correction by hand for one participant: their id and the ms */
  manual?: [string, number];
}

/** How one participant's voice is held back, and from what */
export interface AlignmentVoice {
  peer: string;
  /** `null` when the voice is left out of the lining up */
  delay_ms: number | null;
  to_me_ms: number | null;
  from_reference_ms: number | null;
  device_ms: number | null;
  manual_ms: number;
}

/** How the recorded and streamed voices are lined up in time */
export interface AlignmentStatus {
  on: boolean;
  reference: "nobody" | "self" | "peer";
  reference_peer: string | null;
  extra_ms: number;
  own_manual_ms: number;
  own_delay_ms: number | null;
  latest_ms: number | null;
  voices: AlignmentVoice[];
}

/** Change how the recorded and streamed voices are lined up in time (what the person hears is not touched) */
export async function alignmentSet(change: AlignmentChange): Promise<AlignmentStatus> {
  return invoke("alignment_set", { change });
}

/** How the recorded and streamed voices are lined up now */
export async function alignmentStatus(): Promise<AlignmentStatus> {
  return invoke("alignment_status");
}

/** Try again to get the signaling connection back and rejoin the room, after every attempt failed */
export async function sessionReconnect(): Promise<SessionSnapshot> {
  return invoke("session_reconnect");
}

/**
 * Add a reaction to a chat message
 * @param messageId ID of the message to react to
 * @param emoji Emoji to add as reaction
 * @returns Updated chat message
 */
export async function signalingAddReaction(
  messageId: string,
  emoji: string
): Promise<ChatMessage> {
  return invoke("signaling_add_reaction", { messageId, emoji });
}

/**
 * Remove a reaction from a chat message
 * @param messageId ID of the message
 * @param emoji Emoji to remove
 * @returns Updated chat message
 */
export async function signalingRemoveReaction(
  messageId: string,
  emoji: string
): Promise<ChatMessage> {
  return invoke("signaling_remove_reaction", { messageId, emoji });
}

/**
 * Toggle a reaction on a chat message
 * If the user already reacted with this emoji, removes it.
 * Otherwise, adds the reaction.
 * @param messageId ID of the message
 * @param emoji Emoji to toggle
 * @returns Updated chat message
 */
export async function signalingToggleReaction(
  messageId: string,
  emoji: string
): Promise<ChatMessage> {
  return invoke("signaling_toggle_reaction", { messageId, emoji });
}

// ============================================================================
// Audio Device API
// ============================================================================

/**
 * Audio device information
 */
export interface AudioDeviceInfo {
  id: string;
  name: string;
  supported_sample_rates: number[];
  supported_channels: number[];
  is_default: boolean;
  is_asio: boolean;
  is_bluetooth: boolean;
}

// ============================================================================
// Audio Settings API
// ============================================================================

/**
 * A left/right pair of 1-based device channels
 */
export interface ChannelPair {
  left: number;
  /** null for mono */
  right: number | null;
}

/**
 * The audio settings in effect, with the choices on offer.
 * Also the payload of the `audio:config-changed` event every window hears
 * after a change, whoever made it.
 */
export interface AudioSettings {
  /** Counts up with every change; a newer one replaces an older one, never the reverse */
  revision: number;
  input_devices: AudioDeviceInfo[];
  output_devices: AudioDeviceInfo[];
  /** The chosen input device; null means the system default */
  input_device_id: string | null;
  /** The chosen output device; null means the system default */
  output_device_id: string | null;
  /** Channels the input device in use offers; null when it does not say */
  input_channel_count: number | null;
  /** Channels the output device in use offers; null when it does not say */
  output_channel_count: number | null;
  input_channels: ChannelPair;
  output_channels: ChannelPair;
  transmit_channels: number;
  /** Whether what is sent is held at 0 dBFS */
  input_limiter: boolean;
  /** Whether what is played is held at 0 dBFS */
  output_limiter: boolean;
  buffer_size: number;
  buffer_sizes: number[];
  sample_rate: number;
  sample_rates: SampleRateInfo[];
  /**
   * How a WASAPI device is opened, with what each way would do for the
   * devices in use (Windows). Absent where no device on offer is a
   * WASAPI one.
   */
  wasapi?: WasapiSettings | null;
}

/**
 * How a WASAPI device is opened. "shared" is the standard shared mode,
 * "low_latency" the shared mode at the smallest period the driver offers,
 * "exclusive" takes the device for the app alone.
 */
export type WasapiMode = "shared" | "low_latency" | "exclusive";

/** Whether a way of opening suits the devices in use. "unavailable" does not open them. */
export type WasapiVerdict = "recommended" | "not_recommended" | "unavailable";

/** Why a way of opening got its verdict */
export type WasapiReason =
  /** Standard: no faster way opens these devices */
  | "nothing_faster"
  /** Standard: a faster way opens these devices */
  | "faster_available"
  /** Low latency: the driver offers a shorter period than the standard one */
  | "shorter_period"
  /** Low latency or exclusive: the device's smallest period that way is the standard one */
  | "same_period"
  /** Low latency or exclusive: a shorter period, but a frame of the buffer is longer than the standard period */
  | "buffer_longer"
  /** Low latency: the system has no low-latency shared mode */
  | "no_low_latency_mode"
  /** Exclusive: the devices open in exclusive mode */
  | "opens_exclusively"
  /** Exclusive: a device has no format it opens in exclusive mode */
  | "no_exclusive_format"
  /** Exclusive: Windows does not let apps take a device exclusively (a setting in the device's properties) */
  | "exclusive_not_allowed"
  /** What a device offers could not be read; choosing the way tries it */
  | "unknown";

/** What one way of opening would do with the devices in use */
export interface WasapiModeAdvice {
  mode: WasapiMode;
  verdict: WasapiVerdict;
  reason: WasapiReason;
  /** The period the input would run at, in microseconds; null when not known or not a WASAPI device */
  input_period_us: number | null;
  /** The period the output would run at, as input_period_us */
  output_period_us: number | null;
}

export interface WasapiSettings {
  /** The way chosen */
  mode: WasapiMode;
  advice: {
    /** false when neither device is a WASAPI one (both are ASIO drivers); modes is then empty */
    applies: boolean;
    /** One per way: shared, low_latency, exclusive */
    modes: WasapiModeAdvice[];
  };
}

/** Which channel of a left/right pair */
export type ChannelSide = "left" | "right";

/**
 * One change to the audio settings, named by its setting. A channel change
 * sets one side of the pair; `channel: null` on the right side is mono.
 */
export type SettingChange =
  | { setting: "input_device"; device_id: string }
  | { setting: "output_device"; device_id: string }
  | { setting: "input_channel"; side: ChannelSide; channel: number | null }
  | { setting: "output_channel"; side: ChannelSide; channel: number | null }
  | { setting: "transmit_channels"; count: number }
  | { setting: "input_limiter"; enabled: boolean }
  | { setting: "output_limiter"; enabled: boolean }
  | { setting: "buffer_size"; samples: number }
  | { setting: "sample_rate"; hz: number }
  | { setting: "wasapi_mode"; mode: WasapiMode }
  | { setting: "preset"; preset: AudioPresetId };

/** Event every window hears after an audio setting changed */
export const AUDIO_SETTINGS_CHANGED = "audio:config-changed";

/** Event every window hears when a device delay measurement ended with a figure */
export const DEVICE_DELAY_MEASURED = "audio:delay-measured";

/** The delay kept for the devices selected now (`src-tauri/src/delay.rs`) */
export interface DeviceDelayFigure {
  delay_ms: number;
  spread_ms: number;
  stability: "steady" | "slightly_shaky" | "shaky";
  /** Long enough to look at the device settings again */
  needs_review: boolean;
  /** Unix seconds */
  measured_at: number;
}

export type DeviceDelayFailure = "no_sound" | "unsteady" | "too_long" | "no_stream" | "timed_out";

/** Where the device delay measurement is */
export interface DeviceDelayStatus {
  /** Whether an audio session is running (the sound is played through its streams) */
  session_running: boolean;
  running: boolean;
  stimulus: "clicks" | "tone" | null;
  step: number | null;
  steps: number;
  failure: DeviceDelayFailure | null;
  figure: DeviceDelayFigure | null;
  /** The delays the others in the room told, in ms, by id */
  peers: Record<string, number>;
}

/** Start measuring the delay of the devices the session runs on */
export async function delayMeasureStart(): Promise<void> {
  return invoke("delay_measure_start");
}

/** Stop the measuring under way */
export async function delayMeasureCancel(): Promise<void> {
  return invoke("delay_measure_cancel");
}

/** Where the measuring is, and the figure for the devices selected now */
export async function delayMeasureStatus(): Promise<DeviceDelayStatus> {
  return invoke("delay_measure_status");
}

/** The menu bar asks the main window's screen to do something; the payload names it (`src-tauri/src/menu.rs`). */
export const MENU_ACTION = "menu:action";

/**
 * Get the audio settings in effect, with the devices and values on offer
 */
export async function settingsGet(): Promise<AudioSettings> {
  return invoke("settings_get");
}

/**
 * Change one audio setting. The saved config and a running session both
 * follow, and every window hears about it.
 * @returns The settings now in effect
 */
export async function settingsChange(change: SettingChange): Promise<AudioSettings> {
  return invoke("settings_change", { change });
}

// ============================================================================
// Streaming API
// ============================================================================

/**
 * Connection quality band as classified by the core library
 *
 * good: RTT < 30ms and loss < 1%
 * fair: RTT < 100ms and loss < 5%
 * poor: RTT >= 100ms or loss >= 5%
 */
export type ConnectionQualityBand = 'good' | 'fair' | 'poor';

/**
 * Whether the measured link carries what the preset needs
 *
 * sufficient: at least 20% more than required
 * marginal: enough, but under 20% of headroom
 * insufficient: less than required
 * no_signal: the interval measured zero bytes - nothing is arriving from the
 * peer at all, which is not the same as a narrow link
 */
export type BandwidthStatus = 'sufficient' | 'marginal' | 'insufficient' | 'no_signal';

/**
 * Whether the audio to the peer is encrypted
 *
 * negotiating: the keys are being agreed, which takes a moment after connecting
 */
export type AudioEncryption = 'encrypted' | 'negotiating';

/**
 * The `connection_error` of a link that was never made because the peer's app is older than
 * the signed key exchange: it gave the server no key to check it by. Trying again cannot help.
 */
export const PEER_APP_TOO_OLD = 'peer_app_too_old';

/**
 * Network statistics
 */
export interface NetworkStats {
  /** Round-trip time in milliseconds, or null before the first sample arrives */
  rtt_ms: number | null;
  /** Jitter in milliseconds */
  jitter_ms: number;
  /** Packet loss percentage (0-100) */
  packet_loss_percent: number;
  /**
   * Connection quality band, classified in the core library,
   * or null before the first RTT sample arrives.
   *
   * Do not re-derive this from rtt_ms and packet_loss_percent: the thresholds
   * are defined once, in `src/network/quality.rs`.
   */
  quality: ConnectionQualityBand | null;
  /** Measured throughput in bits per second, 0 before the first measurement */
  measured_bps: number;
  /** Bits per second the current preset needs in one direction */
  required_bps: number;
  /**
   * Whether the link carries what the preset needs, or null before measurement.
   *
   * A warning signal only: bitrate adaptation needs a variable-rate codec, and
   * no preset uses one.
   */
  bandwidth_status: BandwidthStatus | null;
  /** Connection uptime in seconds */
  uptime_seconds: number;
  /** Total packets sent */
  packets_sent: number;
  /** Total packets received */
  packets_received: number;
  /** Whether the audio to the peer is encrypted */
  encryption: AudioEncryption;
  /** Total bytes sent */
  bytes_sent: number;
  /** Total bytes received */
  bytes_received: number;
}

/**
 * Latency component breakdown
 */
export interface LatencyComponent {
  /** Component name */
  name: string;
  /** Latency in milliseconds */
  ms: number;
  /** Additional info (e.g., "128 samples @ 48000 Hz") */
  info: string | null;
}

/**
 * Detailed latency breakdown
 */
export interface DetailedLatency {
  /** Upstream components (self -> peer) */
  upstream: LatencyComponent[];
  /** Upstream total in ms */
  upstream_total_ms: number;
  /** Downstream components (peer -> self) */
  downstream: LatencyComponent[];
  /** Downstream total in ms */
  downstream_total_ms: number;
  /** Round-trip total in ms */
  roundtrip_total_ms: number;
}

/**
 * Audio quality metrics
 */
export interface AudioQuality {
  /** Number of buffer underruns (audio glitches due to CPU/scheduling) */
  underrun_count: number;
  /** Frames the limiter on what is sent brought down this session */
  input_limited_frames: number;
  /** Frames the limiter on what is played brought down this session */
  output_limited_frames: number;
  /** Times the play-out delay was adjusted automatically */
  delay_adjustments: number;
  /** The play-out delay in ms that the latest adjustment left the adjusted link with */
  adjusted_delay_ms: number;
}

/**
 * Peer audio configuration
 */
export interface PeerAudioInfo {
  /** Peer's sample rate in Hz */
  sample_rate: number;
  /** Peer's frame size in samples */
  frame_size: number;
  /** Peer's codec name */
  codec: string;
  /** Whether resampling is needed (peer sample rate != local sample rate) */
  needs_resampling: boolean;
  /** Peer's transmit channel count (1 = mono, 2 = stereo) */
  channel_count: number;
  /** Peer's capture buffer latency in milliseconds */
  capture_buffer_ms: number;
  /** Peer's playback buffer latency in milliseconds */
  playback_buffer_ms: number;
  /** Peer's current jitter buffer delay in milliseconds */
  jitter_buffer_ms: number;
}

/** The audio link to one participant */
export interface PeerLinkStatus {
  /** The participant's id in the room */
  peer_id: string;
  /**
   * Connection state: "connecting" | "checkingconnectivity" |
   * "connected" | "reconnecting" | "failed"
   */
  connection_state: string | null;
  /** Why the link failed, when connection_state is "failed" and the reason is known */
  connection_error: string | null;
  /** Network statistics, once the link is up */
  network: NetworkStats | null;
  /** Detailed latency breakdown, once the link is up */
  latency: DetailedLatency | null;
  /** Their audio configuration */
  peer_audio: PeerAudioInfo | null;
  /** Level of what is played of them, after their fader (0-100) */
  level: number;
  /** The buffer their audio is played from */
  buffer: PeerBuffer;
  /** Set while nothing arrives from them and they have not left */
  dropout: PeerDropout | null;
  /** Went quiet twice or more in the last quarter of an hour */
  unstable: boolean;
}

/** Whose line is cut when a participant's audio stopped */
export type DropoutSide = "mine" | "theirs" | "between" | "checking" | "unknown";

/** A participant whose audio stopped without a leave notice */
export interface PeerDropout {
  /** How long nothing has arrived, in seconds */
  silent_secs: number;
  side: DropoutSide;
}

/** The longest a receive buffer may be, in tenths of a millisecond */
export const MAX_BUFFER_MS10 = 850;

/** The most frames a second an ask may allow to go missing, in tenths */
export const MAX_TOLERANCE_TENTHS = 100;

/** What the user chose for a participant's receive buffer */
export type OwnBuffer = { mode: "preset" } | { mode: "fixed"; ms10: number };

/** How an ask the user accepted stands on the buffer */
export interface GrantView {
  /** The buffer the ask holds, in tenths of a millisecond */
  applied_ms10: number;
  /** The buffer is not the one asked for: it counts in packets */
  rounded: boolean;
  /** An automatic ask has come down to its lowest */
  at_lowest: boolean;
  /** An automatic ask is following the link */
  auto_running: boolean;
}

/** The receive buffer of one participant */
export interface PeerBuffer {
  /** What the user chose: the preset's own buffer, or a length held */
  own: OwnBuffer;
  /** The buffer in force, in tenths of a millisecond; 0 before the audio thread has said */
  delay_ms10: number;
  /** How an ask the user accepted stands; null while there is none */
  granted: GrantView | null;
}

/**
 * Streaming status information
 *
 * `peers` has the audio link to each participant. The screen draws from it.
 * `network`, `latency`, `peer_audio`, `connection_state` and
 * `connection_error` are those of one link (the one doing best), which in a
 * room of two is the link to the other participant.
 */
export interface StreamingStatus {
  is_active: boolean;
  /** The audio link to each participant there is one to, in the order the links were opened */
  peers: PeerLinkStatus[];
  /** Whether microphone is muted */
  is_muted: boolean;
  /** Whether the user hears their own input directly */
  is_monitoring: boolean;
  /** Current input audio level (0-100) */
  input_level: number;
  /** Current output audio level (0-100, for master meter) */
  output_level: number;
  /** Network statistics */
  network: NetworkStats | null;
  /** Detailed latency breakdown */
  latency: DetailedLatency | null;
  /** Audio quality metrics */
  audio_quality: AudioQuality | null;
  /** Peer's audio configuration */
  peer_audio: PeerAudioInfo | null;
  /** Connection state. "connected" | "reconnecting" | "failed" | ... */
  connection_state: string | null;
  /** Why the connection failed, when connection_state is "failed" */
  connection_error: string | null;
  /**
   * Devices the audio thread could not open, one per side at most.
   * Read whether or not a session is active: one that could not open its
   * device never became active.
   */
  device_problems: DeviceProblem[];
  /**
   * How the session's WASAPI devices were opened (Windows): null for
   * a side not opened through WASAPI or not open. Absent from an app older
   * than this field, as a helped participant's may be.
   */
  wasapi_opened?: { input: WasapiOpenedWay | null; output: WasapiOpenedWay | null };
}

/** How a WASAPI device of the session was opened */
export interface WasapiOpenedWay {
  /** The way the settings asked for */
  asked: WasapiMode;
  /** The way it was opened: the standard one when the one asked for did not open it */
  opened: WasapiMode;
  /**
   * Why the way asked for did not open it. "in_use": another app has the
   * device to itself. "not_allowed": the sound settings do not let apps take
   * the device for themselves. "format_refused": it refused every format.
   */
  failure: "in_use" | "not_allowed" | "format_refused" | "other" | null;
}

/** A device the audio thread could not open */
export interface DeviceProblem {
  side: "input" | "output";
  /**
   * "unresponsive": the driver did not answer in time. "failed": it refused.
   * "unsupported_format": it does not open at the session's sample rate.
   * "stalled": it is open but stopped delivering audio, and opening it again
   * did not bring it back. "permission_pending": the system's question about
   * the microphone has not been answered. "permission_refused": the system
   * does not let the app use the microphone.
   */
  trouble:
    | "unresponsive"
    | "failed"
    | "unsupported_format"
    | "stalled"
    | "permission_pending"
    | "permission_refused";
  /** The device's name, when the system's list has one for it */
  device: string | null;
  /** The sample rate the session asked the device to open at */
  sample_rate: number;
}

/**
 * Retry every link automatic recovery gave up on
 *
 * Backs the "reconnect?" prompt shown when a link's `connection_state` reads
 * "failed".
 */
export async function streamingReconnect(): Promise<void> {
  return invoke("streaming_reconnect");
}

/**
 * Get streaming status
 * @returns Current streaming status
 */
export async function streamingStatus(): Promise<StreamingStatus> {
  return invoke("streaming_status");
}

/**
 * Hold the microphone muted while a question is on the screen the person may
 * walk away from, or lift the hold (the mute goes back to what it was).
 */
export async function streamingHoldMute(hold: boolean): Promise<void> {
  return invoke("streaming_hold_mute", { hold });
}

/**
 * Set mute state
 * @param muted Whether to mute the microphone
 */
export async function streamingSetMute(muted: boolean): Promise<void> {
  return invoke("streaming_set_mute", { muted });
}

/**
 * Switch local monitoring: hearing your own input directly, without the
 * network delay
 * @param enabled Whether to monitor
 */
export async function streamingSetMonitoring(enabled: boolean): Promise<void> {
  return invoke("streaming_set_monitoring", { enabled });
}

/**
 * Get mute state
 * @returns Whether the microphone is muted
 */
export async function streamingGetMute(): Promise<boolean> {
  return invoke("streaming_get_mute");
}

/**
 * Get current input audio level
 * @returns Audio level from 0 to 100
 */
export async function streamingGetInputLevel(): Promise<number> {
  return invoke("streaming_get_input_level");
}

/** One fader strip: volume 0 to 100 (80 is 0 dB), pan -100 (left) to 100 (right) */
export interface MixerStrip {
  volume: number;
  pan: number;
}

/** The strip of another participant. Muting keeps the fader where it is. */
export interface MixerPeerStrip extends MixerStrip {
  muted: boolean;
}

/** Where the faders stand. The backend owns it; the screen draws it. */
export interface MixerSnapshot {
  /** Rises with every change, so an old snapshot heard after a newer one can be told */
  revision: number;
  local: MixerStrip;
  /** One strip for each participant of the room, by their id */
  peers: Record<string, MixerPeerStrip>;
}

/** Event the backend sends with the new snapshot whenever a fader moves */
export const MIXER_CHANGED = "mixer:changed";

/** Event the backend sends, with the version, when it finds a newer release this package cannot install by itself */
export const UPDATE_AVAILABLE = "update:available";

/**
 * The version of a newer release found by a package that cannot replace itself
 * (a Linux `.deb`, a Windows `.msi`), or `null` while none was found.
 * Packages that update themselves never have one.
 */
export async function updateNoticeGet(): Promise<string | null> {
  return (await invoke<string | null | undefined>("update_notice_get")) ?? null;
}

/** What this build can do about a newer release: nothing (a development or self-built build), tell the person (a package that cannot replace itself), or install it */
export type UpdateSupport = "none" | "notice" | "install";

export interface UpdateStatus {
  /** The running version */
  current: string;
  support: UpdateSupport;
}

/** The running version, and what this build can do about a newer release. Asks nothing of the network. */
export async function updateStatus(): Promise<UpdateStatus> {
  return invoke("update_status");
}

/** What a check the person asked for found */
export type UpdateChecked =
  | { kind: "unsupported" }
  | { kind: "up_to_date" }
  | { kind: "available"; version: string };

/** Looks for a newer release now, whatever the `auto_update` setting says. Nothing is downloaded. */
export async function updateCheck(): Promise<UpdateChecked> {
  return invoke("update_check");
}

/** What an install the person asked for came to (a failure is a rejection instead) */
export type UpdateInstalled =
  | { kind: "unsupported" }
  | { kind: "in_session" }
  | { kind: "busy" }
  | { kind: "up_to_date" }
  | { kind: "restarting"; version: string };

/**
 * Downloads and installs the newer release, then restarts the app. Refused
 * (`in_session`) while the person is in a session. When it works the app
 * restarts, so the promise normally never settles.
 */
export async function updateInstall(): Promise<UpdateInstalled> {
  return invoke("update_install");
}

/** Event the backend sends to the updating window as an update before the app opens moves on */
export const UPDATE_STARTUP = "update:startup";

/** How far an update before the app opens has come */
export type StartupProgress =
  | { phase: "checking" }
  /** `total` is `null` when the server did not say how big the download is */
  | { phase: "downloading"; received: number; total: number | null }
  | { phase: "installing" }
  | { phase: "restarting" };

/** How far the update before the app opens has come, or `null` once it is over */
export async function updateStartupProgress(): Promise<StartupProgress | null> {
  return (await invoke<StartupProgress | null | undefined>("update_startup_progress")) ?? null;
}

/** Opens the app without waiting for the update. Does nothing once the install has begun. */
export async function updateStartupSkip(): Promise<void> {
  return invoke("update_startup_skip");
}

/**
 * Tells the backend the main screen is up. A version just installed is kept
 * once it has stayed up a little while after this.
 */
export async function updateAppReady(): Promise<void> {
  return invoke("update_app_ready");
}

/** Where the faders stand */
export async function mixerGet(): Promise<MixerSnapshot> {
  return invoke("mixer_get");
}

/** Move the microphone's fader */
export async function mixerSetLocalVolume(volume: number): Promise<MixerSnapshot> {
  return invoke("mixer_set_local_volume", { volume: Math.round(volume) });
}

/** Move the microphone's pan */
export async function mixerSetLocalPan(pan: number): Promise<MixerSnapshot> {
  return invoke("mixer_set_local_pan", { pan: Math.round(pan) });
}

/** Move the fader of a participant */
export async function mixerSetPeerVolume(peerId: string, volume: number): Promise<MixerSnapshot> {
  return invoke("mixer_set_peer_volume", { peerId, volume: Math.round(volume) });
}

/** Move the pan of a participant */
export async function mixerSetPeerPan(peerId: string, pan: number): Promise<MixerSnapshot> {
  return invoke("mixer_set_peer_pan", { peerId, pan: Math.round(pan) });
}

/** Mute a participant, or bring them back */
export async function mixerSetPeerMuted(peerId: string, muted: boolean): Promise<MixerSnapshot> {
  return invoke("mixer_set_peer_muted", { peerId, muted });
}

// ============================================================================
// Configuration API
// ============================================================================

/**
 * Application configuration
 */
export interface AppConfig {
  /** Selected input device ID (null = system default) */
  input_device_id: string | null;
  /** Selected output device ID (null = system default) */
  output_device_id: string | null;
  /** Audio buffer size in samples. Valid values: 32, 64, 128, 256 */
  buffer_size: number;
  /** Custom signaling server URL (null = use default server) */
  server_url: string | null;
  /** Selected audio preset */
  preset: AudioPresetId;
  /** The name shown to the other people in a room */
  peer_name: string;
  /** Whether the person is asked which name to use before creating or entering a room (on until they turn it off) */
  ask_name_on_entry: boolean;
  /** Whether the audio packets are marked as voice so a Wi-Fi sends them first (on until the person turns it off; read when a session starts) */
  voice_priority: boolean;
  /** Whether the router is asked to open the audio port (UPnP; on until the person turns it off; read when a room is entered) */
  open_router_port: boolean;
  /** Audio sample rate in Hz. Valid values: 44100, 48000, 96000 */
  sample_rate: number;
  /** UI language (null = not chosen yet; use configGetLanguage/configSetLanguage) */
  language: string | null;
  /** Whether the app may tell the jamuru server how it runs (off unless the user turns it on) */
  usage_reporting: boolean;
  /** Whether the app installs a new release by itself (on unless the user turns it off in config.toml) */
  auto_update: boolean;
  /** Whether other participants' asks to lengthen the buffer are put to the user ("ask") or turned down ("never") */
  buffer_asks: BufferAskPolicy;
  /** The terms version the user agreed to on this device (null = not yet) */
  terms_version: number | null;
  /** When they agreed, in seconds since the Unix epoch (null = not yet) */
  terms_accepted_at: number | null;
}

/**
 * Audio preset identifier
 */
export type AudioPresetId =
  | "zero-latency"
  | "ultra-low-latency"
  | "balanced"
  | "high-quality";

/**
 * Preset information
 */
export interface PresetInfo {
  /** Preset identifier (e.g., "zero-latency") */
  id: AudioPresetId;
  /** Recommended buffer size in samples */
  buffer_size: number;
  /** Recommended jitter buffer frames */
  jitter_buffer_frames: number;
}

/**
 * Load configuration from disk
 * @returns The current configuration (from file or defaults if file doesn't exist)
 */
export async function configLoad(): Promise<AppConfig> {
  return invoke("config_load");
}

/**
 * Turn usage reporting on or off
 */
export async function configSetUsageReporting(enabled: boolean): Promise<void> {
  return invoke("config_set_usage_reporting", { enabled });
}

/**
 * Set the buffer the audio of `peerId` is played from, in tenths of a
 * millisecond (at most MAX_BUFFER_MS10), or null for the preset's own
 */
export async function streamingSetPeerBuffer(peerId: string, ms10: number | null): Promise<void> {
  return invoke("streaming_set_peer_buffer", { peerId, ms10 });
}

// Asking a participant to buffer your audio for longer

/** Event carrying something about those asks that the screen shows */
export const BUFFER_REQUEST_EVENT = "buffer-request";

/** What an ask says */
export interface BufferTerms {
  /** The longest the buffer may be made, in tenths of a millisecond */
  max_ms10: number;
  /** How many frames a second may go missing before an automatic ask raises the buffer, in tenths */
  tolerance_tenths: number;
  /** Whether the buffer follows the link up to `max_ms10`; otherwise it is `max_ms10` */
  auto: boolean;
}

/** Whether asks are put to the user, or turned down without asking */
export type BufferAskPolicy = "ask" | "never";

/** How an ask this app made stands, as the asker sees it */
export type AskStanding =
  | { state: "sending" }
  | { state: "pending" }
  | { state: "granted"; applied: GrantView }
  | { state: "declined" }
  | { state: "declined_by_setting" }
  | { state: "restored" }
  | { state: "unreachable" };

/** Why the buffer held for an asker was given up */
export type BufferRelease = "restored" | "withdrawn" | "replaced" | "peer_left" | "stopped";

/** Something about the asks that the screen shows; peers are participant ids */
export type BufferRequestEvent =
  | { type: "asked"; peer: string; peer_name: string; terms: BufferTerms }
  | { type: "ask_gone"; peer: string }
  | { type: "held"; peer: string; terms: BufferTerms; applied: GrantView }
  | { type: "released"; peer: string; reason: BufferRelease }
  | { type: "standing"; peer: string; standing: AskStanding | null };

/** Where the asks stand, for a window that opens after they began */
export interface BufferRequestSnapshot {
  policy: BufferAskPolicy;
  /** The asks this app made */
  asked: { peer_id: string; terms: BufferTerms; standing: AskStanding }[];
  /** The asks waiting for this app's user */
  prompts: { peer_id: string; peer_name: string; terms: BufferTerms }[];
  /** The buffers this app holds for participants who asked */
  held: { peer_id: string; terms: BufferTerms; applied: GrantView | null }[];
}

/** Ask `peerId` to hold the buffer their side plays this app's audio from to `terms` */
export async function bufferRequestAsk(connId: number, peerId: string, terms: BufferTerms): Promise<void> {
  return invoke("buffer_request_ask", { connId, peerId, terms });
}

/** Take the ask of `peerId` back, or clear what is shown of one that ended */
export async function bufferRequestWithdraw(connId: number, peerId: string): Promise<void> {
  return invoke("buffer_request_withdraw", { connId, peerId });
}

/**
 * Answer the ask of `peerId` that the user was shown: take it up (saying which `terms` were shown,
 * so an ask that changed since is not taken), or turn it down
 */
export async function bufferRequestAnswer(
  connId: number,
  peerId: string,
  accept: boolean,
  terms?: BufferTerms
): Promise<void> {
  return invoke("buffer_request_answer", { connId, peerId, accept, terms: accept ? terms : undefined });
}

/** Put the buffer for `peerId` back to what it was before they asked */
export async function bufferRequestRestore(connId: number, peerId: string): Promise<void> {
  return invoke("buffer_request_restore", { connId, peerId });
}

/** Where the asks stand now */
export async function bufferRequestSnapshot(): Promise<BufferRequestSnapshot> {
  return invoke("buffer_request_snapshot");
}

/** Choose whether asks are put to the user or turned down; kept in the settings */
export async function bufferRequestSetPolicy(policy: BufferAskPolicy): Promise<void> {
  return invoke("buffer_request_set_policy", { policy });
}

/**
 * Turn the marking of the audio packets as voice on or off (takes effect when the next session starts)
 */
export async function configSetVoicePriority(enabled: boolean): Promise<void> {
  return invoke("config_set_voice_priority", { enabled });
}

/**
 * Turn asking the router to open the audio port on or off (takes effect when the room is next entered)
 */
export async function configSetOpenRouterPort(enabled: boolean): Promise<void> {
  return invoke("config_set_open_router_port", { enabled });
}

/**
 * Turn the name check before creating or entering a room on or off
 */
export async function configSetAskNameOnEntry(enabled: boolean): Promise<void> {
  return invoke("config_set_ask_name_on_entry", { enabled });
}

/**
 * Get the signaling server URL from configuration
 * @returns The custom server URL, or null if using default
 */
export async function configGetServerUrl(): Promise<string | null> {
  return invoke("config_get_server_url");
}

/**
 * Set the signaling server URL in configuration
 * @param url The server URL, or null to use default
 */
export async function configSetServerUrl(url: string | null): Promise<void> {
  return invoke("config_set_server_url", { url });
}

/**
 * Get the signaling server URL the app will actually dial.
 * Unlike {@link configGetServerUrl}, resolves to the build default when no
 * override is configured, so it is never null.
 */
export async function configGetEffectiveServerUrl(): Promise<string> {
  return invoke("config_get_effective_server_url");
}

// ============================================================================
// Preset API
// ============================================================================

/**
 * List all available presets
 * @returns Array of preset information
 */
export async function configListPresets(): Promise<PresetInfo[]> {
  return invoke("config_list_presets");
}

/**
 * Get the current preset
 * @returns Current preset identifier
 */
export async function configGetPreset(): Promise<AudioPresetId> {
  return invoke("config_get_preset");
}

/**
 * Get the user's display name
 * @returns The configured peer name
 */
export async function configGetPeerName(): Promise<string> {
  return invoke("config_get_peer_name");
}

/**
 * Set the user's display name
 * @param name New peer name (1-32 characters)
 */
export async function configSetPeerName(name: string): Promise<void> {
  return invoke("config_set_peer_name", { name });
}

// ============================================================================
// Sample Rate API
// ============================================================================

/**
 * Sample rate information
 */
export interface SampleRateInfo {
  /** Sample rate in Hz */
  rate: number;
  /** Human-readable label */
  label: string;
  /** Whether this is the recommended rate (48000 Hz) */
  recommended: boolean;
}

/**
 * Get the configured sample rate
 * @returns Current sample rate in Hz
 */
export async function configGetSampleRate(): Promise<number> {
  return invoke("config_get_sample_rate");
}

// ============================================================================
// Channel Configuration API
// ============================================================================

/**
 * Get transmit channel count
 * @returns 1 for mono, 2 for stereo
 */
export async function configGetTransmitChannels(): Promise<number> {
  return invoke("config_get_transmit_channels");
}

/**
 * Get the persisted UI language
 * @returns "ja" | "en", or null if the user has not chosen one yet
 */
export async function configGetLanguage(): Promise<string | null> {
  return invoke("config_get_language");
}

/**
 * Set the UI language and notify every open window
 * @param language "ja" | "en"
 */
export async function configSetLanguage(language: string): Promise<void> {
  return invoke("config_set_language", { language });
}

// ============================================================================
// Terms of use
// ============================================================================

/** The terms of use in force, and whether the user agreed to them on this device */
export interface TermsInfo {
  version: number;
  accepted: boolean;
  /** The text, in Markdown */
  text: string;
}

/** A page the app opens in the browser */
export type TermsPage = "privacy" | "announcements";

/** The terms in force and whether they were agreed to */
export async function termsGet(): Promise<TermsInfo> {
  return invoke("terms_get");
}

/** The text of the LICENSE */
export async function termsGetLicense(): Promise<string> {
  return invoke("terms_get_license");
}

/**
 * Record that the user agreed to terms `version` (the one the screen showed)
 * and let what waited for it start: connecting, checking for updates.
 */
export async function termsAccept(version: number): Promise<void> {
  return invoke("terms_accept", { version });
}

/** Open the privacy page or the announcements page in the browser */
export async function termsOpenPage(page: TermsPage): Promise<void> {
  return invoke("terms_open_page", { page });
}

/** Open a web address from a chat message in the browser (http and https only) */
export async function chatOpenLink(url: string): Promise<void> {
  return invoke("chat_open_link", { url });
}

// ============================================================================
// Diagnostics API
// ============================================================================

/**
 * Diagnostic grade for environment quality
 */
export type DiagnosticGrade = "A" | "B" | "C" | "Unknown";

/**
 * Problem severity levels
 */
export type ProblemSeverity = "Error" | "Warning" | "Info";

/**
 * Problem type, with any data needed to render its message. The UI builds
 * the localized message/suggestion text from this instead of receiving
 * pre-rendered English strings from the backend.
 */
export type ProblemCode =
  | { type: "NoConnectivity" }
  | { type: "NoIpv6" }
  | { type: "PerDestinationNat" }
  | { type: "UpnpOff" }
  | { type: "UpnpNoRouter" }
  | { type: "UpnpRefused" }
  | { type: "UpnpDoubleNat" }
  | { type: "Ipv6Unreachable" }
  | { type: "StunUnanswered" }
  | { type: "MicrophoneRefused" }
  | { type: "MicrophoneUndecided" }
  | { type: "UnstableConnection" }
  | { type: "WifiConnection" }
  | { type: "HighJitter"; data: { jitter_ms: number } }
  | { type: "SignalingUnreachable"; data: { url: string; error: string | null } }
  | { type: "InputEnumerationFailed"; data: { error: string } }
  | { type: "OutputEnumerationFailed"; data: { error: string } }
  | { type: "InputDeviceUnresponsive" }
  | { type: "OutputDeviceUnresponsive" }
  | { type: "NoInputDevices" }
  | { type: "NoOutputDevices" }
  | { type: "InputNot48kHz"; data: { device_name: string } }
  | { type: "OutputNot48kHz"; data: { device_name: string } }
  | { type: "LowBufferUnsupported" }
  | { type: "NoAsioDevices" }
  | { type: "InsufficientRealtimeHeadroom" }
  | { type: "HighCpuUsage"; data: { usage_percent: number } }
  | { type: "LowMemory"; data: { available_mb: number } }
  | { type: "SmallBufferGlitchRisk" };

/**
 * Detected problem during diagnostics
 */
export interface DiagnosticProblem {
  /** Severity level */
  severity: ProblemSeverity;
  /** Category (network, audio, cpu) */
  category: string;
  /** Problem type, carrying the data needed to build its message */
  code: ProblemCode;
}

/**
 * Recommended preset based on diagnostics
 */
export type RecommendedPreset =
  | "ZeroLatency"
  | "UltraLowLatency"
  | "Balanced"
  | "HighQuality";

/**
 * IP support detection result
 */
export interface IpSupport {
  /** Whether IPv4 is available */
  ipv4_available: boolean;
  /** Whether IPv6 is available */
  ipv6_available: boolean;
  /** List of local IPv4 addresses */
  ipv4_addresses: string[];
  /** List of local IPv6 addresses */
  ipv6_addresses: string[];
  /** Public IPv4 address (from STUN) */
  public_ipv4: string | null;
  /** Public IPv6 address (from STUN) */
  public_ipv6: string | null;
}

/**
 * How the router maps the audio port, as STUN servers at different addresses
 * see it from one socket
 */
export type NatType = "NoNat" | "Stable" | "PerDestination" | "Unknown";

/** Whether IPv6 gets out of this host */
export type Ipv6Status = "Usable" | "NoRoute" | "NoAddress";

/** What the router did when looked for with UPnP (nothing is forwarded) */
export type UpnpStatus = "Answers" | "Off" | "NoRouter" | "Refused" | "DoubleNat";

/** Which peers the network makes hard to reach */
export type PeerReach = "Wide" | "Narrow" | "Unknown";

/**
 * Connection stability metrics
 */
export interface ConnectionStability {
  /** Average RTT to STUN servers (ms) */
  avg_rtt_ms: number | null;
  /** Minimum RTT observed (ms) */
  min_rtt_ms: number | null;
  /** Maximum RTT observed (ms) */
  max_rtt_ms: number | null;
  /** Number of successful probes */
  successful_probes: number;
  /** Number of failed probes */
  failed_probes: number;
  /** Estimated packet loss rate (0.0 - 1.0) */
  packet_loss_rate: number;
}

/**
 * Signaling server diagnostics
 */
export interface SignalingDiagnostics {
  /** Whether connection was successful */
  connected: boolean;
  /** Connection time (ms) */
  connection_time_ms: number | null;
  /** Error message if failed */
  error: string | null;
}

/**
 * Network diagnostics result
 */
export interface NetworkDiagnosticsResult {
  /** IP support detection */
  ip_support: IpSupport;
  /** How the router maps the audio port */
  nat_type: NatType;
  /** Whether IPv6 gets out */
  ipv6: Ipv6Status;
  /** What the router said when looked for with UPnP */
  upnp: UpnpStatus;
  /** Which peers this network reaches */
  peer_reach: PeerReach;
  /** Connection stability grade */
  connection_stability: DiagnosticGrade;
  /** Measured jitter in milliseconds */
  jitter_ms: number | null;
  /** Stability metrics */
  stability_metrics: ConnectionStability;
  /** Signaling server diagnostics */
  signaling: SignalingDiagnostics;
  /** Detected problems */
  problems: DiagnosticProblem[];
}

/**
 * Audio device diagnostics
 */
export interface DeviceDiagnostics {
  /** Device ID */
  id: string;
  /** Device name */
  name: string;
  /** Whether this is the default device */
  is_default: boolean;
  /** Whether this is an ASIO device (Windows) */
  is_asio: boolean;
  /** Supported sample rates */
  supported_sample_rates: number[];
  /** Whether 48kHz is supported (required for jamuru) */
  supports_48khz: boolean;
  /** Supported channel counts */
  supported_channels: number[];
  /** Device grade */
  grade: DiagnosticGrade;
}

/**
 * Low-latency support detection
 */
export interface LowLatencySupport {
  /** Whether ASIO is available (Windows) */
  asio_available: boolean;
  /** List of available ASIO devices */
  asio_devices: string[];
  /** Whether 32-sample buffer is supported */
  supports_32_samples: boolean;
  /** Whether 64-sample buffer is supported */
  supports_64_samples: boolean;
  /** Whether 128-sample buffer is supported */
  supports_128_samples: boolean;
  /** Minimum supported buffer size */
  min_buffer_size: number | null;
  /** Estimated minimum latency at 48kHz (ms) */
  estimated_min_latency_ms: number | null;
}

/**
 * Where a diagnosed device came from: the device set in Settings, or the OS
 * default because Settings has nothing configured.
 */
export type DeviceSource = "Configured" | "OsDefault";

/**
 * Audio diagnostics result
 */
export interface AudioDiagnosticsResult {
  /** Available input devices */
  input_devices: DeviceDiagnostics[];
  /** Available output devices */
  output_devices: DeviceDiagnostics[];
  /** Diagnostics for the input device streaming would actually use */
  selected_input: DeviceDiagnostics | null;
  /** Diagnostics for the output device streaming would actually use */
  selected_output: DeviceDiagnostics | null;
  /** Whether `selected_input` is the configured device or the OS default */
  input_source: DeviceSource;
  /** Whether `selected_output` is the configured device or the OS default */
  output_source: DeviceSource;
  /** Low-latency support information */
  low_latency_support: LowLatencySupport;
  /** Overall audio grade */
  overall_grade: DiagnosticGrade;
  /** Detected problems */
  problems: DiagnosticProblem[];
}

/**
 * CPU benchmark result for a specific buffer size
 */
export interface CpuBenchmarkResult {
  /** Time to process one frame (microseconds) */
  processing_time_us: number;
  /** Frame duration at 48kHz (microseconds) */
  frame_duration_us: number;
  /** Real-time factor (< 1.0 = faster than real-time) */
  realtime_factor: number;
  /** Buffer size used for benchmark */
  buffer_size: number;
}

/**
 * System resource information
 */
export interface SystemResources {
  /** Number of CPU cores */
  cpu_cores: number;
  /** Current CPU usage (0.0 - 1.0), if available */
  cpu_usage: number | null;
  /** Available memory in MB, if available */
  available_memory_mb: number | null;
}

/**
 * CPU diagnostics result
 */
export interface CpuDiagnosticsResult {
  /** Benchmark results for different buffer sizes */
  benchmarks: CpuBenchmarkResult[];
  /** System resource information */
  system: SystemResources;
  /** Overall CPU grade */
  grade: DiagnosticGrade;
  /** Whether real-time processing is achievable */
  realtime_capable: boolean;
  /** Detected problems */
  problems: DiagnosticProblem[];
}

/**
 * Complete diagnostics result
 */
export interface CompleteDiagnosticsResult {
  /** Network diagnostics */
  network: NetworkDiagnosticsResult;
  /** Audio diagnostics */
  audio: AudioDiagnosticsResult;
  /** CPU diagnostics */
  cpu: CpuDiagnosticsResult;
  /** Overall score (0-100) */
  overall_score: number;
  /** Recommended preset based on diagnostics */
  recommended_preset: RecommendedPreset;
  /** Whether zero-latency mode is compatible */
  zero_latency_compatible: boolean;
  /** All detected problems across categories */
  problems: DiagnosticProblem[];
}

/**
 * Run complete diagnostics (network, audio, CPU)
 * @returns Complete diagnostics result
 */
export async function diagnosticsRunComplete(): Promise<CompleteDiagnosticsResult> {
  return invoke("diagnostics_run_complete");
}

/**
 * Run network diagnostics only
 * @returns Network diagnostics result
 */
export async function diagnosticsRunNetwork(): Promise<NetworkDiagnosticsResult> {
  return invoke("diagnostics_run_network");
}

/**
 * Run audio diagnostics only
 * @returns Audio diagnostics result
 */
export async function diagnosticsRunAudio(): Promise<AudioDiagnosticsResult> {
  return invoke("diagnostics_run_audio");
}

/**
 * Run CPU diagnostics only
 * @returns CPU diagnostics result
 */
export async function diagnosticsRunCpu(): Promise<CpuDiagnosticsResult> {
  return invoke("diagnostics_run_cpu");
}

/**
 * Get recommended preset based on current environment
 * @returns Recommended preset name
 */
export async function diagnosticsGetRecommendedPreset(): Promise<string> {
  return invoke("diagnostics_get_recommended_preset");
}

/**
 * Check if zero-latency mode is compatible with current environment
 * @returns Whether zero-latency mode is compatible
 */
export async function diagnosticsCheckZeroLatency(): Promise<boolean> {
  return invoke("diagnostics_check_zero_latency");
}

// ============================================================================
// Window Management API
// ============================================================================

/**
 * Window labels (matches Rust constants)
 */
export const WindowLabels = {
  CONNECTION: "connection",
  MIXER: "mixer",
  CHAT: "chat",
  SETTINGS: "settings",
} as const;

export type WindowLabel = (typeof WindowLabels)[keyof typeof WindowLabels];

/**
 * Open the settings window, on `tab` when one is given
 */
export async function windowOpenSettings(tab?: string): Promise<void> {
  return invoke("window_open_settings", { tab });
}

/**
 * End the app. For after leaving the room, when the person closed the window
 * (or chose Quit) while in it and confirmed.
 */
export async function windowQuitApp(): Promise<void> {
  return invoke("window_quit_app");
}

/**
 * Close the settings window
 */
export async function windowCloseSettings(): Promise<void> {
  return invoke("window_close_settings");
}

/**
 * Toggle chat window visibility
 */
export async function windowToggleChat(): Promise<void> {
  return invoke("window_toggle_chat");
}

/**
 * Show chat window (must be in session)
 */
export async function windowShowChat(): Promise<void> {
  return invoke("window_show_chat");
}

/**
 * Hide chat window
 */
export async function windowHideChat(): Promise<void> {
  return invoke("window_hide_chat");
}

/**
 * Transition to connected state (opens mixer/chat windows, closes connection window)
 */
export async function windowSessionConnected(): Promise<void> {
  return invoke("window_session_connected");
}

/**
 * Transition to disconnected state (closes session windows, opens connection window)
 * @param reason Optional reason for disconnection
 */
export async function windowSessionDisconnected(
  reason?: string
): Promise<void> {
  return invoke("window_session_disconnected", { reason: reason ?? null });
}

/**
 * Check if currently in a session
 * @returns Whether the app is in a connected session
 */
export async function windowIsInSession(): Promise<boolean> {
  return invoke("window_is_in_session");
}

/**
 * Focus a specific window by label
 * @param label Window label to focus
 */
export async function windowFocus(label: WindowLabel): Promise<void> {
  return invoke("window_focus", { label });
}

/**
 * Resize the main window (e.g. compact for the join screen, wider once
 * connected) and update its enforced minimum size to match, so the window
 * can't be shrunk below what the current layout can render.
 * @param width Logical width in pixels
 * @param height Logical height in pixels
 * @param minWidth Logical minimum width in pixels
 * @param minHeight Logical minimum height in pixels
 */
export async function windowResizeMain(
  width: number,
  height: number,
  minWidth: number,
  minHeight: number
): Promise<void> {
  return invoke("window_resize_main", { width, height, minWidth, minHeight });
}

// =============================================================================
// Log file
// =============================================================================

/**
 * Open the folder that holds `jamuru.log` in the OS file manager.
 *
 * @returns The folder's path, so it can be shown when the file manager cannot be opened
 */
export async function logOpenDir(): Promise<string> {
  return invoke("log_open_dir");
}

// =============================================================================
// Usage reporting (REQ-TEL)
// =============================================================================

/**
 * The lines the next usage report will contain, exactly as they would be sent
 * (one JSON object per line, the install ID included).
 *
 * @returns An empty string while usage reporting is off
 */
export async function usagePreview(): Promise<string> {
  return invoke("usage_preview");
}

/** The critical operation a watchdog was watching when the launch before this one did not end cleanly. */
export type HangStage = "app_exit" | "restart" | "update_apply" | "device_open" | "unknown";

/** The launch before this one did not end cleanly: found at startup, kept only while usage reporting is off. */
export interface Hang {
  stage: HangStage;
  /** How long the stage had run when it was noticed; absent when `stage` is `unknown`. */
  stalled_ms?: number;
}

/**
 * A hang found at startup while usage reporting is off, if there is one
 * still waiting for the user to say whether to send it.
 *
 * @returns `null` once answered, or if usage reporting is already on (it was sent with the rest, unasked)
 */
export async function usagePreviousHang(): Promise<Hang | null> {
  return invoke("usage_previous_hang");
}

/**
 * Whether answering "send" to `usagePreviousHang` also attaches the current
 * `jamuru.log`: true before the app's 1.0.0 release, so the
 * confirmation can say so accurately.
 */
export async function usagePreviousHangAttachesLog(): Promise<boolean> {
  return invoke("usage_previous_hang_attaches_log");
}

/**
 * Answers the one pending hang report found at startup. When
 * `usagePreviousHangAttachesLog` is true, `send: true` also submits the
 * current `jamuru.log` through the same intake "Report a problem" uses.
 *
 * @param send `true` sends it on its own without turning usage reporting on; `false` discards it
 */
export async function usageSendPreviousHang(send: boolean): Promise<void> {
  return invoke("usage_send_previous_hang", { send });
}

// =============================================================================
// Report a problem (REQ-RPT)
// =============================================================================

/**
 * The `jamuru.log` content `reportProblemSend` would submit right now
 * (masked, tail-capped), exactly as it will be sent.
 */
export async function reportProblemPreview(): Promise<string> {
  return invoke("report_problem_preview");
}

/**
 * Sends the current `jamuru.log` (masked, capped) and `comment` (capped at
 * 2000 Unicode scalar values) to the problem report intake. Pressing this
 * is the only consent asked; it does not read or change `usage_reporting`.
 */
export async function reportProblemSend(comment: string): Promise<void> {
  return invoke("report_problem_send", { comment });
}
