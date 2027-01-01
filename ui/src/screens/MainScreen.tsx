/**
 * Main Screen
 *
 * Entry point for session creation and joining.
 * Displays connection status and provides room management UI.
 *
 * The session - connecting, the room, who is in it, the audio link, getting
 * the connection back - is the backend's. This draws the
 * snapshot it reads with `session_get` and hears with `session:changed`, and
 * acts with one command per operation. What stays here is what only the
 * screen has: dialogs, the code being typed, the mixer's faders.
 *
 * A helper's window draws this same screen from the helped app's state, through
 * the relay (`helper`). The screen is the same code; it just does not
 * offer what the helped app would refuse a helper - speaking for them, leaving
 * the room - and does not ask for what is the helped person's own: their history
 * of rooms, the server they use.
 */
import { useState, useEffect, useCallback, useMemo, useRef } from "react";
import { useTranslation } from "react-i18next";
import { ConnectionPanel, type ConnectionState, type ConnectionErrorKind } from "../components/ConnectionPanel";
import { MixerPanel, MasterSection, METER_INTERVAL_MS, type MixerChannel } from "../components/MixerPanel";
import {
  AlignmentPanel,
  RecordingMark,
  RecordingPanel,
  useRoomAlignment,
  useRoomRecording,
} from "../components/RecordingPanel";
import { ChatPanelAdapter } from "../components/ChatPanel";
import { DropoutNotice } from "../components/DropoutNotice";
import { ConnectionIndicator, type ConnectionStatus } from "../components/ConnectionIndicator";
import { PeerLinkDialog } from "../components/PeerLinkDialog";
import { useBufferRequests } from "../components/BufferRequest";
import { Toast, ToastStack } from "../components/Toast";
import { LeaveDialog } from "../components/LeaveDialog";
import { EntryNameDialog } from "../components/EntryNameDialog";
import { SettingsHelpMirror, useHelpPresence, useSettingsHelp } from "../components/SettingsHelp";
import {
  getErrorCategory,
  formatCategoryForDisplay,
  formatErrorForDisplay,
  formatRefusalForDisplay,
  type ErrorCategory,
} from "../lib/errorMessages";
import { readOpenedLink } from "../lib/deepLink";
import { listenEvent } from "../lib/backend";
import { useSnapshot } from "../hooks/useSnapshot";
import { useWindowEvent } from "../hooks/useWindowEvents";
import {
  INVITE_LINK_ARRIVED,
  inviteLinkTake,
  sessionGet,
  sessionConnect,
  sessionCreate,
  sessionJoin,
  sessionLeave,
  sessionReconnect,
  configLoad,
  configSetPeerName,
  configSetAskNameOnEntry,
  windowQuitApp,
  SESSION_CHANGED,
  SESSION_SETTINGS_HELP,
  MENU_ACTION,
  type SessionSnapshot,
  AUDIO_SETTINGS_CHANGED,
  type AudioSettings,
  streamingReconnect,
  streamingStatus,
  streamingHoldMute,
  streamingSetMute,
  streamingSetMonitoring,
  mixerGet,
  mixerSetLocalVolume,
  mixerSetLocalPan,
  mixerSetPeerVolume,
  mixerSetPeerPan,
  mixerSetPeerMuted,
  MIXER_CHANGED,
  UPDATE_AVAILABLE,
  updateNoticeGet,
  configSetAsideFileGet,
  type MixerPeerStrip,
  type MixerSnapshot,
  configGetSampleRate,
  configGetTransmitChannels,
  configGetEffectiveServerUrl,
  windowResizeMain,
  type HelpEvent,
  PEER_MESSAGE_FEATURE,
  type PeerLinkStatus,
  type DeviceProblem,
  type LongPeriod,
  type StreamingStatus,
  type RefusalCode,
} from "../lib/tauri";
import {
  linkTrouble,
  measuredLatency,
  overallLink,
  slowestPeerId,
  worstBandwidthLink,
} from "../lib/links";
import { JOIN_WINDOW_SIZE, MIXER_WINDOW_SIZE, JOIN_MIN_SIZE, MIXER_MIN_SIZE } from "../lib/windowSizes";

import "./MainScreen.css";
import { pollEvery } from "../lib/polling";

/** How long the "buffer size adjusted" notice stays up. */
const DELAY_NOTICE_MS = 5000;
/** How long the notice that an invite link was not opened stays: a sentence to read, and what to do */
const LINK_NOTICE_MS = 10_000;

/** How long the notice that a WASAPI device was opened the standard way stays up. */
const DEVICE_OPENING_NOTICE_MS = 10000;

/** A device of the session not opened the WASAPI way the settings ask for */
interface WasapiFallback {
  side: "input" | "output";
  asked: "low_latency" | "exclusive";
  failure: "in_use" | "not_allowed" | "format_refused" | "other";
}

/** The devices of the session the way asked for did not open */
export function wasapiFallbacks(status: Pick<StreamingStatus, "wasapi_opened">): WasapiFallback[] {
  const opened = status.wasapi_opened;
  if (!opened) return [];
  return (["input", "output"] as const).flatMap((side) => {
    const way = opened[side];
    if (!way?.failure || way.asked === "shared") return [];
    return [{ side, asked: way.asked, failure: way.failure }];
  });
}

const fallbackKey = (fallbacks: WasapiFallback[]) =>
  fallbacks.map((f) => `${f.side}:${f.asked}:${f.failure}`).join(",");

const longPeriodKey = (periods: LongPeriod[]) =>
  periods.map((p) => `${p.side}:${p.delay_ms}:${p.alternatives.join("/")}`).join(",");

export interface MainScreenProps {
  onSettingsClick?: () => void;
  /** Opens the connection and device check (the connection panel shows its link only when given) */
  onCheckConnectionClick?: () => void;
  /** Set in the window of someone helping: who they are helping */
  helper?: { name: string };
}

/** The name the core gives someone who has not set one. */
const DEFAULT_PEER_NAME = "User";

/** What a person asked for when they pressed create or join. */
type Entry = { kind: "create" } | { kind: "join"; code: string; muted?: boolean };

/** A participant's strip until the backend has told of it. */
const DEFAULT_PEER_STRIP: MixerPeerStrip = { volume: 80, pan: 0, muted: false };
const DEFAULT_LOCAL_STRIP = { volume: 80, pan: 0 };
const FINAL_REFUSALS: RefusalCode[] = ["room_not_found", "update_required", "invalid_message"];

/** `mixer` with `patch` applied to a participant's strip, if they have one. */
function withPeer(
  mixer: MixerSnapshot,
  peerId: string,
  patch: Partial<MixerPeerStrip>
): MixerSnapshot {
  const current = mixer.peers[peerId];
  if (!current) return mixer;
  return { ...mixer, peers: { ...mixer.peers, [peerId]: { ...current, ...patch } } };
}

export function MainScreen({ onSettingsClick, onCheckConnectionClick, helper }: MainScreenProps) {
  const { t, i18n } = useTranslation();
  const helping = helper !== undefined;
  // Null until the backend has answered; the app starts by connecting.
  const [session] = useSnapshot(SESSION_CHANGED, sessionGet, "the session");
  // The link in the OS could not be read. Shown where a failed step of the
  // session is, until the session changes.
  const [linkError, setLinkError] = useState<ErrorCategory | null>(null);
  const [serverUrl, setServerUrl] = useState("");
  const previousPhase = useRef<SessionSnapshot["phase"] | null>(null);
  const [inviteCode, setInviteCode] = useState("");
  // The audio link to each participant there is one to. Everything the screen
  // shows of a connection - its state, latency, quality - is one of these.
  const [links, setLinks] = useState<PeerLinkStatus[]>([]);
  // The participant whose latency breakdown is open, in a dialog. The footer
  // says how the room is doing; what each link is made of is said there, per
  // participant.
  const [detailPeerId, setDetailPeerId] = useState<string | null>(null);
  const [deviceProblems, setDeviceProblems] = useState<DeviceProblem[]>([]);
  // Last bandwidth band we warned about, so the toast appears on the edge rather
  // than on every poll.
  const [warnedBandwidth, setWarnedBandwidth] = useState<string | null>(null);
  // The receive buffer (not the audio device's buffer size in the settings) is
  // adjusted automatically; the user is told, with the delay it
  // now holds, for a few seconds each time.
  const [delayAdjustments, setDelayAdjustments] = useState(0);
  const [adjustedDelayMs, setAdjustedDelayMs] = useState(0);
  const [delayNoticeVisible, setDelayNoticeVisible] = useState(false);
  // A WASAPI device the way chosen in the settings did not open was opened
  // the standard way; the user is told for a few seconds each time that changes.
  const [fallbacks, setFallbacks] = useState<WasapiFallback[]>([]);
  const [fallbackNoticeVisible, setFallbackNoticeVisible] = useState(false);
  const [longPeriods, setLongPeriods] = useState<LongPeriod[]>([]);
  const [longPeriodNoticeVisible, setLongPeriodNoticeVisible] = useState(false);
  const [inputLevel, setInputLevel] = useState(0);
  const [outputLevel, setOutputLevel] = useState(0);
  const [localSampleRate, setLocalSampleRate] = useState<number>(48000);
  const [localChannelCount, setLocalChannelCount] = useState<number>(2);
  const [showLeaveDialog, setShowLeaveDialog] = useState(false);
  const [leavePending, setLeavePending] = useState(false);
  // The leave dialog is up because the window was closed (or Quit chosen) in
  // the room: leaving is then followed by quitting.
  const [quitAfterLeave, setQuitAfterLeave] = useState(false);
  const quitAfterLeaveRef = useRef(quitAfterLeave);
  quitAfterLeaveRef.current = quitAfterLeave;

  // While the leave dialog stands the microphone is held muted: the person
  // may have thought the window closed and walked away, and nothing of their
  // room should go out meanwhile. The mute goes back to what it
  // was when the dialog is cancelled or the leave is over. Quitting keeps the
  // hold until the app ends.
  useEffect(() => {
    if (!showLeaveDialog) return;
    streamingHoldMute(true).catch((e) => console.error("Failed to hold the mute:", e));
    return () => {
      if (quitAfterLeaveRef.current) return;
      streamingHoldMute(false)
        .then(() => streamingStatus())
        .then((status) => setIsLocalMuted(status.is_muted))
        .catch((e) => console.error("Failed to lift the mute hold:", e));
    };
  }, [showLeaveDialog]);

  // Where the faders stand, as the backend has them (null until it has
  // answered). The microphone's mute is the audio's, read with its status.
  const [mixer, showMixer, setMixer] = useSnapshot(MIXER_CHANGED, mixerGet, "the mixer");
  const [isLocalMuted, setIsLocalMuted] = useState(false);
  // Whether the user hears their own input directly. Off at the start of every
  // session (the backend resets it) - a monitored microphone can feed back.
  const [isMonitoring, setIsMonitoring] = useState(false);

  // A package that cannot replace itself is only told that a newer release
  // exists. A helper's window draws the helped app's screen, and the
  // release is not the helper's to act on.
  const [newerVersion, setNewerVersion] = useState<string | null>(null);
  useEffect(() => {
    if (helping) return;
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listenEvent<string>(UPDATE_AVAILABLE, setNewerVersion)
      .then((stop) => {
        if (cancelled) {
          stop();
          return;
        }
        unlisten = stop;
        return updateNoticeGet().then((version) => version && setNewerVersion(version));
      })
      .catch((e) => console.error("Failed to read the newer release:", e));
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [helping]);

  const [setAsideFile, setSetAsideFile] = useState<string | null>(null);
  useEffect(() => {
    if (helping) return;
    configSetAsideFileGet()
      .then(setSetAsideFile)
      .catch((e) => console.error("Failed to read whether the settings were reset:", e));
  }, [helping]);

  const phase = session?.phase ?? "connecting_server";
  const room = session?.room ?? null;
  const participants = useMemo(() => room?.participants ?? [], [room]);
  const connectionId = session?.connection_id ?? null;
  const peerName = room?.peer_name ?? "";
  const phaseRef = useRef(phase);
  phaseRef.current = phase;

  // Update html lang attribute when language changes
  useEffect(() => {
    document.documentElement.lang = i18n.language;
  }, [i18n.language]);

  // Resize the main window to match the join screen (600x700) while
  // disconnected, and the connected screen (1134 wide) once connected.
  // Gated on the derived boolean (not the phase directly) so the handful of
  // non-connected phases a single connect attempt passes through
  // (connecting_server -> server_connected -> creating/joining) don't each
  // re-fire an identical, redundant resize.
  const isConnected = phase === "connected";
  const wasConnectedRef = useRef(isConnected);
  useEffect(() => {
    if (helping) return;
    if (wasConnectedRef.current === isConnected) return;
    wasConnectedRef.current = isConnected;
    const target = isConnected ? MIXER_WINDOW_SIZE : JOIN_WINDOW_SIZE;
    const minSize = isConnected ? MIXER_MIN_SIZE : JOIN_MIN_SIZE;
    windowResizeMain(target.width, target.height, minSize.width, minSize.height).catch((e) =>
      console.error("Failed to resize window:", e)
    );
  }, [isConnected, helping]);

  // Which step the app is at decides which buttons do anything, so its
  // transitions are the first thing a bug report needs. The backend
  // logs them too; this is what the screen saw.
  useEffect(() => {
    if (session === null) return;
    const from = previousPhase.current;
    const to = session.phase;
    previousPhase.current = to;
    if (from === to && to !== "error") return;
    const detail = to === "error" ? `: ${session.error}` : "";
    console.info(`[session] ${from ?? "(start)"} -> ${to}${detail}`);
  }, [session]);

  // Any change of the session ends a link error's stay: what the session
  // reports now is newer.
  useEffect(() => {
    setLinkError(null);
  }, [session?.revision]);

  // Load saved configuration. The connection itself is the backend's: it
  // starts as the app does (the device identity is created and
  // presented by the Rust side without any user interaction).
  useEffect(() => {
    // Load sample rate
    configGetSampleRate()
      .then(setLocalSampleRate)
      .catch((e) => console.log("Failed to load sample rate, using default:", e));
    // Load transmit channel count (mono/stereo)
    configGetTransmitChannels()
      .then(setLocalChannelCount)
      .catch((e) => console.log("Failed to load transmit channel count, using default:", e));
  }, []);

  // Read the URL fresh on every attempt (not just at mount): a retry after
  // changing it in the Settings window must show what it is now dialing, not
  // what it dialed the first time.
  useEffect(() => {
    if (phase !== "connecting_server" || helping) return;
    configGetEffectiveServerUrl()
      .then(setServerUrl)
      .catch((e) => console.log("Failed to load the signaling server URL:", e));
  }, [phase, helping]);

  // Every audio setting change is announced with this (settings.rs),
  // whether the settings window, a helping peer or a test made it, so the
  // mixer's quality badge reflects the change immediately instead of only
  // after an app restart. Mirrors the i18n:language-changed handling in App.tsx.
  // The announcement carries the settings now in effect, numbered: an older
  // one arriving after a newer one is ignored.
  const shownSettingsRevision = useRef(-1);
  const handleAudioConfigChanged = useCallback((settings: AudioSettings) => {
    if (settings.revision < shownSettingsRevision.current) return;
    shownSettingsRevision.current = settings.revision;
    setLocalSampleRate(settings.sample_rate);
    setLocalChannelCount(settings.transmit_channels);
  }, []);
  useWindowEvent<AudioSettings>(AUDIO_SETTINGS_CHANGED, handleAudioConfigChanged);

  const [reconnectPending, setReconnectPending] = useState(false);

  // The prompt only informs unless retrying does something.
  const handleReconnect = useCallback(async () => {
    setReconnectPending(true);
    try {
      await streamingReconnect();
    } catch (e) {
      console.error("Reconnect failed:", e);
    } finally {
      // The state comes back through the poll; clearing here just re-enables the
      // button so a second attempt is possible.
      setReconnectPending(false);
    }
  }, []);

  // The failure of any of these is the session's `error` phase, which is drawn,
  // and the failed call is in the log. An update refuses before the session is
  // touched, so that reason is shown from here.
  const showIfRefused = useCallback((e: unknown) => {
    if (getErrorCategory(String(e)) === "update.installing") setLinkError("update.installing");
  }, []);
  const enterRoom = useCallback((entry: Entry) => {
    if (entry.kind === "create") {
      sessionCreate().catch(showIfRefused);
      return;
    }
    if (entry.muted) setIsLocalMuted(true);
    sessionJoin(entry.code, entry.muted ? { muted: true } : {}).catch(async (e) => {
      showIfRefused(e);
      // Not entered: the microphone is as it was before.
      if (entry.muted) setIsLocalMuted((await streamingStatus()).is_muted);
    }).catch((e) => console.error("Failed to read the mute:", e));
  }, [showIfRefused]);

  // Every way into a room - create, a code, the test room, a link - asks which
  // name to use first, unless the person turned that off. When
  // the settings cannot be read the room is entered with the saved name rather
  // than keeping the person out.
  const [namePrompt, setNamePrompt] = useState<{ entry: Entry; initialName: string } | null>(null);
  const [namePending, setNamePending] = useState(false);
  const [nameError, setNameError] = useState<string | undefined>();
  const requestEntry = useCallback(
    (entry: Entry) => {
      configLoad()
        .then((config) => {
          if (config?.ask_name_on_entry !== true) {
            enterRoom(entry);
            return;
          }
          setNameError(undefined);
          setNamePrompt({
            entry,
            initialName: config.peer_name === DEFAULT_PEER_NAME ? t("session.entryName.guest") : config.peer_name,
          });
        })
        .catch((e) => {
          console.error("Failed to read whether to ask the name:", e);
          enterRoom(entry);
        });
    },
    [enterRoom, t]
  );
  const handleConfirmName = useCallback(
    async (name: string, remember: boolean) => {
      if (!namePrompt) return;
      setNamePending(true);
      try {
        await configSetPeerName(name);
        if (remember) await configSetAskNameOnEntry(false);
      } catch (e) {
        console.error("Failed to save the name:", e);
        setNameError(t("session.entryName.failed"));
        setNamePending(false);
        return;
      }
      setNamePending(false);
      setNamePrompt(null);
      enterRoom(namePrompt.entry);
    },
    [namePrompt, enterRoom, t]
  );
  const handleCancelName = useCallback(() => setNamePrompt(null), []);
  useEffect(() => {
    if (phase === "connected") setNamePrompt(null);
  }, [phase]);

  const handleCreateRoom = useCallback(() => requestEntry({ kind: "create" }), [requestEntry]);
  const handleJoinRoom = useCallback(
    (code: string) => requestEntry({ kind: "join", code }),
    [requestEntry]
  );
  // A link from another app opens the room with the microphone muted: nothing
  // the person pressed in this app started it, and they may not be looking at
  // it. They unmute when they mean to speak.
  const handleJoinRoomFromLink = useCallback(
    (code: string) => requestEntry({ kind: "join", code, muted: true }),
    [requestEntry]
  );
  const handleReconnectSignaling = useCallback(() => {
    sessionReconnect().catch(() => undefined);
  }, []);

  // An invite link from the OS joins the room it names. A link with a malformed
  // code surfaces as a room-level error instead of being dropped silently. In a
  // room, the link is not followed and the person is told so: the room goes on.
  //
  // The backend keeps the link until it is taken here, so one that comes before
  // there is a connection, or while a room is being entered, waits for its turn.
  const [linkArrivals, setLinkArrivals] = useState(0);
  const handleLinkArrived = useCallback(() => setLinkArrivals((n) => n + 1), []);
  useWindowEvent(INVITE_LINK_ARRIVED, handleLinkArrived);
  const [linksNotOpened, setLinksNotOpened] = useState(0);
  const [linkNoticeVisible, setLinkNoticeVisible] = useState(false);
  const linkCanBeRead =
    phase === "connected" || (connectionId !== null && (phase === "server_connected" || phase === "error"));
  const handleJoinRoomFromLinkRef = useRef(handleJoinRoomFromLink);
  handleJoinRoomFromLinkRef.current = handleJoinRoomFromLink;
  useEffect(() => {
    // A link opened on the helper's machine is not for the helped app to join.
    if (!linkCanBeRead || helping) return;
    // Not dropped when the effect ends meanwhile: what was taken is not there to take again.
    inviteLinkTake()
      .then((urls) => {
        const link = readOpenedLink(urls);
        if (link === null) return;
        if (phaseRef.current === "connected") {
          setLinksNotOpened((n) => n + 1);
        } else if (link.kind === "invite") {
          handleJoinRoomFromLinkRef.current(link.code);
        } else {
          setLinkError("invite.invalidLink");
        }
      })
      // Deep links are a convenience; the invite code field still works.
      .catch((e) => console.warn("Could not read the invite link:", e));
  }, [linkCanBeRead, helping, linkArrivals]);
  useEffect(() => {
    if (linksNotOpened === 0) return;
    setLinkNoticeVisible(true);
    const timer = setTimeout(() => setLinkNoticeVisible(false), LINK_NOTICE_MS);
    return () => clearTimeout(timer);
  }, [linksNotOpened]);

  // Helping with settings. Its events come from the backend as the
  // room's events are read.
  const settingsHelp = useSettingsHelp(connectionId, participants);
  // Asking participants to buffer longer, and their asks of this app
  // A helper's window shows the helped app's room and changes none of its buffers.
  const bufferRequests = useBufferRequests(helping ? null : connectionId, participants);
  // A helper's window shows the helped app's room: it does not record it
  const recording = useRoomRecording(phase === "connected" && !helping);
  const alignment = useRoomAlignment(phase === "connected" && !helping);
  const settingsHelpEventRef = useRef(settingsHelp.onEvent);
  settingsHelpEventRef.current = settingsHelp.onEvent;
  const handleSettingsHelpEvent = useCallback(
    (event: HelpEvent) => settingsHelpEventRef.current(event),
    []
  );
  useWindowEvent<HelpEvent>(SESSION_SETTINGS_HELP, handleSettingsHelpEvent);

  // While someone helps this app, the two screens show each other where their
  // person is pointing and focusing. A helper's window does it in `HelperScreen`.
  const helpedBy = helping ? null : settingsHelp.helpedBy;
  const presence = useHelpPresence({
    role: "helped",
    enabled: helpedBy !== null,
    peerName: helpedBy ?? "",
  });

  // Footer indicator inputs: the room as one, which is doing as well as its
  // worst link. The quality band comes from the core library;
  // nothing here re-derives it from RTT and loss.
  const overall = useMemo(() => overallLink(links), [links]);

  // A participant who left has no breakdown to keep open: one who comes back
  // starts closed.
  useEffect(() => {
    setDetailPeerId((open) =>
      open !== null && participants.some((p) => p.id === open) ? open : null
    );
  }, [participants]);
  const detailParticipant = participants.find((p) => p.id === detailPeerId);
  const indicatorStatus: ConnectionStatus = useMemo(() => {
    if (overall.trouble !== null) return overall.trouble;
    if (phase === "connected") return "connected";
    if (phase === "connecting_server") return "connecting";
    return "disconnected";
  }, [overall.trouble, phase]);

  // The names of the participants `of` are the links to, for a message about them
  const namesOf = useCallback(
    (of: PeerLinkStatus[]) =>
      of
        .map((link) => participants.find((p) => p.id === link.peer_id)?.name)
        .filter((name): name is string => name !== undefined)
        .join(t("session.names.separator")),
    [participants, t]
  );

  // Bandwidth warning. Bitrate adaptation is out of scope, so a narrow
  // link is reported rather than worked around.
  //
  // "no_signal" (zero bytes in the last interval) is reported separately from
  // "insufficient": no packets arriving at all is a dead connection, not a
  // narrow link, and must not be worded as a bandwidth problem.
  //
  // Each link has its own reading. The worst one is what is said; with several
  // participants, whose packets are not arriving is said too.
  const worstBandwidth = useMemo(() => worstBandwidthLink(links), [links]);
  const bandwidthWarning = useMemo(() => {
    const status = worstBandwidth?.network?.bandwidth_status;
    if (!status || status === "sufficient") return null;
    if (status === "no_signal") {
      const silent = links.filter((link) => link.network?.bandwidth_status === "no_signal");
      return participants.length > 1
        ? t("session.bandwidth.noSignalFrom", { names: namesOf(silent) })
        : t("session.bandwidth.noSignal");
    }
    const requiredMbps = ((worstBandwidth?.network?.required_bps ?? 0) / 1_000_000).toFixed(1);
    if (status === "insufficient") {
      return t("session.bandwidth.insufficient", { required: requiredMbps });
    }
    return t("session.bandwidth.marginal");
  }, [worstBandwidth, links, participants.length, namesOf, t]);

  // The links automatic recovery gave up on. The person is asked whether to
  // try again; with several participants, told with whom.
  const reconnectPrompt = useMemo(() => {
    const lost = links.filter((link) => link.connection_state === "failed");
    if (lost.length === 0) return null;
    return participants.length > 1
      ? t("session.reconnect.promptWith", { names: namesOf(lost) })
      : t("session.reconnect.prompt", { reason: lost[0].connection_error ?? "" });
  }, [links, participants.length, namesOf, t]);

  // Warn once per band change rather than on every poll.
  useEffect(() => {
    const status = worstBandwidth?.network?.bandwidth_status ?? null;
    if (status !== warnedBandwidth) {
      if (status && status !== "sufficient") {
        console.warn(`Bandwidth ${status}: ${bandwidthWarning}`);
      }
      setWarnedBandwidth(status);
    }
  }, [worstBandwidth, warnedBandwidth, bandwidthWarning]);

  useEffect(() => {
    if (delayAdjustments === 0) {
      setDelayNoticeVisible(false);
      return;
    }
    setDelayNoticeVisible(true);
    const timer = setTimeout(() => setDelayNoticeVisible(false), DELAY_NOTICE_MS);
    return () => clearTimeout(timer);
  }, [delayAdjustments]);

  const fallbacksShown = fallbackKey(fallbacks);
  useEffect(() => {
    if (fallbacksShown === "") {
      setFallbackNoticeVisible(false);
      return;
    }
    setFallbackNoticeVisible(true);
    const timer = setTimeout(() => setFallbackNoticeVisible(false), DEVICE_OPENING_NOTICE_MS);
    return () => clearTimeout(timer);
  }, [fallbacksShown]);

  const longPeriodsShown = longPeriodKey(longPeriods);
  useEffect(() => {
    if (longPeriodsShown === "") {
      setLongPeriodNoticeVisible(false);
      return;
    }
    setLongPeriodNoticeVisible(true);
    const timer = setTimeout(() => setLongPeriodNoticeVisible(false), DEVICE_OPENING_NOTICE_MS);
    return () => clearTimeout(timer);
  }, [longPeriodsShown]);

  // Poll streaming status for latency and audio level when connected
  useEffect(() => {
    if (phase !== "connected") {
      setLinks([]);
      setDetailPeerId(null);
      setDeviceProblems([]);
      setLongPeriods([]);
      setFallbacks([]);
      setWarnedBandwidth(null);
      setDelayAdjustments(0);
      setInputLevel(0);
      setOutputLevel(0);
      setIsMonitoring(false);
      return;
    }

    // A reading is asked for only once the last has come back: across the relay
    // a reading takes as long as it takes, and asking again meanwhile would only
    // queue readings behind it.
    let reading = false;
    const pollStats = async () => {
      // A helper's window reads the helped app's meters across the relay, so it
      // does so only while it can be seen.
      if (reading || (helping && document.visibilityState === "hidden")) return;
      reading = true;
      try {
        const status = await streamingStatus();
        // Whether or not a session is active: one that could not open its
        // device never became active
        setDeviceProblems(status.device_problems);
        const opened = wasapiFallbacks(status);
        setFallbacks((shown) => (fallbackKey(shown) === fallbackKey(opened) ? shown : opened));
        const long = status.long_periods ?? [];
        setLongPeriods((shown) => (longPeriodKey(shown) === longPeriodKey(long) ? shown : long));
        // With no session there are no links: the last ones must not stay up
        setLinks(status.is_active ? status.peers : []);
        if (status.is_active) {
          setDelayAdjustments(status.audio_quality?.delay_adjustments ?? 0);
          setAdjustedDelayMs(status.audio_quality?.adjusted_delay_ms ?? 0);
          setIsLocalMuted(status.is_muted);
          setIsMonitoring(status.is_monitoring);
          setInputLevel(status.input_level);
          setOutputLevel(status.output_level);
        }
      } catch (e) {
        console.error("Failed to get streaming status:", e);
      } finally {
        reading = false;
      }
    };

    // Initial poll
    pollStats();

    return pollEvery(METER_INTERVAL_MS, pollStats);
  }, [phase, helping]);

  // Handle settings click
  const handleSettingsClick = () => {
    onSettingsClick?.();
  };

  // Copy the current room invite code to the clipboard
  const handleCopyCode = useCallback((code: string) => {
    navigator.clipboard?.writeText(code).catch((e) =>
      console.error("Failed to copy invite code:", e)
    );
  }, []);

  // What the menu bar asks of this screen (`src-tauri/src/menu.rs`). The menu
  // only offers each of these when it can be done, and the checks here keep a
  // late or stray request from doing it anyway. A helper's window is the helped
  // app's screen, which the helper's own menu has no say over.
  const testRoomCode = session?.test_room_invite_code ?? null;
  const menuActionRef = useRef<(action: string) => void>(() => undefined);
  menuActionRef.current = (action: string) => {
    if (helping) return;
    const canEnterRoom = connectionId !== null && (phase === "server_connected" || phase === "error");
    switch (action) {
      case "create_room":
        if (canEnterRoom) handleCreateRoom();
        break;
      case "join_room":
        if (canEnterRoom) document.getElementById("invite-code")?.focus();
        break;
      case "test_room":
        if (canEnterRoom && testRoomCode) handleJoinRoom(testRoomCode);
        break;
      case "copy_invite_code":
        if (room?.invite_code) handleCopyCode(room.invite_code);
        break;
      case "leave_room":
        if (phase === "connected") setShowLeaveDialog(true);
        break;
      case "ask_for_help":
        if (phase === "connected" && settingsHelp.canAsk) settingsHelp.openAsk();
        break;
      case "quit_requested":
        // The backend held the close back because we were in a room. If we
        // have left since, there is nothing to confirm.
        if (phase === "connected") {
          setQuitAfterLeave(true);
          setShowLeaveDialog(true);
        } else {
          void windowQuitApp();
        }
        break;
    }
  };
  // Stable, so the listener is not taken down and put up again on every render.
  const handleMenuAction = useCallback((action: string) => menuActionRef.current(action), []);
  useWindowEvent<string>(MENU_ACTION, handleMenuAction);

  // Confirm leaving from the leave dialog. Keeps the dialog open in its
  // "pending" state until the leave
  // completes - the connected screen (and this dialog with it) then
  // unmounts naturally once the phase flips away from "connected".
  const handleConfirmLeave = async () => {
    setLeavePending(true);
    try {
      await sessionLeave();
      setInviteCode("");
    } catch {
      // What the screen shows is the session's `error` phase.
    } finally {
      setLeavePending(false);
      setShowLeaveDialog(false);
    }
    // Quitting follows even if leaving failed (the server dropped the
    // connection first, say): the person asked to be out of the room and of
    // the app, and the app ending drops the connection anyway.
    if (quitAfterLeave) {
      windowQuitApp().catch(() => setQuitAfterLeave(false));
    }
  };

  const handleCancelLeave = () => {
    setShowLeaveDialog(false);
    setQuitAfterLeave(false);
  };

  // Handle channel volume change from MixerPanel. The fader moves at once; the
  // backend's announcement then says where it stands.
  const handleChannelVolumeChange = useCallback(async (channelId: string, volume: number) => {
    setMixer((prev) =>
      prev &&
      (channelId === "local"
        ? { ...prev, local: { ...prev.local, volume } }
        : withPeer(prev, channelId, { volume }))
    );
    try {
      showMixer(
        channelId === "local"
          ? await mixerSetLocalVolume(volume)
          : await mixerSetPeerVolume(channelId, volume)
      );
    } catch (e) {
      console.error("Failed to set the volume:", e);
    }
  }, [showMixer]);

  // Handle channel pan change from MixerPanel
  const handleChannelPanChange = useCallback(async (channelId: string, pan: number) => {
    setMixer((prev) =>
      prev &&
      (channelId === "local"
        ? { ...prev, local: { ...prev.local, pan } }
        : withPeer(prev, channelId, { pan }))
    );
    try {
      showMixer(
        channelId === "local"
          ? await mixerSetLocalPan(pan)
          : await mixerSetPeerPan(channelId, pan)
      );
    } catch (e) {
      console.error("Failed to set the pan:", e);
    }
  }, [showMixer]);

  // Handle channel mute toggle from MixerPanel
  const handleChannelMuteToggle = useCallback(async (channelId: string) => {
    if (channelId === "local") {
      try {
        const newMuteState = !isLocalMuted;
        await streamingSetMute(newMuteState);
        setIsLocalMuted(newMuteState);
      } catch (e) {
        console.error("Failed to toggle mute:", e);
      }
    } else {
      try {
        const muted = !(mixer?.peers[channelId] ?? DEFAULT_PEER_STRIP).muted;
        showMixer(await mixerSetPeerMuted(channelId, muted));
      } catch (e) {
        console.error("Failed to toggle mute:", e);
      }
    }
  }, [isLocalMuted, mixer, showMixer]);

  // Handle monitor toggle from the local channel strip
  const handleChannelMonitorToggle = useCallback(async () => {
    try {
      const enabled = !isMonitoring;
      await streamingSetMonitoring(enabled);
      setIsMonitoring(enabled);
    } catch (e) {
      console.error("Failed to toggle monitoring:", e);
    }
  }, [isMonitoring]);

  // Channels array for MixerPanel. useMemo (not useCallback) because this is
  // consumed as a value (`channels={mixerChannels}`), never called as a
  // function — a useCallback here would memoize a function reference that's
  // immediately invoked, which achieves nothing.
  const local = mixer?.local ?? DEFAULT_LOCAL_STRIP;
  const mixerChannels = useMemo((): MixerChannel[] => {
    const channels: MixerChannel[] = [];

    // Local (self) channel
    channels.push({
      id: "local",
      name: peerName,
      type: "local",
      sampleRate: localSampleRate,
      channelCount: localChannelCount,
      levelL: isLocalMuted ? 0 : inputLevel,
      levelR: isLocalMuted ? 0 : inputLevel, // Mono input shown as dual
      volume: local.volume,
      pan: local.pan,
      isMuted: isLocalMuted,
      isMonitoring,
    });

    // Peer channels
    if (phase === "connected") {
      participants.filter((peer) => !peer.audio_mismatch).forEach((peer) => {
        const peerState = mixer?.peers[peer.id] ?? DEFAULT_PEER_STRIP;
        // Their own audio settings and their own level, from the
        // link to them
        const link = links.find((l) => l.peer_id === peer.id);
        const level = peerState.muted ? 0 : (link?.level ?? 0);
        channels.push({
          id: peer.id,
          name: peer.name,
          type: "remote",
          sampleRate: link?.peer_audio?.sample_rate ?? 48000,
          channelCount: link?.peer_audio?.channel_count ?? 2,
          levelL: level,
          levelR: level,
          volume: peerState.volume,
          pan: peerState.pan,
          isMuted: peerState.muted,
          dropout: link?.dropout ?? null,
          unstable: link?.unstable ?? false,
        });
      });
    }

    return channels;
  }, [local, isLocalMuted, isMonitoring, peerName, localSampleRate, localChannelCount, inputLevel, phase, participants, mixer, links]);

  // Map the session to ConnectionPanel state
  const getConnectionPanelState = (): ConnectionState => {
    if (linkError !== null) return "error";
    switch (phase) {
      case "connecting_server":
      case "creating":
      case "joining":
        return "connecting";
      case "error":
        return "error";
      default:
        return "idle";
    }
  };

  // What went wrong, for the ConnectionPanel
  const sessionError = linkError === null && phase === "error" ? (session?.error ?? "") : null;
  const describeFailure = () => {
    if (linkError !== null) return formatCategoryForDisplay(linkError, t);
    if (sessionError !== null) {
      return session?.error_code
        ? formatRefusalForDisplay(session.error_code, sessionError, t)
        : formatErrorForDisplay(sessionError, t, i18n.language);
    }
    return null;
  };

  const reconnectCode = session?.signaling_reconnect_error_code;
  const reconnectCannotSucceed = reconnectCode != null && FINAL_REFUSALS.includes(reconnectCode);

  const describeReconnectFailure = (): string => {
    const code = reconnectCode;
    const serverMessage = session?.signaling_reconnect_error ?? "";
    // The audio runs between the apps, not through the server
    const audioGoesOn = links.some((link) => link.connection_state === "connected");
    if (code === "update_required") {
      return t(
        audioGoesOn
          ? "session.signalingReconnect.updateRequired"
          : "session.signalingReconnect.updateRequiredNoAudio"
      );
    }
    if (code === "room_not_found") {
      return t(
        audioGoesOn
          ? "session.signalingReconnect.roomGone"
          : "session.signalingReconnect.roomGoneNoAudio"
      );
    }
    const reason =
      code && code !== "unknown"
        ? formatRefusalForDisplay(code, serverMessage, t).title
        : serverMessage;
    return t(
      audioGoesOn
        ? "session.signalingReconnect.failedAudioGoesOn"
        : "session.signalingReconnect.failed",
      { reason }
    );
  };

  // Get error message for ConnectionPanel
  const getErrorMessage = (): string | undefined => {
    const formatted = describeFailure();
    return formatted ? `${formatted.title}: ${formatted.message}` : undefined;
  };

  // Cancel or retry the connection: drop what there is and connect again. The
  // URL is read again here as well, because cancelling an attempt that is
  // already "connecting" leaves the phase as it was.
  const handleCancelConnection = useCallback(() => {
    configGetEffectiveServerUrl()
      .then(setServerUrl)
      .catch((e) => console.log("Failed to load the signaling server URL:", e));
    sessionConnect().catch(() => undefined);
  }, []);

  // Render connection panel for non-connected states
  const renderConnectionPanel = () => {
    const panelState = getConnectionPanelState();
    const errorMessage = getErrorMessage();
    // A connectionId means the signaling server round-trip that created it
    // already succeeded, so an "error" here is about the room (invalid code,
    // full room), not about reaching the server at all.
    const errorKind: ConnectionErrorKind = connectionId === null ? "server" : "room";

    return (
      <div className="main-connection-panel-wrapper">
        <ConnectionPanel
          state={panelState}
          code={inviteCode}
          errorMessage={errorMessage}
          errorKind={errorKind}
          rawErrorMessage={sessionError ?? undefined}
          serverUrl={serverUrl}
          connected={connectionId !== null}
          notConnectedReason={t("session.notConnected.reason")}
          onCreateRoom={handleCreateRoom}
          onJoinRoom={handleJoinRoom}
          onCodeChange={setInviteCode}
          onCancel={handleCancelConnection}
          onRetry={handleCancelConnection}
          onOpenSettings={handleSettingsClick}
          onCheckConnection={onCheckConnectionClick}
          title="jamuru"
          welcomeTitle={t("session.welcome.title")}
          welcomeSubtitle={t("session.welcome.subtitle")}
          createRoomText={t("session.create.button")}
          orText={t("common.label.or")}
          codeLabel={t("session.invite.joinByCode")}
          codePlaceholder={t("session.join.placeholder")}
          joinText={t("session.join.button")}
          connectingText={
            phase === "connecting_server"
              ? t("signaling.connecting")
              : phase === "creating"
                ? t("session.create.loading")
                : t("session.join.loading")
          }
          cancelText={t("common.button.cancel")}
          testRoomCode={session?.test_room_invite_code ?? undefined}
          testRoomTitle={t("session.testRoom.title")}
          testRoomDescription={t("session.testRoom.description")}
        />
      </div>
    );
  };

  // Render the connected session screen: a 3-column layout
  // (room sidebar | mixer | chat) with a header and status footer,
  // (Storybook: Screens/Main).
  const renderConnectedState = () => {
    if (phase !== "connected") return null;

    // The invite code as the server reported it. No fallback derived from the
    // room's UUID: those six characters look exactly like an invite code but
    // no room can be joined with them, so a participant who copied it could
    // not invite anyone.
    const roomCode = room?.invite_code ?? "";
    const participantCount = participants.filter((p) => !p.departed).length + 1;
    // Whose audio takes longest to go there and back is marked
    const slowest = slowestPeerId(links);

    return (
      <>
        <header className="main-header">
          <span className="main-header__logo">jamuru</span>
          <div className="main-header__actions">
            <button
              type="button"
              className="main-header__icon-btn"
              onClick={handleSettingsClick}
              aria-label={t("settings.title")}
              title={t("settings.title")}
            >
              <SettingsIcon />
            </button>
          </div>
        </header>

        <div className="main-body" data-testid="session">
          {/* Room / participants sidebar */}
          <aside className="room-sidebar" data-testid="room-sidebar">
            <div className="room-sidebar__room">
              <span className="room-sidebar__room-label">{t("session.room.label")}</span>
              <div className="room-sidebar__code">
                <span className="room-sidebar__code-text" data-testid="room-code">{roomCode}</span>
                <button
                  type="button"
                  className="room-sidebar__copy"
                  onClick={() => handleCopyCode(roomCode)}
                  aria-label={t("session.invite.copy")}
                  title={t("session.invite.copy")}
                >
                  <CopyIcon />
                </button>
              </div>
            </div>

            <div className="room-sidebar__divider" />

            <div className="room-sidebar__participants">
              <span className="room-sidebar__participants-label">
                {t("session.participant.title", { count: participantCount })}
              </span>
              <ul className="room-sidebar__participant-list" data-testid="participant-list">
                <li className="participant participant--self">
                  <span className="participant__summary">
                    <span className="participant__info">
                      <span className="participant__icon participant__icon--self">
                        <UserIcon />
                      </span>
                      <span className="participant__name">{peerName}</span>
                    </span>
                    {recording.status.recording && <RecordingMark />}
                  </span>
                </li>
                {participants.map((participant) => {
                  // The link to them: its latency while it is up, and
                  // otherwise how it is doing
                  const link = links.find((l) => l.peer_id === participant.id);
                  const mismatch = participant.audio_mismatch ?? null;
                  const trouble = mismatch ? null : linkTrouble(link);
                  const latency = measuredLatency(link);
                  const isSlowest = slowest === participant.id;
                  return (
                  <li
                    key={participant.id}
                    className="participant"
                    data-testid="participant"
                    data-peer-id={participant.id}
                    data-link={mismatch ? "none" : (trouble ?? "connected")}
                    data-departed={participant.departed ? "true" : undefined}
                  >
                    <button
                      type="button"
                      className="participant__summary"
                      data-testid="participant-toggle"
                      aria-haspopup="dialog"
                      disabled={mismatch !== null}
                      onClick={() => setDetailPeerId(participant.id)}
                    >
                      <span className="participant__info">
                        <span className="participant__icon">
                          <UserIcon />
                        </span>
                        <span className="participant__name">{participant.name}</span>
                      </span>
                      {recording.status.peers.includes(participant.id) && <RecordingMark />}
                      {participant.departed && (
                        <span className="participant__departed" data-testid="participant-departed">
                          {t("session.participant.departed")}
                        </span>
                      )}
                      {trouble !== null && (
                        <span
                          className={`participant__link participant__link--${trouble}`}
                          data-testid="participant-link"
                        >
                          {t(`status.${trouble}`)}
                        </span>
                      )}
                      {latency && (
                        <span
                          className={
                            isSlowest
                              ? "participant__latency participant__latency--highest"
                              : "participant__latency"
                          }
                          data-testid="participant-latency"
                          title={isSlowest ? t("session.participant.highestLatency") : undefined}
                        >
                          <span className="participant__latency-item">
                            <span className="participant__latency-arrow">↑</span>
                            {Math.round(latency.upstream_total_ms)}ms
                          </span>
                          <span className="participant__latency-item">
                            <span className="participant__latency-arrow">↓</span>
                            {Math.round(latency.downstream_total_ms)}ms
                          </span>
                        </span>
                      )}
                    </button>
                    {mismatch && (
                      <p
                        className="participant__mismatch"
                        data-testid="participant-audio-mismatch"
                      >
                        {t(
                          mismatch === "you_must_update"
                            ? "session.participant.audioMismatch.youMustUpdate"
                            : "session.participant.audioMismatch.theyMustUpdate"
                        )}
                      </p>
                    )}
                    {link && (
                      <DropoutNotice dropout={link.dropout} unstable={link.unstable} variant="row" />
                    )}
                  </li>
                  );
                })}
              </ul>
              {!helping && settingsHelp.canAsk && (
                <button
                  type="button"
                  className="room-sidebar__ask-help"
                  data-testid="settings-help-ask-open"
                  onClick={settingsHelp.openAsk}
                >
                  {t("settingsHelp.ask.button")}
                </button>
              )}
            </div>

            <div className="room-sidebar__divider" />

            <MasterSection levelL={outputLevel} levelR={outputLevel} />

            {!helping && (
              <RecordingPanel
                recording={recording.status.recording}
                seconds={recording.status.seconds}
                fileName={recording.status.file_name}
                withSelf={recording.withSelf}
                last={recording.status.last}
                error={recording.error}
                busy={recording.busy}
                onWithSelfChange={recording.setWithSelf}
                onStart={recording.start}
                onStop={recording.stop}
                onOpenFolder={recording.openFolder}
              />
            )}

            {!helping && (
              <AlignmentPanel
                status={alignment.status}
                participants={participants}
                ownId={room?.peer_id ?? null}
                error={alignment.error}
                onChange={alignment.change}
              />
            )}

            {/* Leaving is the helped person's own. */}
            {!helping && (
              <button
                type="button"
                className="room-sidebar__leave"
                data-testid="leave-room"
                onClick={() => setShowLeaveDialog(true)}
              >
                <span>{t("session.leave.button")}</span>
                <LogOutIcon />
              </button>
            )}
          </aside>

          {/* Mixer */}
          <div className="main-mixer-column">
            {settingsHelp.bars}
            <MixerPanel
              channels={mixerChannels}
              onChannelVolumeChange={handleChannelVolumeChange}
              onChannelPanChange={handleChannelPanChange}
              onChannelMuteToggle={handleChannelMuteToggle}
              onChannelMonitorToggle={handleChannelMonitorToggle}
            />
          </div>

          {/* Chat (docked column). Speaking is the helped person's own. */}
          {!helping && (
            <div className="main-chat-column">
              <ChatPanelAdapter connId={connectionId} myPeerId={room?.peer_id ?? null} />
            </div>
          )}
        </div>

        <footer className="main-footer">
          <div className="main-footer__status">
            <ConnectionIndicator
              status={indicatorStatus}
              quality={overall.quality}
              showLatency={false}
            />
          </div>
        </footer>

        <ToastStack>
          {settingsHelp.toast}
          {bufferRequests.toast}
          {recording.toast}
          {linkNoticeVisible && <Toast type="warning" message={t("notification.inviteLinkInRoom")} />}
          {delayNoticeVisible && <Toast type="success" message={t("notification.delayAdjusted", { ms: Number(adjustedDelayMs.toFixed(1)) })} />}
          {bandwidthWarning && <Toast type="warning" message={bandwidthWarning} />}
          {deviceProblems.map((problem) => (
            <Toast
              key={problem.side}
              type="error"
              message={t(`notification.deviceProblem.${problem.trouble}.${problem.side}`, {
                name: problem.device
                  ? t("notification.deviceProblem.named", { device: problem.device })
                  : "",
                rate: problem.sample_rate,
              })}
            />
          ))}
          {fallbackNoticeVisible &&
            fallbacks.map((fallback) => (
              <Toast
                key={`wasapi-${fallback.side}`}
                type="warning"
                message={t(`notification.wasapiFallback.${fallback.failure}.${fallback.side}`, {
                  mode: t(`notification.wasapiFallback.mode.${fallback.asked}`),
                })}
              />
            ))}
          {longPeriodNoticeVisible &&
            longPeriods.map((long) => (
              <Toast
                key={`long-period-${long.side}`}
                type="warning"
                message={t(
                  long.alternatives.length > 0
                    ? `notification.longPeriod.alternatives.${long.side}`
                    : `notification.longPeriod.${long.side}`,
                  { ms: Math.round(long.delay_ms), devices: long.alternatives.join(" / ") },
                )}
              />
            ))}
          {reconnectPrompt && (
            <div className="toast-stack__row">
              <Toast type="error" message={reconnectPrompt} />
              <button
                type="button"
                className="main-footer__reconnect"
                onClick={handleReconnect}
                disabled={reconnectPending}
              >
                {t("session.reconnect.retry")}
              </button>
            </div>
          )}
          {participants.some((p) => p.audio_mismatch === "you_must_update") && (
            <Toast type="warning" message={t("session.audioMismatch.youMustUpdate")} />
          )}
          {session?.signaling_reconnect === "reconnecting" && (
            <Toast type="warning" message={t("session.signalingReconnect.inProgress")} />
          )}
          {session?.signaling_reconnect === "failed" && (
            <div className="toast-stack__row">
              <Toast type="error" message={describeReconnectFailure()} />
              {!reconnectCannotSucceed && (
                <button
                  type="button"
                  className="main-footer__reconnect"
                  onClick={handleReconnectSignaling}
                >
                  {t("session.reconnect.retry")}
                </button>
              )}
            </div>
          )}
        </ToastStack>

        {settingsHelp.overlays}
        {bufferRequests.overlays}
        {helpedBy !== null && <SettingsHelpMirror name={helpedBy} open={presence.remotePanelOpen} />}
        {presence.marks}

        {detailParticipant && (
          <PeerLinkDialog
            peerId={detailParticipant.id}
            peerName={detailParticipant.name}
            askable={(detailParticipant.features ?? []).includes(PEER_MESSAGE_FEATURE)}
            requests={helping ? undefined : bufferRequests}
            link={links.find((l) => l.peer_id === detailParticipant.id)}
            localSampleRate={localSampleRate}
            onClose={() => setDetailPeerId(null)}
          />
        )}

        <LeaveDialog
          open={showLeaveDialog}
          pending={leavePending}
          onConfirm={handleConfirmLeave}
          onCancel={handleCancelLeave}
          title={t("session.leave.confirmMessage")}
          pendingTitle={t("session.leave.pending")}
          confirmLabel={quitAfterLeave ? t("session.leave.quitButton") : t("session.leave.confirmButton")}
          cancelLabel={t("common.button.cancel")}
        />
      </>
    );
  };

  // Check if we should show connection panel (not connected to a room)
  const showConnectionPanel = phase !== "connected";

  // A helper has nothing to join or create: until the helped app is in its room
  // there is only this.
  if (helping && showConnectionPanel) {
    return (
      <div className="main-screen">
        <main className="main-content main-content--flush">
          <p className="main-helper-waiting" role="status" data-testid="settings-help-window-waiting">
            {t("settingsHelp.window.waiting", { name: helper.name })}
          </p>
        </main>
      </div>
    );
  }

  return (
    <div className="main-screen">
      {newerVersion && (
        <p className="main-update-notice" role="status" data-testid="update-notice">
          {t("notification.newerRelease", { version: newerVersion })}
        </p>
      )}
      {setAsideFile && (
        <p className="main-update-notice" role="status" data-testid="settings-reset-notice">
          {t("notification.settingsReset", { file: setAsideFile })}
        </p>
      )}
      {showConnectionPanel ? (
        <main className="main-content main-content--flush">
          {renderConnectionPanel()}
          <EntryNameDialog
            open={namePrompt !== null}
            initialName={namePrompt?.initialName ?? ""}
            confirmLabel={namePrompt?.entry.kind === "create" ? t("session.create.button") : t("session.join.button")}
            pending={namePending}
            error={nameError}
            onConfirm={handleConfirmName}
            onCancel={handleCancelName}
          />
        </main>
      ) : (
        renderConnectedState()
      )}
    </div>
  );
}

function SettingsIcon() {
  return (
    <svg
      width="18"
      height="18"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <circle cx="12" cy="12" r="3" />
      <path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1 0 2.83 2 2 0 0 1-2.83 0l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-2 2 2 2 0 0 1-2-2v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83 0 2 2 0 0 1 0-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1-2-2 2 2 0 0 1 2-2h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 0-2.83 2 2 0 0 1 2.83 0l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 2-2 2 2 0 0 1 2 2v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 0 2 2 0 0 1 0 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 2 2 2 2 0 0 1-2 2h-.09a1.65 1.65 0 0 0-1.51 1z" />
    </svg>
  );
}

function CopyIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <rect width="14" height="14" x="8" y="8" rx="2" ry="2" />
      <path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2" />
    </svg>
  );
}

function UserIcon() {
  return (
    <svg
      width="14"
      height="14"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2" />
      <circle cx="12" cy="7" r="4" />
    </svg>
  );
}

function LogOutIcon() {
  return (
    <svg
      width="16"
      height="16"
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth="2"
      strokeLinecap="round"
      strokeLinejoin="round"
    >
      <path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4" />
      <polyline points="16 17 21 12 16 7" />
      <line x1="21" x2="9" y1="12" y2="12" />
    </svg>
  );
}

export default MainScreen;
