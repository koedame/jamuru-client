/**
 * MainScreen: draws the session the backend owns.
 *
 * Which step the app is at, the room and who is in it, and the audio link are
 * the backend's - its own tests cover the rules (`src-tauri/src/session`).
 * What the screen does is draw the snapshot it reads and hears, and ask for
 * one operation at a time.
 */

import { describe, it, expect, afterAll, beforeAll, beforeEach, vi } from 'vitest';
import { act, render, screen, waitFor, fireEvent, within } from '@testing-library/react';

import i18n from '../i18n';
import en from '../../locales/en.json';
import { MainScreen } from './MainScreen';
import type {
  AudioEncryption,
  AudioQuality,
  DeviceProblem,
  MixerSnapshot,
  PeerLinkStatus,
  SessionSnapshot,
  StreamingStatus,
} from '../lib/tauri';

const invoke = vi.hoisted(() => vi.fn());
/** What the screen listens for, by event name. */
const listeners = vi.hoisted(() => new Map<string, (event: { payload: unknown }) => void>());

vi.mock('@tauri-apps/api/core', () => ({ invoke }));
/** How many times the chat panel has been drawn. */
const chatPanelDraws = vi.hoisted(() => ({ count: 0 }));
vi.mock('../components/ChatPanel/ChatPanel', async () => {
  const actual = await vi.importActual<typeof import('../components/ChatPanel/ChatPanel')>(
    '../components/ChatPanel/ChatPanel'
  );
  return {
    ...actual,
    ChatPanel: (props: Parameters<typeof actual.ChatPanel>[0]) => {
      chatPanelDraws.count += 1;
      return actual.ChatPanel(props);
    },
  };
});
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, handler);
    return Promise.resolve(() => listeners.delete(name));
  }),
  emit: vi.fn(),
  emitTo: vi.fn(),
}));

function snapshot(changes: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return {
    revision: 1,
    phase: 'server_connected',
    connection_id: 1,
    test_room_invite_code: null,
    joining_code: null,
    error: null,
    room: null,
    signaling_reconnect: 'idle',
    signaling_reconnect_error: null,
    signaling_reconnect_error_code: null,
    error_code: null,
    streaming_peer_ids: [],
    streaming_peer_id: null,
    ...changes,
  };
}

function inRoom(changes: Partial<SessionSnapshot> = {}): SessionSnapshot {
  return snapshot({
    phase: 'connected',
    room: {
      room_id: 'room-1',
      invite_code: 'ABC234XYZ',
      peer_id: 'me',
      peer_name: 'Me',
      participants: [{ id: 'b', name: 'Aki', features: ['peer_message'] }],
    },
    ...changes,
  });
}

/** What the backend says the session is, for `session_get`. */
let current: SessionSnapshot | Promise<SessionSnapshot>;
/** Where the backend says the faders stand, for `mixer_get`. */
let mixerNow: MixerSnapshot;
/** The devices the backend says it could not open, for `streaming_status`. */
let statusDeviceProblems: DeviceProblem[];
/** How the backend says the session's WASAPI devices were opened, for `streaming_status`. */
let statusWasapiOpened: StreamingStatus['wasapi_opened'];
/** Whether the backend says the audio to the peer is encrypted, for `streaming_status`; `null` while no session runs. */
let statusEncryption: AudioEncryption | null;
/** The audio links the backend says there are, for `streaming_status`; `null` while no session runs. */
let statusLinks: PeerLinkStatus[] | null;
/** The audio quality the backend says, for `streaming_status`. */
let statusAudioQuality: AudioQuality | null;

/** The audio link to participant `peerId`, in `state`, as `streaming_status` lists it */
function link(
  peerId: string,
  state: string,
  measured?: { up: number; down: number; level?: number; encryption?: AudioEncryption },
  error: string | null = null
): PeerLinkStatus {
  return {
    peer_id: peerId,
    connection_state: state,
    connection_error: error,
    network: measured
      ? {
          rtt_ms: measured.up + measured.down,
          jitter_ms: 0,
          packet_loss_percent: 0,
          quality: 'good',
          measured_bps: 0,
          required_bps: 0,
          bandwidth_status: 'sufficient',
          uptime_seconds: 0,
          packets_sent: 0,
          packets_received: 10,
          encryption: measured.encryption ?? 'encrypted',
          bytes_sent: 0,
          bytes_received: 0,
        }
      : null,
    latency: measured
      ? {
          upstream: [],
          upstream_total_ms: measured.up,
          downstream: [],
          downstream_total_ms: measured.down,
          roundtrip_total_ms: measured.up + measured.down,
        }
      : null,
    peer_audio: null,
    level: measured?.level ?? 0,
    buffer: { own: { mode: 'preset' }, delay_ms10: 0, granted: null },
    dropout: null,
    unstable: false,
  };
}

/** The room with Aki (b) and Ben (c) in it */
function roomOfThree(): SessionSnapshot {
  const room = inRoom().room!;
  return inRoom({
    room: {
      ...room,
      participants: [
        { id: 'b', name: 'Aki', features: [] },
        { id: 'c', name: 'Ben', features: [] },
      ],
    },
  });
}
/** What the backend says the saved config is, for `config_load`; `undefined` leaves the name unasked. */
let savedConfig: { peer_name: string; ask_name_on_entry: boolean } | undefined;
/** The newer release the backend says it found, for `update_notice_get`. */
let newerRelease: string | null;
/** What the backend says the settings file was kept as, for `config_get_set_aside_file`. */
let setAsideFile: string | null;
/** The invite link the backend holds until the screen takes it, for `invite_link_take`. */
let waitingLink: string[];
/** Commands the screen sent to the backend, in order, with their arguments. */
let calls: Array<{ cmd: string; args: Record<string, unknown> | undefined }>;

function faders(changes: Partial<MixerSnapshot> = {}): MixerSnapshot {
  return {
    revision: 1,
    local: { volume: 80, pan: 0 },
    peers: { b: { volume: 80, pan: 0, muted: false } },
    ...changes,
  };
}

function callsTo(cmd: string) {
  return calls.filter((c) => c.cmd === cmd);
}

/** The OS hands a link to the backend, which holds it and says so. */
function openLink(url: string) {
  waitingLink = [url];
  act(() => listeners.get('invite-link:arrived')?.({ payload: null }));
}

/** The backend announces a new state of the session. */
function announce(next: SessionSnapshot) {
  act(() => listeners.get('session:changed')!({ payload: next }));
}

beforeAll(async () => {
  await i18n.changeLanguage('en');
});

beforeEach(() => {
  chatPanelDraws.count = 0;
  calls = [];
  statusDeviceProblems = [];
  statusWasapiOpened = { input: null, output: null };
  statusEncryption = null;
  statusLinks = null;
  statusAudioQuality = null;
  newerRelease = null;
  setAsideFile = null;
  savedConfig = undefined;
  current = snapshot();
  mixerNow = faders();
  waitingLink = [];
  listeners.clear();
  invoke.mockReset();
  invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    calls.push({ cmd, args });
    switch (cmd) {
      case 'session_get':
        return current;
      case 'invite_link_take':
        return waitingLink.splice(0);
      case 'mixer_get':
      case 'mixer_set_local_volume':
      case 'mixer_set_local_pan':
      case 'mixer_set_peer_volume':
      case 'mixer_set_peer_pan':
      case 'mixer_set_peer_muted':
        return mixerNow;
      case 'update_notice_get':
        return newerRelease;
      case 'config_load':
        return savedConfig;
      case 'config_get_set_aside_file':
        return setAsideFile;
      case 'buffer_request_snapshot':
        return { policy: 'ask', asked: [], prompts: [], held: [] };
      case 'help_record_get':
        return null;
      case 'streaming_status': {
        const peers =
          statusLinks ??
          (statusEncryption
            ? [link('b', 'connected', { up: 5, down: 5, encryption: statusEncryption })]
            : null);
        if (peers) {
          return {
            is_active: true,
            peers,
            device_problems: statusDeviceProblems,
            wasapi_opened: statusWasapiOpened,
            network: peers[0]?.network ?? null,
            latency: peers[0]?.latency ?? null,
            audio_quality: statusAudioQuality,
            peer_audio: null,
            connection_state: peers[0]?.connection_state ?? null,
            connection_error: null,
            is_muted: false,
            is_monitoring: false,
            input_level: 0,
            output_level: 0,
          };
        }
        return { is_active: false, peers: [], device_problems: statusDeviceProblems, wasapi_opened: statusWasapiOpened };
      }
      case 'config_get_sample_rate':
        return 48000;
      case 'config_get_transmit_channels':
        return 1;
      case 'config_get_effective_server_url':
        return 'test-server';
      case 'signaling_get_chat_messages':
        return [];
      case 'recording_status':
        return { recording: false, seconds: 0, dropped_frames: 0, self_dropped_frames: 0, file_name: null, last: null, peers: [] };
      case 'alignment_status':
        return { on: false, reference: 'self', reference_peer: null, extra_ms: 0, own_manual_ms: 0, own_delay_ms: null, latest_ms: null, voices: [] };
      default:
        return undefined;
    }
  });
});

describe('MainScreen の接続の表示', () => {
  it('バックエンドがまだ答えていないとき、サーバーに接続中の表示であること', async () => {
    current = new Promise(() => {});

    render(<MainScreen />);

    expect(await screen.findByTestId('connection-panel-loading')).toHaveTextContent(i18n.t('signaling.connecting'));
    expect(screen.getByTestId('connection-panel-cancel')).toBeInTheDocument();
  });

  it('ルームにいるとき、音声の状態を 1 秒に 4 回取得すること', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      current = inRoom();
      statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
      render(<MainScreen />);
      await waitFor(() => expect(callsTo('streaming_status').length).toBeGreaterThan(0));
      const before = callsTo('streaming_status').length;

      await act(() => vi.advanceTimersByTimeAsync(2000));

      const polls = callsTo('streaming_status').length - before;
      expect(polls).toBeGreaterThanOrEqual(7);
      expect(polls).toBeLessThanOrEqual(9);
    } finally {
      vi.useRealTimers();
    }
  });

  it('サーバーに繋がっているとき、ルームを作るボタンで session_create を呼ぶこと', async () => {
    render(<MainScreen />);

    fireEvent.click(await screen.findByTestId('connection-panel-create-room'));

    await waitFor(() => expect(callsTo('session_create')).toHaveLength(1));
  });

  it('招待コードを入れて参加するとき、ミュートの指定を付けずに session_join を呼ぶこと', async () => {
    render(<MainScreen />);

    fireEvent.change(await screen.findByTestId('connection-panel-invite-code'), {
      target: { value: 'ABC234XYZ' },
    });
    fireEvent.click(screen.getByTestId('connection-panel-join'));

    await waitFor(() => expect(callsTo('session_join').map((c) => c.args)).toEqual([{ code: 'ABC234XYZ' }]));
  });

  it('更新を入れているために参加が断られたとき、その理由を出すこと', async () => {
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation((command: string, args?: unknown) =>
      command === 'session_join' ? Promise.reject('An update is being installed') : answer(command, args)
    );
    render(<MainScreen />);

    fireEvent.change(await screen.findByTestId('connection-panel-invite-code'), {
      target: { value: 'ABC234XYZ' },
    });
    fireEvent.click(screen.getByTestId('connection-panel-join'));

    expect(await screen.findByText(/A new version is being installed/)).toBeTruthy();
  });

  it('サーバーがテストルームを示しているとき、押すとそのコードで入るショートカットを出すこと', async () => {
    current = snapshot({ test_room_invite_code: 'HJK567MNP' });

    render(<MainScreen />);

    fireEvent.click(await screen.findByTestId('connection-panel-test-room'));

    await waitFor(() => expect(callsTo('session_join').map((c) => c.args)).toEqual([{ code: 'HJK567MNP' }]));
  });

  it('接続に失敗したとき、理由を出し、やり直しで session_connect を呼ぶこと', async () => {
    current = snapshot({ phase: 'error', connection_id: null, error: 'connection refused' });

    render(<MainScreen />);
    fireEvent.click(await screen.findByTestId('connection-panel-retry'));

    expect(callsTo('session_connect')).toHaveLength(1);
    const failure = screen.getByTestId('connection-panel-server-error');
    expect(failure).toHaveTextContent(i18n.t('error.connection.refused.title'));
    expect(failure).toHaveTextContent(i18n.t('error.connection.refused.message'));
  });

  it('接続中の表示で取り消したとき、session_connect を呼ぶこと', async () => {
    current = snapshot({ phase: 'connecting_server', connection_id: null });

    render(<MainScreen />);
    fireEvent.click(await screen.findByTestId('connection-panel-cancel'));

    expect(callsTo('session_connect')).toHaveLength(1);
  });

  it('接続中の表示で取り消したとき、接続先の URL を読み直すこと', async () => {
    current = snapshot({ phase: 'connecting_server', connection_id: null });

    render(<MainScreen />);
    await screen.findByTestId('connection-panel-cancel');
    await waitFor(() => expect(callsTo('config_get_effective_server_url')).toHaveLength(1));
    fireEvent.click(screen.getByTestId('connection-panel-cancel'));

    // Cancelling leaves the phase as it was, so nothing else would read it again.
    await waitFor(() => expect(callsTo('config_get_effective_server_url')).toHaveLength(2));
  });
});

describe('MainScreen のルームの表示', () => {
  it('バックエンドがルームに入ったと伝えたとき、招待コードと参加者を出すこと', async () => {
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-create-room');

    announce(inRoom({ revision: 2 }));

    expect(await screen.findByTestId('room-code')).toHaveTextContent('ABC234XYZ');
    expect(screen.getByTestId('participant-list')).toHaveTextContent('Aki');
    expect(screen.getByTestId('participant-list')).toHaveTextContent('Me');
    expect(screen.queryByTestId('connection-panel')).not.toBeInTheDocument();
  });

  it('相手の名前が HTML を含むとき、要素にならず文字として表示されること', async () => {
    const payload = '<img src=x onerror=alert(1)>';
    current = inRoom();
    current.room!.participants = [{ id: 'b', name: payload, features: [] }];

    render(<MainScreen />);

    const list = await screen.findByTestId('participant-list');
    expect(list).toHaveTextContent(payload);
    expect(list.querySelector('img')).toBeNull();
  });

  it('古い通知があとから届いたとき、新しい状態のままであること', async () => {
    current = inRoom({ revision: 5 });
    render(<MainScreen />);
    await screen.findByTestId('room-code');

    announce(snapshot({ revision: 4 }));

    expect(screen.getByTestId('room-code')).toBeInTheDocument();
  });

  it('参加者が増えたと伝えられたとき、一覧に加わること', async () => {
    current = inRoom({ revision: 2 });
    render(<MainScreen />);
    await screen.findByTestId('room-code');

    const next = inRoom({ revision: 3 });
    next.room!.participants.push({ id: 'c', name: 'Bo', features: [] });
    announce(next);

    await waitFor(() => expect(screen.getByTestId('participant-list')).toHaveTextContent('Bo'));
  });

  it('退室した相手の音がまだ届いているとき、一覧に「退室済み・音声は継続中」と出し、参加者の数には数えないこと', async () => {
    current = inRoom({ revision: 2 });
    current.room!.participants.push({ id: 'c', name: 'Bo', features: [], departed: true });

    render(<MainScreen />);

    const list = await screen.findByTestId('participant-list');
    const departed = within(list).getByTestId('participant-departed');
    expect(departed).toHaveTextContent(i18n.t('session.participant.departed'));
    expect(departed.closest('[data-testid="participant"]')).toHaveTextContent('Bo');
    expect(screen.getByText(i18n.t('session.participant.title', { count: 2 }))).toBeInTheDocument();
  });

  it('退室を確かめたとき、session_leave を呼ぶこと', async () => {
    current = inRoom();
    render(<MainScreen />);

    fireEvent.click(await screen.findByTestId('leave-room'));
    const dialog = await screen.findByRole('dialog');
    fireEvent.click(within(dialog).getByRole('button', { name: i18n.t('session.leave.confirmButton') }));

    await waitFor(() => expect(callsTo('session_leave')).toHaveLength(1));
  });

  it('退室の確認をキャンセルしたとき、session_leave を呼ばず、ルームの画面のままであること', async () => {
    current = inRoom();
    render(<MainScreen />);

    fireEvent.click(await screen.findByTestId('leave-room'));
    const dialog = await screen.findByRole('dialog');
    fireEvent.click(within(dialog).getByRole('button', { name: i18n.t('common.button.cancel') }));

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(screen.getByTestId('room-code')).toBeInTheDocument();
    expect(callsTo('session_leave')).toHaveLength(0);
  });

  it('シグナリングが切れて繋ぎ直しているとき、ルームの画面のまま知らせること', async () => {
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'reconnecting',
    });

    render(<MainScreen />);

    expect(await screen.findByTestId('room-code')).toBeInTheDocument();
    expect(screen.getByText(i18n.t('session.signalingReconnect.inProgress'))).toBeInTheDocument();
  });

  it('繋ぎ直しに失敗したとき、理由を出し、再試行で session_reconnect を呼ぶこと', async () => {
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'no route to host',
    });

    render(<MainScreen />);
    fireEvent.click(await screen.findByRole('button', { name: i18n.t('session.reconnect.retry') }));

    expect(callsTo('session_reconnect')).toHaveLength(1);
    expect(screen.getByText(/no route to host/)).toBeInTheDocument();
  });

  it('繋ぎ直しに失敗しても相手との音声がつながっているとき、音声は止まっていないと添えること', async () => {
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'room not found',
    });
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];

    render(<MainScreen />);

    expect(
      await screen.findByText(
        i18n.t('session.signalingReconnect.failedAudioGoesOn', { reason: 'room not found' })
      )
    ).toBeInTheDocument();
  });

  it('繋ぎ直しに失敗して音声のつながりも無いとき、音声は止まっていないとは言わないこと', async () => {
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'no route to host',
    });
    statusLinks = [];

    render(<MainScreen />);

    expect(await screen.findByText(/no route to host/)).toBeInTheDocument();
    expect(screen.queryByText(/has not stopped/)).not.toBeInTheDocument();
  });
});

describe('MainScreen の受信バッファ調整の知らせ', () => {
  it('受信バッファが自動で調整されたとき、設定のバッファサイズと取り違えない言い方で、調整後の ms を知らせること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    statusAudioQuality = {
      underrun_count: 0,
      input_limited_frames: 0,
      output_limited_frames: 0,
      delay_adjustments: 1,
      adjusted_delay_ms: 5.33,
    };

    render(<MainScreen />);

    expect(await screen.findByText('Network buffer adjusted to 5.3 ms')).toBeInTheDocument();
  });
});

describe('MainScreen の参加者ごとの接続の表示', () => {
  const row = (name: string) =>
    screen.getByText(name, { selector: '.participant__name' }).closest('li')!;

  it('3 人のルームで相手ごとに遅延が違うとき、それぞれの行にその人との遅延を出し、いちばん大きい人に印を付けること', async () => {
    current = roomOfThree();
    statusLinks = [
      link('b', 'connected', { up: 4, down: 6 }),
      link('c', 'connected', { up: 21, down: 23 }),
    ];

    render(<MainScreen />);

    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    expect(row('Ben')).toHaveTextContent('↑21ms↓23ms');
    const marked = screen
      .getAllByTestId('participant-latency')
      .filter((latency) => latency.className.includes('participant__latency--highest'));
    expect(marked).toHaveLength(1);
    expect(row('Ben')).toContainElement(marked[0]);
    expect(marked[0]).toHaveAttribute('title', 'Highest latency');
  });

  it('3 人のルームで 1 人だけ音が止まっているとき、その人の名簿の行とミキサーのストリップにだけ、止まった秒数と切れた側を出すこと', async () => {
    current = roomOfThree();
    statusLinks = [
      link('b', 'connected', { up: 4, down: 6 }),
      {
        ...link('c', 'connected', { up: 21, down: 23 }),
        dropout: { silent_secs: 9, side: 'theirs' },
      },
    ];

    render(<MainScreen />);

    await waitFor(() => expect(row('Ben')).toHaveTextContent(i18n.t('dropout.heading')));
    expect(row('Ben')).toHaveTextContent(i18n.t('dropout.seconds', { seconds: 9 }));
    expect(row('Ben')).toHaveTextContent(i18n.t('dropout.side.theirs'));
    expect(row('Aki')).not.toHaveTextContent(i18n.t('dropout.heading'));
    const strips = screen.getAllByTestId('channel-strip');
    const noticed = strips.filter((strip) => strip.querySelector('[data-testid="dropout-notice"]'));
    expect(noticed).toHaveLength(1);
    expect(noticed[0]).toHaveAttribute('data-channel-id', 'c');
  });

  it('相手が 1 人のとき、遅延に印を付けないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];

    render(<MainScreen />);

    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    expect(screen.getByTestId('participant-latency').className).not.toContain('highest');
  });

  /** `link` with this machine's buffers and the peer's, as the backend reports them */
  function withBuffers(
    base: PeerLinkStatus,
    buffers: { capture: number; playback: number; jitter: number; peerCapture: number }
  ): PeerLinkStatus {
    return {
      ...base,
      latency: {
        ...base.latency!,
        upstream: [{ kind: 'capture_buffer', name: 'Capture buffer', ms: buffers.capture, info: null }],
        downstream: [
          { kind: 'jitter_buffer', name: 'Jitter buffer', ms: buffers.jitter, info: null },
          { kind: 'playback_buffer', name: 'Playback buffer', ms: buffers.playback, info: null },
        ],
      },
      peer_audio: {
        sample_rate: 48000,
        frame_size: 32,
        codec: 'pcm',
        needs_resampling: false,
        channel_count: 2,
        capture_buffer_ms: buffers.peerCapture,
        playback_buffer_ms: 1,
        jitter_buffer_ms: 2,
      },
    };
  }

  it('3 人のルームで一方の行を押したとき、その人との内訳だけをダイアログに出し、もう一方の人の値は出さないこと', async () => {
    current = roomOfThree();
    statusLinks = [
      withBuffers(link('b', 'connected', { up: 4, down: 6 }), {
        capture: 0.5, playback: 0.6, jitter: 3, peerCapture: 7,
      }),
      withBuffers(link('c', 'connected', { up: 21, down: 23 }), {
        capture: 0.5, playback: 0.6, jitter: 3, peerCapture: 9,
      }),
    ];

    render(<MainScreen />);
    await waitFor(() => expect(row('Ben')).toHaveTextContent('↑21ms↓23ms'));
    expect(screen.queryByTestId('peer-link-dialog')).not.toBeInTheDocument();

    fireEvent.click(within(row('Ben')).getByTestId('participant-toggle'));

    const dialog = screen.getByTestId('peer-link-dialog');
    expect(dialog).toHaveAccessibleName('Ben');
    expect(within(dialog).getByTestId('detail-peer-input')).toHaveTextContent('9.0ms');
    expect(within(dialog).getByTestId('detail-network-rtt')).toHaveTextContent('44ms');
    expect(screen.getAllByTestId('peer-link-detail')).toHaveLength(1);
  });

  it('3 人のルームで一方の行を押したとき、その人との接続で使っている自分の入力・出力・受信バッファを出すこと', async () => {
    current = roomOfThree();
    statusLinks = [
      withBuffers(link('b', 'connected', { up: 4, down: 6 }), {
        capture: 0.5, playback: 0.6, jitter: 3, peerCapture: 7,
      }),
      withBuffers(link('c', 'connected', { up: 21, down: 23 }), {
        capture: 1.5, playback: 2.5, jitter: 8, peerCapture: 9,
      }),
    ];

    render(<MainScreen />);
    await waitFor(() => expect(row('Ben')).toHaveTextContent('↑21ms↓23ms'));

    fireEvent.click(within(row('Ben')).getByTestId('participant-toggle'));

    const dialog = screen.getByTestId('peer-link-dialog');
    expect(within(dialog).getByTestId('detail-you-input')).toHaveTextContent('1.5ms');
    expect(within(dialog).getByTestId('detail-you-output')).toHaveTextContent('2.5ms');
    expect(within(dialog).getByTestId('detail-you-jitter')).toHaveTextContent('8.0ms');
  });

  it('内訳を開いている間に値が変わったとき、ダイアログの表示も変わること', async () => {
    current = inRoom();
    const at = (capture: number) =>
      withBuffers(link('b', 'connected', { up: 4, down: 6 }), {
        capture, playback: 0.6, jitter: 3, peerCapture: 7,
      });
    statusLinks = [at(1.5)];
    render(<MainScreen />);
    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    fireEvent.click(within(row('Aki')).getByTestId('participant-toggle'));
    expect(screen.getByTestId('detail-you-input')).toHaveTextContent('1.5ms');

    statusLinks = [at(2.5)];

    await waitFor(() => expect(screen.getByTestId('detail-you-input')).toHaveTextContent('2.5ms'));
  });

  it('内訳を開いたとき、参加者の行の中には内訳を出さないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];

    render(<MainScreen />);
    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    fireEvent.click(within(row('Aki')).getByTestId('participant-toggle'));

    expect(screen.getByTestId('peer-link-dialog')).toBeInTheDocument();
    expect(within(row('Aki')).queryByTestId('peer-link-detail')).not.toBeInTheDocument();
  });

  it('内訳を開いたとき、閉じるボタンで閉じられること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];

    render(<MainScreen />);
    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    fireEvent.click(within(row('Aki')).getByTestId('participant-toggle'));
    fireEvent.click(screen.getByTestId('peer-link-dialog-close'));

    expect(screen.queryByTestId('peer-link-dialog')).not.toBeInTheDocument();
  });

  it('内訳を開いたとき、Escape で閉じられること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];

    render(<MainScreen />);
    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    fireEvent.click(within(row('Aki')).getByTestId('participant-toggle'));
    fireEvent.keyDown(screen.getByTestId('peer-link-dialog'), { key: 'Escape' });

    expect(screen.queryByTestId('peer-link-dialog')).not.toBeInTheDocument();
  });

  it('内訳を開いたとき、ダイアログの外を押すと閉じ、ダイアログの中を押しても閉じないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];

    render(<MainScreen />);
    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    fireEvent.click(within(row('Aki')).getByTestId('participant-toggle'));
    fireEvent.click(screen.getByTestId('peer-link-detail'));
    expect(screen.getByTestId('peer-link-dialog')).toBeInTheDocument();

    fireEvent.click(screen.getByTestId('peer-link-dialog-overlay'));

    expect(screen.queryByTestId('peer-link-dialog')).not.toBeInTheDocument();
  });

  it('内訳を開いていた人が退出して戻ってきたとき、閉じた状態で戻ること', async () => {
    current = roomOfThree();
    statusLinks = [
      link('b', 'connected', { up: 4, down: 6 }),
      link('c', 'connected', { up: 21, down: 23 }),
    ];
    const room = current.room!;

    render(<MainScreen />);
    await waitFor(() => expect(row('Ben')).toHaveTextContent('↑21ms↓23ms'));
    fireEvent.click(within(row('Ben')).getByTestId('participant-toggle'));
    announce(inRoom({ revision: 5, room: { ...room, participants: [room.participants[0]] } }));
    await waitFor(() => expect(screen.queryByText('Ben', { selector: '.participant__name' })).toBeNull());
    expect(screen.queryByTestId('peer-link-dialog')).not.toBeInTheDocument();
    announce(inRoom({ revision: 6, room }));

    await waitFor(() => expect(row('Ben')).toBeInTheDocument());
    expect(screen.queryByTestId('peer-link-dialog')).not.toBeInTheDocument();
  });

  it('自分の行は、押しても開く内訳を持たないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];

    render(<MainScreen />);

    await waitFor(() => expect(row('Aki')).toHaveTextContent('↑4ms↓6ms'));
    expect(screen.getAllByTestId('participant-toggle')).toHaveLength(1);
  });

  it('3 人のルームで遅延が違うとき、足もとの接続表示には誰のものか分からない遅延を出さないこと', async () => {
    current = roomOfThree();
    statusLinks = [
      withBuffers(link('b', 'connected', { up: 4, down: 6 }), {
        capture: 0.5, playback: 0.6, jitter: 3, peerCapture: 7,
      }),
      withBuffers(link('c', 'connected', { up: 21, down: 23 }), {
        capture: 0.5, playback: 0.6, jitter: 3, peerCapture: 9,
      }),
    ];

    render(<MainScreen />);
    await waitFor(() => expect(row('Ben')).toHaveTextContent('↑21ms↓23ms'));

    const footer = screen.getByRole('status');
    expect(footer).toHaveTextContent('Connected');
    expect(footer).not.toHaveTextContent(/\d+ms/);
  });

  it('3 人のルームで 1 人との接続が諦められたとき、その人の行に切断と出し、誰との接続かを添えて再接続を尋ねること', async () => {
    current = roomOfThree();
    statusLinks = [
      link('b', 'connected', { up: 4, down: 6 }),
      link('c', 'failed', { up: 21, down: 23 }),
    ];

    render(<MainScreen />);

    expect(await screen.findByText('Connection to Ben lost. Reconnect?')).toBeInTheDocument();
    expect(row('Ben')).toHaveAttribute('data-link', 'error');
    expect(row('Ben')).toHaveTextContent('Disconnected');
    expect(row('Aki')).toHaveAttribute('data-link', 'connected');
    expect(row('Aki')).toHaveTextContent('↑4ms↓6ms');

    fireEvent.click(screen.getByRole('button', { name: i18n.t('session.reconnect.retry') }));
    await waitFor(() => expect(callsTo('streaming_reconnect')).toHaveLength(1));
  });

  it('相手が 1 人で接続が諦められたとき、名前を添えずに再接続を尋ねること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'failed', { up: 4, down: 6 })];

    render(<MainScreen />);

    expect(await screen.findByText('Connection lost. Reconnect?')).toBeInTheDocument();
  });

  it('入ったばかりでまだ音声を繋いでいない参加者の行には、接続中と出すこと', async () => {
    current = roomOfThree();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 }), link('c', 'checkingconnectivity')];

    render(<MainScreen />);

    await waitFor(() => expect(row('Aki')).toHaveAttribute('data-link', 'connected'));
    expect(row('Ben')).toHaveAttribute('data-link', 'connecting');
    expect(row('Ben')).toHaveTextContent('Connecting...');
  });

  it('1 人からの音が途切れているとき、その人の行に不安定と出し、ほかの人の行は遅延のままであること', async () => {
    current = roomOfThree();
    statusLinks = [
      link('b', 'reconnecting', { up: 4, down: 6 }),
      link('c', 'connected', { up: 21, down: 23 }),
    ];

    render(<MainScreen />);

    await waitFor(() => expect(row('Aki')).toHaveAttribute('data-link', 'unstable'));
    expect(row('Aki')).toHaveTextContent('Unstable');
    expect(row('Ben')).toHaveTextContent('↑21ms↓23ms');
  });

  it('3 人のルームのとき、参加者ごとのメーターがその人の音のレベルを示すこと', async () => {
    current = roomOfThree();
    mixerNow = faders({
      peers: {
        b: { volume: 80, pan: 0, muted: false },
        c: { volume: 80, pan: 0, muted: false },
      },
    });
    statusLinks = [
      link('b', 'connected', { up: 4, down: 6, level: 30 }),
      link('c', 'connected', { up: 4, down: 6, level: 70 }),
    ];

    render(<MainScreen />);

    const peak = (id: string) =>
      document
        .querySelector(`[data-testid="channel-strip"][data-channel-id="${id}"] [data-testid="channel-peak"]`)!
        .getAttribute('data-peak');
    await waitFor(() => expect(peak('c')).toBe('70'));
    expect(peak('b')).toBe('30');
  });
});

/** `link` to Aki with the network readings changed, as the backend reports them */
function linkToAki(network: Partial<NonNullable<PeerLinkStatus['network']>>): PeerLinkStatus {
  const base = link('b', 'connected', { up: 4, down: 6 });
  return { ...base, network: { ...base.network!, ...network } };
}

describe('MainScreen の足もとの接続品質の表示', () => {
  it.each([
    ['good', 'Good'],
    ['fair', 'Fair'],
    ['poor', 'Poor'],
  ] as const)('バックエンドの判定が %s のとき、足もとの接続表示がその判定を示すこと', async (quality, word) => {
    current = inRoom();
    statusLinks = [linkToAki({ quality })];

    render(<MainScreen />);

    await waitFor(() =>
      expect(screen.getByRole('status')).toHaveAccessibleName(`Connection: Connected (${word})`)
    );
    expect(screen.getByRole('status')).toHaveClass(`connection-indicator--quality-${quality}`);
  });

  it('往復をまだ測っておらず判定が無いとき、足もとの接続表示は判定の段階を示さないこと', async () => {
    current = inRoom();
    statusLinks = [linkToAki({ rtt_ms: 0, quality: null })];

    render(<MainScreen />);
    await waitFor(() => expect(screen.getByTestId('participant-latency')).toBeInTheDocument());

    expect(screen.getByRole('status')).toHaveAccessibleName('Connection: Connected');
    expect(screen.getByRole('status').className).not.toContain('connection-indicator--quality-');
  });
});

describe('MainScreen の足もとの接続状態', () => {
  const footer = () =>
    within(document.querySelector<HTMLElement>('.main-footer')!).getByRole('status');

  it('1 人の接続が繋がっていて別の 1 人を繋ぎ直しているとき、足もとに不安定と出すこと', async () => {
    current = roomOfThree();
    statusLinks = [link('b', 'connected'), link('c', 'reconnecting')];

    render(<MainScreen />);

    await waitFor(() => expect(footer()).toHaveTextContent('Unstable'));
    expect(footer()).toHaveClass('connection-indicator--unstable');
  });

  it('1 人の接続を繋ぎ直していて別の 1 人の接続が諦められたとき、足もとに切断と出すこと', async () => {
    current = roomOfThree();
    statusLinks = [link('b', 'reconnecting'), link('c', 'failed')];

    render(<MainScreen />);

    await waitFor(() => expect(footer()).toHaveClass('connection-indicator--error'));
    expect(footer()).toHaveTextContent('Disconnected');
  });
});

describe('MainScreen の帯域の知らせ', () => {
  beforeAll(async () => {
    await i18n.changeLanguage('ja');
  });

  afterAll(async () => {
    await i18n.changeLanguage('en');
  });

  it('相手のパケットが届かず帯域が不足と判定されたとき、「帯域が不足しています」と知らせること', async () => {
    current = inRoom();
    statusLinks = [linkToAki({ bandwidth_status: 'insufficient' })];

    render(<MainScreen />);

    expect(await screen.findByText(/帯域が不足しています/)).toBeInTheDocument();
  });

  it('帯域が不足と知らせるとき、設定の変更を呼ばないこと', async () => {
    current = inRoom();
    statusLinks = [linkToAki({ bandwidth_status: 'insufficient' })];

    render(<MainScreen />);
    await screen.findByText(/帯域が不足しています/);

    expect(callsTo('settings_change')).toHaveLength(0);
  });

  it('帯域の余裕が少ないと判定されたとき、余裕が少ないことを知らせること', async () => {
    current = inRoom();
    statusLinks = [linkToAki({ bandwidth_status: 'marginal' })];

    render(<MainScreen />);

    expect(await screen.findByText('帯域の余裕が少なくなっています')).toBeInTheDocument();
  });

  it('接続した直後で帯域の判定がまだ無いとき、帯域の知らせを出さないこと', async () => {
    current = inRoom();
    statusLinks = [linkToAki({ bandwidth_status: null })];

    render(<MainScreen />);
    await waitFor(() => expect(screen.getByTestId('participant-latency')).toBeInTheDocument());

    expect(screen.queryByText(/帯域/)).not.toBeInTheDocument();
  });

  it.each(['insufficient', 'marginal'] as const)(
    '%s と知らせたあとで受信が途絶えたとき、パケットが届いていないと出し、直前の帯域の知らせを消すこと',
    async (before) => {
      current = inRoom();
      statusLinks = [linkToAki({ bandwidth_status: before })];

      render(<MainScreen />);
      await screen.findByText(/帯域/);
      statusLinks = [linkToAki({ bandwidth_status: 'no_signal' })];

      expect(await screen.findByText('相手からパケットが届いていません')).toBeInTheDocument();
      expect(screen.queryByText(/帯域/)).not.toBeInTheDocument();
    }
  );
});

describe('MainScreen の新しい版の知らせ', () => {
  it('自分で入れ替えられない配布形態が新しい版を見つけているとき、その版を入れ直すよう知らせること', async () => {
    newerRelease = '1.2.3';

    render(<MainScreen />);

    expect(await screen.findByText(/A new version, 1\.2\.3, is out/)).toBeInTheDocument();
  });

  it('起動のあとで新しい版が見つかったとき、知らせが出ること', async () => {
    render(<MainScreen />);
    await waitFor(() => expect(callsTo('update_notice_get')).toHaveLength(1));

    act(() => listeners.get('update:available')!({ payload: '1.2.3' }));

    expect(await screen.findByText(/A new version, 1\.2\.3, is out/)).toBeInTheDocument();
  });

  it('接続したあとの画面でも、入れ直すよう知らせること', async () => {
    current = inRoom();
    newerRelease = '1.2.3';

    render(<MainScreen />);

    expect(await screen.findByTestId('mixer-panel')).toBeInTheDocument();
    expect(await screen.findByText(/A new version, 1\.2\.3, is out/)).toBeInTheDocument();
  });

  it('新しい版が見つかっていないとき、知らせは出さないこと', async () => {
    render(<MainScreen />);

    await waitFor(() => expect(callsTo('update_notice_get')).toHaveLength(1));
    expect(screen.queryByText(/is out/)).not.toBeInTheDocument();
  });

  it('手伝っている画面のとき、新しい版を尋ねないこと', async () => {
    newerRelease = '1.2.3';

    render(<MainScreen helper={{ name: 'Aki' }} />);

    await waitFor(() => expect(callsTo('session_get').length).toBeGreaterThan(0));
    expect(callsTo('update_notice_get')).toHaveLength(0);
    expect(screen.queryByText(/is out/)).not.toBeInTheDocument();
  });
});

describe('MainScreen の設定を初期値に戻した知らせ', () => {
  it('設定ファイルを読み切れず別名で残したとき、その名前を添えて知らせること', async () => {
    setAsideFile = 'config.toml.bak';

    render(<MainScreen />);

    expect(await screen.findByTestId('settings-reset-notice')).toHaveTextContent('kept as config.toml.bak');
  });

  it('設定ファイルをすべて読めたとき、知らせは出さないこと', async () => {
    render(<MainScreen />);

    await waitFor(() => expect(callsTo('config_get_set_aside_file')).toHaveLength(1));
    expect(screen.queryByTestId('settings-reset-notice')).not.toBeInTheDocument();
  });

  it('手伝っている画面のとき、尋ねないこと', async () => {
    setAsideFile = 'config.toml.bak';

    render(<MainScreen helper={{ name: 'Aki' }} />);

    await waitFor(() => expect(callsTo('session_get').length).toBeGreaterThan(0));
    expect(callsTo('config_get_set_aside_file')).toHaveLength(0);
  });
});

describe('MainScreen のデバイスの問題の表示', () => {
  it('入力デバイスが応答しないとき、セッションが始まっていなくても、その名前を添えて知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'input', trouble: 'unresponsive', device: 'AG06/AG03', sample_rate: 48000 }];

    render(<MainScreen />);

    const message = await screen.findByText(/Input device isn't responding/);
    expect(message).toHaveTextContent('(AG06/AG03)');
  });

  it('出力デバイスを開けなかったとき、名前が分からなくても、出力の問題として知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'output', trouble: 'failed', device: null, sample_rate: 48000 }];

    render(<MainScreen />);

    expect(await screen.findByText(/Couldn't open the output device/)).toBeInTheDocument();
  });

  it('入力デバイスが 48000Hz で開けないとき、デバイスの名前とレートを添えて、形式を合わせるよう知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [
      { side: 'input', trouble: 'unsupported_format', device: 'USB AUDIO CODEC', sample_rate: 48000 },
    ];

    render(<MainScreen />);

    const message = await screen.findByText(/Couldn't open the input device/);
    expect(message).toHaveTextContent(
      "Couldn't open the input device (USB AUDIO CODEC) at 48000 Hz. In your sound settings, set this device's format to 48000 Hz"
    );
  });

  it('入力の音が止まって開き直しても戻らないとき、デバイスの名前を添えて、入り直すよう知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'input', trouble: 'stalled', device: 'null sink', sample_rate: 48000 }];

    render(<MainScreen />);

    const message = await screen.findByText(/stopped delivering audio/);
    expect(message).toHaveTextContent(
      "The input device (null sink) stopped delivering audio, and opening it again didn't help. Leave the room and join again"
    );
  });

  it('出力の音が止まって開き直しても戻らないとき、出力の問題として知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'output', trouble: 'stalled', device: null, sample_rate: 48000 }];

    render(<MainScreen />);

    expect(await screen.findByText(/The output device stopped playing audio/)).toBeInTheDocument();
  });

  it('マイクの許可の答えを待っているとき、許可のダイアログを押すよう知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'input', trouble: 'permission_pending', device: null, sample_rate: 48000 }];

    render(<MainScreen />);

    expect(await screen.findByText(/Waiting for you to allow the microphone/)).toBeInTheDocument();
  });

  /**
   */
  it('マイクが許可されていないとき、システム設定でオンにしてから jamuru を開き直すよう知らせること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'input', trouble: 'permission_refused', device: null, sample_rate: 48000 }];

    render(<MainScreen />);

    const message = await screen.findByText(/The microphone isn't allowed/);
    expect(message).toHaveTextContent(/System Settings → Privacy & Security → Microphone/);
    expect(message).toHaveTextContent(/quit jamuru and open it again/);
    expect(message).not.toHaveTextContent(/join again/);
  });

  it('デバイスの問題が解けたとき、知らせが消えること', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'input', trouble: 'unresponsive', device: null, sample_rate: 48000 }];
    render(<MainScreen />);
    await screen.findByText(/Input device isn't responding/);

    statusDeviceProblems = [];

    await waitFor(() =>
      expect(screen.queryByText(/Input device isn't responding/)).not.toBeInTheDocument()
    );
  });
});

describe('MainScreen のエラーの知らせ', () => {
  it('デバイスの問題が続いているとき、時間がたっても知らせが消えないこと', async () => {
    current = inRoom();
    statusDeviceProblems = [{ side: 'output', trouble: 'failed', device: null, sample_rate: 48000 }];
    vi.useFakeTimers();
    try {
      render(<MainScreen />);
      await act(() => vi.advanceTimersByTimeAsync(0));
      expect(screen.getByText(/Couldn't open the output device/)).toBeInTheDocument();

      await act(() => vi.advanceTimersByTimeAsync(60_000));

      expect(screen.getByText(/Couldn't open the output device/)).toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });
});

describe('MainScreen の参加のエラー', () => {
  it('サーバーに繋がっていてルームが満員のとき、入力欄の下に満員と出し、サーバーのエラーは出さないこと', async () => {
    current = snapshot({ phase: 'error', error: 'Room is full', error_code: 'room_full' });

    render(<MainScreen />);

    expect(await screen.findByTestId('connection-panel-error')).toHaveTextContent(i18n.t('error.room.full.message'));
    expect(screen.queryByTestId('connection-panel-server-error')).not.toBeInTheDocument();
  });
});

describe('MainScreen のルームが見つからないエラー', () => {
  beforeAll(async () => {
    await i18n.changeLanguage('ja');
  });
  afterAll(async () => {
    await i18n.changeLanguage('en');
  });

  it('入室前の画面で「回線と機器を確かめる」を押したとき、設定を開く側へ知らせること', async () => {
    current = snapshot();
    const onCheckConnectionClick = vi.fn();
    render(<MainScreen onCheckConnectionClick={onCheckConnectionClick} />);

    fireEvent.click(await screen.findByTestId('connection-panel-check-connection'));

    expect(onCheckConnectionClick).toHaveBeenCalledTimes(1);
  });

  it('手伝いの画面で相手がルームにいないとき、「回線と機器を確かめる」のリンクを出さないこと', async () => {
    current = snapshot();

    render(<MainScreen helper={{ name: 'Bo' }} onCheckConnectionClick={vi.fn()} />);

    expect(await screen.findByTestId('settings-help-window-waiting')).toBeInTheDocument();
    expect(screen.queryByTestId('connection-panel-check-connection')).not.toBeInTheDocument();
  });

  it('サーバーに繋がっていてルームが存在しないとき、入力欄の下にルームが見つからないと出すこと', async () => {
    current = snapshot({ phase: 'error', error: 'Room not found', error_code: 'room_not_found' });

    render(<MainScreen />);

    expect(await screen.findByTestId('connection-panel-error')).toHaveTextContent('ルームが見つかりません');
    expect(screen.queryByTestId('connection-panel-server-error')).not.toBeInTheDocument();
  });
});

describe('MainScreen の言語の切り替え', () => {
  afterAll(async () => {
    await i18n.changeLanguage('en');
  });

  const shownStrings = () => [
    document.body.textContent,
    ...Array.from(document.body.querySelectorAll('*')).flatMap((el) =>
      ['aria-label', 'title', 'placeholder'].flatMap((attr) => el.getAttribute(attr) ?? [])
    ),
  ];
  const connectedScreen = async () => {
    const view = render(<MainScreen />);
    await waitFor(() => expect(screen.getByTestId('participant-latency')).toBeInTheDocument());
    await waitFor(() => expect(screen.getAllByTestId('channel-strip')).toHaveLength(2));
    await act(() => new Promise((resolve) => setTimeout(resolve, 0)));
    return view;
  };

  it('接続後の画面で言語を日本語にしたとき、同じ画面の表示が日本語で開いた画面と同じになること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];
    const switched = await connectedScreen();
    const english = shownStrings();

    await act(() => i18n.changeLanguage('ja'));
    const afterSwitch = shownStrings();
    switched.unmount();
    await connectedScreen();

    expect(afterSwitch).toEqual(shownStrings());
    expect(afterSwitch).not.toEqual(english);
  });
});

describe('MainScreen の WASAPI のモードの知らせ', () => {
  it('排他モードを選んだが、ほかのアプリが入力デバイスを使っていて標準の共有モードで開いたとき、その理由を添えて知らせること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    statusWasapiOpened = { input: { asked: 'exclusive', opened: 'shared', failure: 'in_use' }, output: null };

    render(<MainScreen />);

    expect(
      await screen.findByText(
        "Couldn't open the input device in exclusive mode, so it was opened in the standard shared mode. Another app is using it"
      )
    ).toBeInTheDocument();
  });

  it('サウンドの設定が排他的な制御を許していないとき、出力の問題として、オンにする場所を添えて知らせること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    statusWasapiOpened = { input: null, output: { asked: 'exclusive', opened: 'shared', failure: 'not_allowed' } };

    render(<MainScreen />);

    const message = await screen.findByText(/Couldn't open the output device in exclusive mode/);
    expect(message).toHaveTextContent(/Allow applications to take exclusive control of this device/);
  });

  it('選んだモードで開けたとき、知らせを出さないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    statusWasapiOpened = {
      input: { asked: 'exclusive', opened: 'exclusive', failure: null },
      output: { asked: 'exclusive', opened: 'exclusive', failure: null },
    };

    render(<MainScreen />);

    await waitFor(() => expect(callsTo('streaming_status').length).toBeGreaterThan(1));
    expect(screen.queryByText(/so it was opened in the standard shared mode/)).not.toBeInTheDocument();
  });

  it('開き直しの知らせを出したとき、10 秒たつ直前は出ていて、10 秒で消えること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    statusWasapiOpened = { input: { asked: 'exclusive', opened: 'shared', failure: 'in_use' }, output: null };
    const notice = () => screen.queryByText(/so it was opened in the standard shared mode/);
    vi.useFakeTimers();
    try {
      render(<MainScreen />);
      await act(() => vi.advanceTimersByTimeAsync(0));
      expect(notice()).toBeInTheDocument();

      await act(() => vi.advanceTimersByTimeAsync(9_999));
      expect(notice()).toBeInTheDocument();
      await act(() => vi.advanceTimersByTimeAsync(1));

      expect(notice()).not.toBeInTheDocument();
    } finally {
      vi.useRealTimers();
    }
  });

  it('相手のアプリが古くて開き方を返さないとき、知らせを出さず、ほかの表示も止めないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    statusWasapiOpened = undefined;
    statusDeviceProblems = [{ side: 'output', trouble: 'failed', device: null, sample_rate: 48000 }];

    render(<MainScreen />);

    expect(await screen.findByText(/Couldn't open the output device/)).toBeInTheDocument();
    expect(screen.queryByText(/so it was opened in the standard shared mode/)).not.toBeInTheDocument();
  });
});

describe('MainScreen のミキサー', () => {
  const peerFader = () => screen.findByLabelText(i18n.t('mixer.channel.volumeLabel', { name: 'Aki' }));

  it('バックエンドのフェーダーの位置が相手の音量 30 のとき、その相手のフェーダーが 30 を示すこと', async () => {
    current = inRoom();
    mixerNow = faders({ peers: { b: { volume: 30, pan: 0, muted: false } } });

    render(<MainScreen />);

    expect(await peerFader()).toHaveValue('30');
  });

  it('退室した相手の音がまだ届いているとき、その相手のフェーダーも使えること', async () => {
    current = inRoom();
    current.room!.participants.push({ id: 'c', name: 'Bo', features: [], departed: true });
    mixerNow = faders({
      peers: { b: { volume: 80, pan: 0, muted: false }, c: { volume: 55, pan: 0, muted: false } },
    });

    render(<MainScreen />);

    const fader = await screen.findByLabelText(i18n.t('mixer.channel.volumeLabel', { name: 'Bo' }));
    await waitFor(() => expect(fader).toHaveValue('55'));
    expect(fader).toBeEnabled();
    fireEvent.change(fader, { target: { value: '20' } });

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_volume')).toEqual([
        { cmd: 'mixer_set_peer_volume', args: { peerId: 'c', volume: 20 } },
      ])
    );
  });

  it('バックエンドが相手の音量が変わったと伝えたとき、フェーダーがその位置に動くこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await waitFor(() => expect(listeners.has('mixer:changed')).toBe(true));
    expect(await peerFader()).toHaveValue('80');

    act(() =>
      listeners.get('mixer:changed')!({
        payload: faders({ revision: 2, peers: { b: { volume: 45, pan: 0, muted: false } } }),
      })
    );

    await waitFor(async () => expect(await peerFader()).toHaveValue('45'));
  });

  it('古いフェーダーの通知があとから届いたとき、新しい位置のままであること', async () => {
    current = inRoom();
    mixerNow = faders({ revision: 5, peers: { b: { volume: 45, pan: 0, muted: false } } });
    render(<MainScreen />);
    expect(await peerFader()).toHaveValue('45');

    act(() =>
      listeners.get('mixer:changed')!({
        payload: faders({ revision: 4, peers: { b: { volume: 10, pan: 0, muted: false } } }),
      })
    );

    expect(await peerFader()).toHaveValue('45');
  });

  it('相手のフェーダーを動かしたとき、その参加者の ID と値で mixer_set_peer_volume を呼ぶこと', async () => {
    current = inRoom();
    render(<MainScreen />);

    fireEvent.change(await peerFader(), { target: { value: '30' } });

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_volume')).toEqual([
        { cmd: 'mixer_set_peer_volume', args: { peerId: 'b', volume: 30 } },
      ])
    );
  });

  it('自分のフェーダーを動かしたとき、mixer_set_local_volume を呼ぶこと', async () => {
    current = inRoom();
    render(<MainScreen />);

    fireEvent.change(await screen.findByLabelText(i18n.t('mixer.channel.volumeLabel', { name: i18n.t('mixer.self') })), {
      target: { value: '55' },
    });

    await waitFor(() =>
      expect(callsTo('mixer_set_local_volume')).toEqual([
        { cmd: 'mixer_set_local_volume', args: { volume: 55 } },
      ])
    );
  });

  it('自分のパンを動かしたとき、mixer_set_local_pan を呼ぶこと', async () => {
    current = inRoom();
    render(<MainScreen />);

    fireEvent.change(await screen.findByLabelText(i18n.t('mixer.channel.panLabel', { name: i18n.t('mixer.self') })), {
      target: { value: '-25' },
    });

    await waitFor(() =>
      expect(callsTo('mixer_set_local_pan')).toEqual([{ cmd: 'mixer_set_local_pan', args: { pan: -25 } }])
    );
  });

  it('相手のミュートを押したとき、mixer_set_peer_muted をミュートにして呼び、戻すと外すこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    const strip = (await screen.findAllByTestId('channel-strip')).find(
      (el) => el.getAttribute('data-channel-id') === 'b'
    )!;
    await waitFor(() => expect(callsTo('mixer_get')).not.toHaveLength(0));
    mixerNow = faders({ revision: 2, peers: { b: { volume: 80, pan: 0, muted: true } } });

    fireEvent.click(within(strip).getByTestId('channel-mute'));
    await waitFor(() => expect(strip.querySelector('.stereo-meter')).toHaveClass('stereo-meter--muted'));
    mixerNow = faders({ revision: 3 });
    fireEvent.click(within(strip).getByTestId('channel-mute'));

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_muted')).toEqual([
        { cmd: 'mixer_set_peer_muted', args: { peerId: 'b', muted: true } },
        { cmd: 'mixer_set_peer_muted', args: { peerId: 'b', muted: false } },
      ])
    );
  });

  const strip = (id: string) =>
    document.querySelector<HTMLElement>(`[data-testid="channel-strip"][data-channel-id="${id}"]`)!;
  const peakOf = (id: string) => within(strip(id)).getByTestId('channel-peak');

  /** Make `streaming_status` report these values on top of what it otherwise says */
  function reportStatus(changes: () => Partial<StreamingStatus>) {
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      const result = await answer(cmd, args);
      return cmd === 'streaming_status' ? { ...(result as StreamingStatus), ...changes() } : result;
    });
  }

  it('音が来ている相手をミュートしたとき、ピークの保持を待たずに -∞ になり、メーターがグレーになること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6, level: 70 })];
    render(<MainScreen />);
    await waitFor(() => expect(peakOf('b')).toHaveTextContent('-18.0'));
    expect(strip('b').querySelector('.stereo-meter')).not.toHaveClass('stereo-meter--muted');

    act(() =>
      listeners.get('mixer:changed')!({
        payload: faders({ revision: 2, peers: { b: { volume: 80, pan: 0, muted: true } } }),
      })
    );

    expect(peakOf('b')).toHaveTextContent('-∞');
    expect(strip('b').querySelector('.stereo-meter')).toHaveClass('stereo-meter--muted');
    expect(within(strip('b')).getByTestId('channel-mute')).toHaveAttribute('aria-pressed', 'true');
    expect(within(strip('b')).getByTestId('channel-mute')).toHaveAccessibleName(i18n.t('mixer.channel.unmute'));
  });

  it('自分をミュートしたとき、自分のピークが -∞ になること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];
    let muted = false;
    reportStatus(() => ({ input_level: 70, is_muted: muted }));
    render(<MainScreen />);
    await waitFor(() => expect(peakOf('local')).toHaveTextContent('-18.0'));

    muted = true;
    fireEvent.click(within(strip('local')).getByTestId('channel-mute'));

    const button = within(strip('local')).getByTestId('channel-mute');
    await waitFor(() => expect(button).toHaveAttribute('aria-pressed', 'true'));
    expect(peakOf('local')).toHaveTextContent('-∞');
    expect(strip('local').querySelector('.stereo-meter')).toHaveClass('stereo-meter--muted');
  });

  it('音が無いとき、ピークは -∞ で、メーターはグレーにしないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6, level: 0 })];

    render(<MainScreen />);

    expect(await screen.findAllByTestId('channel-peak')).toHaveLength(2);
    expect(peakOf('b')).toHaveTextContent('-∞');
    expect(strip('b').querySelector('.stereo-meter')).not.toHaveClass('stereo-meter--muted');
  });

  it('参加者が退室したとき、その人のストリップが消え、自分だけになると区切り線も消えること', async () => {
    current = roomOfThree();
    render(<MainScreen />);
    await screen.findByTestId('mixer-panel');
    const ids = () => screen.getAllByTestId('channel-strip').map((el) => el.getAttribute('data-channel-id'));
    expect(ids()).toEqual(['local', 'b', 'c']);
    expect(document.querySelectorAll('.mixer-panel__divider')).toHaveLength(1);

    const room = roomOfThree().room!;
    announce({ ...roomOfThree(), revision: 10, room: { ...room, participants: room.participants.slice(0, 1) } });
    await waitFor(() => expect(ids()).toEqual(['local', 'b']));

    announce({ ...roomOfThree(), revision: 11, room: { ...room, participants: [] } });
    await waitFor(() => expect(ids()).toEqual(['local']));
    expect(document.querySelectorAll('.mixer-panel__divider')).toHaveLength(0);
    expect(document.querySelectorAll('.mixer-panel__section')).toHaveLength(1);
  });

  it('相手が 44.1kHz のモノラルで送っているとき、その人のストリップに 44.1kHz/1ch と出すこと', async () => {
    current = inRoom();
    statusLinks = [
      {
        ...link('b', 'connected', { up: 4, down: 6 }),
        peer_audio: {
          sample_rate: 44100,
          frame_size: 128,
          codec: 'pcm',
          needs_resampling: true,
          channel_count: 1,
          capture_buffer_ms: 3,
          playback_buffer_ms: 3,
          jitter_buffer_ms: 5,
        },
      },
    ];

    render(<MainScreen />);

    await waitFor(() =>
      expect(within(strip('b')).getByTestId('audio-quality-badge')).toHaveTextContent('44.1kHz/1ch')
    );
  });

  it('フェーダーが 40 のとき、0 dB の位置 80 を基準にした -6.0 を出すこと', async () => {
    current = inRoom();
    mixerNow = faders({ peers: { b: { volume: 40, pan: 0, muted: false } } });

    render(<MainScreen />);

    expect(await screen.findByText('-6.0')).toBeInTheDocument();
  });

  it.each([
    ['PageUp', 60],
    ['PageDown', 40],
    ['Home', 100],
    ['End', 0],
  ])('相手のフェーダーで %s を押したとき、音量を %i にすること', async (key, volume) => {
    current = inRoom();
    mixerNow = faders({ peers: { b: { volume: 50, pan: 0, muted: false } } });
    render(<MainScreen />);
    const fader = await peerFader();
    expect(fader).toHaveValue('50');

    fireEvent.keyDown(fader, { key });

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_volume').map((c) => c.args)).toEqual([{ peerId: 'b', volume }])
    );
  });

  it('相手のフェーダーをダブルクリックしたとき、0 dB の 80 に戻すこと', async () => {
    current = inRoom();
    mixerNow = faders({ peers: { b: { volume: 30, pan: 0, muted: false } } });
    render(<MainScreen />);

    fireEvent.doubleClick(await peerFader());

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_volume').map((c) => c.args)).toEqual([{ peerId: 'b', volume: 80 }])
    );
  });

  it('相手のパンを動かし、ダブルクリックしたとき、その値と中央の 0 で mixer_set_peer_pan を呼ぶこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    const pan = await screen.findByLabelText(i18n.t('mixer.channel.panLabel', { name: 'Aki' }));

    fireEvent.change(pan, { target: { value: '-40' } });
    fireEvent.doubleClick(pan);

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_pan').map((c) => c.args)).toEqual([
        { peerId: 'b', pan: -40 },
        { peerId: 'b', pan: 0 },
      ])
    );
  });

  it.each([
    ['ArrowLeft', 10, 5],
    ['ArrowRight', 10, 15],
    ['ArrowLeft', -98, -100],
    ['ArrowRight', 98, 100],
  ])('相手のパンで %s を押したとき、%i から %i にすること', async (key, from, to) => {
    current = inRoom();
    mixerNow = faders({ peers: { b: { volume: 80, pan: from, muted: false } } });
    render(<MainScreen />);
    const pan = await screen.findByLabelText(i18n.t('mixer.channel.panLabel', { name: 'Aki' }));
    await waitFor(() => expect(pan).toHaveValue(String(from)));

    fireEvent.keyDown(pan, { key });

    await waitFor(() =>
      expect(callsTo('mixer_set_peer_pan').map((c) => c.args)).toEqual([{ peerId: 'b', pan: to }])
    );
  });

  it.each([
    [-50, 'Left 50%'],
    [0, 'Center'],
    [30, 'Right 30%'],
  ])('相手のパンが %i、音量が 40 のとき、読み上げる値が「%s」と「音量の百分率」になること', async (pan, text) => {
    current = inRoom();
    mixerNow = faders({ peers: { b: { volume: 40, pan, muted: false } } });

    render(<MainScreen />);

    const slider = await screen.findByLabelText(i18n.t('mixer.channel.panLabel', { name: 'Aki' }));
    await waitFor(() => expect(slider).toHaveAttribute('aria-valuetext', text));
    expect(await peerFader()).toHaveAttribute('aria-valuetext', '40%');
  });

  it('モニタリングのボタンは自分のストリップだけにあり、押すと streaming_set_monitoring を呼んで押された状態になること', async () => {
    current = inRoom();
    render(<MainScreen />);
    const button = await screen.findByTestId('channel-monitor');
    expect(screen.getAllByTestId('channel-monitor')).toHaveLength(1);
    expect(strip('local')).toContainElement(button);
    expect(button).toHaveAttribute('aria-pressed', 'false');

    fireEvent.click(button);

    await waitFor(() => expect(button).toHaveAttribute('aria-pressed', 'true'));
    expect(callsTo('streaming_set_monitoring').map((c) => c.args)).toEqual([{ enabled: true }]);
  });

  it('出力の音があるとき、サイドバーのマスターにその dB を出し、マスターには操作が無いこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 4, down: 6 })];
    reportStatus(() => ({ output_level: 50 }));

    render(<MainScreen />);

    const sidebar = await screen.findByTestId('room-sidebar');
    await waitFor(() => expect(sidebar.querySelector('.master-section__db')).toHaveTextContent('-30.0 dB'));
    const master = sidebar.querySelector<HTMLElement>('.master-section')!;
    expect(within(master).queryByRole('button')).not.toBeInTheDocument();
  });
});

describe('MainScreen の録音の表示', () => {
  it('録音している人がいるとき、参加者の一覧のその人の行にだけ「録音中」を出すこと', async () => {
    current = roomOfThree();
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
      cmd === 'recording_status'
        ? { recording: true, seconds: 5, dropped_frames: 0, self_dropped_frames: 0, file_name: 'a.wav', last: null, peers: ['c'] }
        : answer(cmd, args)
    );

    render(<MainScreen />);

    const list = await screen.findByTestId('participant-list');
    await waitFor(() => expect(within(list).getAllByTestId('recording-mark')).toHaveLength(2));
    const marked = within(list)
      .getAllByRole('listitem')
      .map((row) => within(row).queryByTestId('recording-mark')?.textContent ?? null);
    expect(marked).toEqual([en.recording.on, null, en.recording.on]);
  });

  it('録音中にルームを出たとき、接続の画面に、録音が終わった理由と保存したファイル名を出すこと', async () => {
    current = inRoom({ revision: 2 });
    let recorded: Record<string, unknown> = { recording: true, seconds: 5, file_name: 'a.wav', last: null };
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) =>
      cmd === 'recording_status'
        ? { dropped_frames: 0, self_dropped_frames: 0, peers: [], ...recorded }
        : answer(cmd, args)
    );
    render(<MainScreen />);
    await screen.findByTestId('recording-mark');

    recorded = {
      recording: false,
      seconds: 0,
      file_name: null,
      last: { id: 1, ended_by: 'session_ended', file_name: 'a.wav', seconds: 5, dropped_frames: 0, self_dropped_frames: 0 },
    };
    announce(snapshot({ revision: 9 }));

    await screen.findByTestId('connection-panel-create-room');
    expect(await screen.findByText(/a\.wav/)).toHaveTextContent(en.recording.ended.sessionEnded);
  });
});

describe('MainScreen の招待リンク', () => {
  async function withConnection() {
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-create-room');
    await waitFor(() => expect(listeners.has('invite-link:arrived')).toBe(true));
  }

  it('招待リンクが届いたとき、そのコードをミュートで入る指定を付けて session_join を呼ぶこと', async () => {
    await withConnection();

    openLink('jamuru://join/abc234xyz');

    await waitFor(() =>
      expect(callsTo('session_join').map((c) => c.args)).toEqual([
        { code: 'ABC234XYZ', muted: true },
      ])
    );
  });

  it('コードが壊れた招待リンクが届いたとき、エラーを出して参加しないこと', async () => {
    await withConnection();

    openLink('jamuru://join/nope');

    expect(await screen.findByTestId('connection-panel-error')).toHaveTextContent(
      `${i18n.t('error.invite.invalidLink.title')}: ${i18n.t('error.invite.invalidLink.message')}`
    );
    expect(callsTo('session_join')).toHaveLength(0);
  });

  it('失敗したあとに壊れた招待リンクが届いたとき、招待リンクのエラーに前の失敗の文を混ぜないこと', async () => {
    await withConnection();
    announce(snapshot({ revision: 2, phase: 'error', error: 'Connect failed: HTTP error: 530' }));
    const failure = (await screen.findByTestId('connection-panel-error')).textContent!;
    expect(failure).toContain(i18n.t('error.generic.message'));

    openLink('jamuru://join/nope');

    await waitFor(() =>
      expect(screen.getByTestId('connection-panel-error')).toHaveTextContent(
        i18n.t('error.invite.invalidLink.title')
      )
    );
    expect(screen.getByTestId('connection-panel-error')).not.toHaveTextContent(failure);
    expect(screen.getByTestId('connection-panel')).not.toHaveTextContent('HTTP error: 530');
  });

  const settle = () => new Promise((resolve) => setTimeout(resolve, 50));
  const joins = () => callsTo('session_join').map((c) => c.args);
  const ownMute = async () => {
    const strips = await screen.findAllByTestId('channel-strip');
    return within(strips[0]).getByTestId('channel-mute');
  };

  it('サーバーに繋がっていないとき、リンクを受け取らずに待たせること', async () => {
    current = snapshot({ phase: 'connecting_server', connection_id: null });
    waitingLink = ['jamuru://join/abc234xyz'];

    render(<MainScreen />);
    await screen.findByTestId('connection-panel-loading');
    await settle();

    expect(callsTo('invite_link_take')).toHaveLength(0);
    expect(joins()).toHaveLength(0);
  });

  it('繋がる前にリンクが届いたとき、繋がったあとに 1 回だけ入ること', async () => {
    current = snapshot({ phase: 'connecting_server', connection_id: null });
    waitingLink = ['jamuru://join/abc234xyz'];
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-loading');
    await waitFor(() => expect(listeners.has('session:changed')).toBe(true));

    announce(snapshot({ revision: 2 }));

    await waitFor(() => expect(joins()).toEqual([{ code: 'ABC234XYZ', muted: true }]));
    await settle();
    expect(joins()).toHaveLength(1);
  });

  it('リンクで入ったあとに接続が切れて戻ったとき、入室の呼び出しが 1 回のままなこと', async () => {
    waitingLink = ['jamuru://join/abc234xyz'];
    render(<MainScreen />);
    await waitFor(() => expect(joins()).toHaveLength(1));

    announce(snapshot({ revision: 2, phase: 'connecting_server', connection_id: null }));
    announce(snapshot({ revision: 3, connection_id: 2 }));
    await settle();

    expect(joins()).toHaveLength(1);
  });

  it('ルームの中で接続が切れて戻ったとき、ミュートの表示が変わらず、入室も呼ばれないこと', async () => {
    waitingLink = ['jamuru://join/abc234xyz'];
    render(<MainScreen />);
    await waitFor(() => expect(joins()).toHaveLength(1));
    announce(inRoom({ revision: 2 }));
    fireEvent.click(await ownMute());
    await waitFor(() => expect(callsTo('streaming_set_mute').map((c) => c.args)).toEqual([{ muted: false }]));

    announce(inRoom({ revision: 3, connection_id: null, signaling_reconnect: 'reconnecting' }));
    announce(inRoom({ revision: 4, connection_id: 2 }));
    await settle();

    expect(await ownMute()).toHaveAttribute('aria-pressed', 'false');
    expect(joins()).toHaveLength(1);
  });

  it('ルームの中で招待リンクが届いたとき、開かなかった知らせを出し、退室しても入室しないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await waitFor(() => expect(listeners.has('invite-link:arrived')).toBe(true));

    openLink('jamuru://join/abc234xyz');

    expect(await screen.findByText(i18n.t('notification.inviteLinkInRoom'))).toBeInTheDocument();
    announce(snapshot({ revision: 2 }));
    await settle();
    expect(joins()).toHaveLength(0);
  });

  it('リンクからの入室に失敗したとき、ミュートの表示が元に戻ること', async () => {
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'session_join') {
        calls.push({ cmd, args });
        throw new Error('room not found');
      }
      // The backend has put the mute back to what it was
      if (cmd === 'streaming_status') return { ...((await answer(cmd, args)) as object), is_muted: false };
      return answer(cmd, args);
    });
    waitingLink = ['jamuru://join/abc234xyz'];
    render(<MainScreen />);
    await waitFor(() => expect(joins()).toHaveLength(1));
    await settle();

    announce(inRoom({ revision: 2 }));

    expect(await ownMute()).toHaveAttribute('aria-pressed', 'false');
  });

  it('リンクの受け取りに失敗したとき、画面はそのまま使えること', async () => {
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'invite_link_take') throw new Error('no runtime');
      return answer(cmd, args);
    });

    render(<MainScreen />);

    fireEvent.click(await screen.findByTestId('connection-panel-create-room'));
    await waitFor(() => expect(callsTo('session_create')).toHaveLength(1));
  });
});

describe('MainScreen の入室前の名前の確認', () => {
  async function pressCreate() {
    fireEvent.click(await screen.findByTestId('connection-panel-create-room'));
    return screen.findByRole('dialog', { name: 'Enter your name' });
  }

  it('名前を確認する設定のとき、ルームを作る前に名前を聞き、答えるまで session_create を呼ばないこと', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    render(<MainScreen />);

    await pressCreate();

    expect(screen.getByLabelText('Display name')).toHaveValue('Aki');
    expect(callsTo('session_create')).toHaveLength(0);
  });

  it('名前をまだ決めていないとき、初期値は「ゲスト」であること', async () => {
    savedConfig = { peer_name: 'User', ask_name_on_entry: true };
    render(<MainScreen />);

    await pressCreate();

    expect(screen.getByLabelText('Display name')).toHaveValue('Guest');
  });

  it('名前を入れて決めたとき、その名前を保存してから session_create を呼ぶこと', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    render(<MainScreen />);
    await pressCreate();

    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: 'Taro' } });
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Create Room' }));

    await waitFor(() => expect(callsTo('session_create')).toHaveLength(1));
    expect(calls.map((c) => c.cmd).filter((cmd) => cmd.startsWith('config_set') || cmd === 'session_create')).toEqual([
      'config_set_peer_name',
      'session_create',
    ]);
    expect(callsTo('config_set_peer_name').map((c) => c.args)).toEqual([{ name: 'Taro' }]);
    expect(callsTo('config_set_ask_name_on_entry')).toHaveLength(0);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('「次からこの名前を使用する」を選んで決めたとき、確認を止める設定も保存すること', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    render(<MainScreen />);
    await pressCreate();

    fireEvent.click(screen.getByLabelText('Use this name from now on'));
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Create Room' }));

    await waitFor(() => expect(callsTo('session_create')).toHaveLength(1));
    expect(callsTo('config_set_ask_name_on_entry').map((c) => c.args)).toEqual([{ enabled: false }]);
  });

  it('名前を確認しない設定のとき、聞かずにそのまま session_create を呼ぶこと', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: false };
    render(<MainScreen />);

    fireEvent.click(await screen.findByTestId('connection-panel-create-room'));

    await waitFor(() => expect(callsTo('session_create')).toHaveLength(1));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('キャンセルしたとき、ルームを作らず名前も変えないこと', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    render(<MainScreen />);
    await pressCreate();

    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: 'Taro' } });
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Cancel' }));

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(callsTo('session_create')).toHaveLength(0);
    expect(callsTo('config_set_peer_name')).toHaveLength(0);
  });

  it('招待コードで参加するとき、名前を聞いてから、ミュートの指定を付けずに session_join を呼ぶこと', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    render(<MainScreen />);
    fireEvent.change(await screen.findByTestId('connection-panel-invite-code'), {
      target: { value: 'ABC234XYZ' },
    });
    fireEvent.click(screen.getByTestId('connection-panel-join'));
    await screen.findByRole('dialog', { name: 'Enter your name' });
    expect(callsTo('session_join')).toHaveLength(0);

    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Join' }));

    await waitFor(() => expect(callsTo('session_join').map((c) => c.args)).toEqual([{ code: 'ABC234XYZ' }]));
  });

  it('招待リンクが届いたとき、名前を聞いてから、ミュートの指定を付けて session_join を呼ぶこと', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-create-room');
    await waitFor(() => expect(listeners.has('invite-link:arrived')).toBe(true));

    openLink('jamuru://join/abc234xyz');
    await screen.findByRole('dialog', { name: 'Enter your name' });
    expect(callsTo('session_join')).toHaveLength(0);
    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Join' }));

    await waitFor(() =>
      expect(callsTo('session_join').map((c) => c.args)).toEqual([{ code: 'ABC234XYZ', muted: true }])
    );
  });

  it('名前を保存できなかったとき、ルームを作らず、理由を出して聞き直せること', async () => {
    savedConfig = { peer_name: 'Aki', ask_name_on_entry: true };
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'config_set_peer_name') throw new Error('disk full');
      return answer(cmd, args);
    });
    render(<MainScreen />);
    await pressCreate();

    fireEvent.click(within(screen.getByRole('dialog')).getByRole('button', { name: 'Create Room' }));

    expect(await screen.findByRole('alert')).toHaveTextContent('Could not save the name');
    expect(callsTo('session_create')).toHaveLength(0);
    expect(screen.getByRole('dialog')).toBeInTheDocument();
  });
});

describe('MainScreen の手伝われているあいだの動きの表示', () => {
  const presenceIn = (payload: unknown) => act(() => listeners.get('help:presence-in')!({ payload }));
  const helpEvent = (payload: unknown) => act(() => listeners.get('session:settings-help')!({ payload }));

  async function helped() {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('room-code');
    helpEvent({ type: 'started', role: 'helped', peer: 'b', peer_name: 'Aki' });
    await screen.findByTestId('settings-help-bar');
    await waitFor(() => expect(listeners.has('help:presence-in')).toBe(true));
  }

  /** Gives a part the room it would take (jsdom has no layout) */
  function place(el: Element, left: number, top: number, width: number, height: number) {
    el.getBoundingClientRect = () =>
      ({ left, top, width, height, right: left + width, bottom: top + height, x: left, y: top, toJSON: () => ({}) }) as DOMRect;
  }

  it('手伝われていないとき、画面の動きは送られず、聞きにも行かないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    const leave = await screen.findByTestId('leave-room');
    calls = [];

    fireEvent.pointerMove(leave, { clientX: 1, clientY: 1 });
    await new Promise((resolve) => setTimeout(resolve, 150));

    expect(callsTo('help_presence_publish')).toHaveLength(0);
    expect(listeners.has('help:presence-in')).toBe(false);
  });

  it('手伝われているあいだ、ボタンの上にポインタを置くと、部品の名前と位置が手伝う人の窓へ向けて出されること', async () => {
    await helped();
    calls = [];
    const leave = screen.getByTestId('leave-room');
    place(leave, 0, 0, 100, 40);

    fireEvent.pointerMove(leave, { clientX: 50, clientY: 20 });

    await waitFor(() =>
      expect(callsTo('help_presence_publish').slice(-1)[0]?.args).toEqual({
        presence: { hover: { id: 'leave-room', x: 0.5, y: 0.5 }, focus: null },
      })
    );
  });

  it('手伝いで設定が変わったあと自分がルームを出たとき、接続の画面に、変わった設定と元に戻すボタンを出し、押すと戻したと知らせること', async () => {
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'help_record_get') return { changed: ['buffer_size'], can_undo: true, remaining_ms: null };
      if (cmd === 'help_undo') return { failed: [] };
      return answer(cmd, args);
    });
    await helped();

    announce(snapshot({ revision: 9 }));
    helpEvent({ type: 'ended', role: 'helped', peer: 'b', reason: 'stopped' });

    await screen.findByTestId('connection-panel-create-room');
    const undo = await screen.findByTestId('settings-help-undo');
    expect(screen.getByTestId('settings-help-bar')).toHaveTextContent('Aki');
    fireEvent.click(undo);
    expect(await screen.findByText(en.settingsHelp.report.restored)).toBeInTheDocument();
    expect(screen.queryByTestId('settings-help-undo')).not.toBeInTheDocument();
  });

  it('手伝う人が部品を指しているとき、その部品に名前つきの枠が出て、手伝いが終わると消えること', async () => {
    await helped();
    const leave = screen.getByTestId('leave-room');
    place(leave, 12, 34, 100, 40);

    presenceIn({ hover: { id: 'leave-room', x: 0.25, y: 0.5 }, focus: null });

    const mark = await screen.findByTestId('presence-mark-hover');
    expect(mark).toHaveStyle({ left: '12px', top: '34px', width: '100px', height: '40px' });
    expect(mark).toHaveTextContent('Aki');

    helpEvent({ type: 'ended', role: 'helped', peer: 'b', reason: 'peer_stopped' });
    await waitFor(() => expect(screen.queryByTestId('presence-marks')).not.toBeInTheDocument());
    expect(listeners.has('help:presence-in')).toBe(false);
  });

  it('手伝う人が設定パネルを開いたとき、同じパネルが手伝われる人の画面にも出て、閉じると消え、手伝われる人が閉じても次に開かれるまで出ないこと', async () => {
    await helped();
    const panelOf = () => screen.getByRole('dialog', { hidden: true });
    expect(panelOf()).not.toHaveClass('side-panel--open');

    presenceIn({ hover: null, focus: null, panel: true });
    await waitFor(() => expect(panelOf()).toHaveClass('side-panel--open'));
    expect(panelOf()).toHaveAttribute('aria-label', 'Audio settings Aki has open');
    expect(panelOf()).toHaveAttribute('aria-modal', 'false');
    expect(callsTo('settings_get').length).toBeGreaterThan(0);

    fireEvent.click(within(panelOf()).getByRole('button', { name: 'Close', hidden: true }));
    await waitFor(() => expect(panelOf()).not.toHaveClass('side-panel--open'));
    presenceIn({ hover: null, focus: null, panel: true });
    expect(panelOf()).not.toHaveClass('side-panel--open');

    presenceIn({ hover: null, focus: null, panel: false });
    presenceIn({ hover: null, focus: null, panel: true });
    await waitFor(() => expect(panelOf()).toHaveClass('side-panel--open'));

    presenceIn({ hover: null, focus: null, panel: false });
    await waitFor(() => expect(panelOf()).not.toHaveClass('side-panel--open'));
  });
});

describe('MainScreen のメニューバーからの操作', () => {
  /** The menu bar asks the screen to do `action`. */
  function chooseFromMenu(action: string) {
    act(() => listeners.get('menu:action')!({ payload: action }));
  }

  it('メニューで「ルームを作成」を選んだとき、session_create を呼ぶこと', async () => {
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-create-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('create_room');

    await waitFor(() => expect(callsTo('session_create')).toHaveLength(1));
  });

  it('メニューで「招待コードで参加」を選んだとき、招待コードの入力欄にカーソルが移ること', async () => {
    render(<MainScreen />);
    const input = await screen.findByTestId('connection-panel-invite-code');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('join_room');

    expect(input).toHaveFocus();
  });

  it('メニューで「テストルームに入る」を選んだとき、サーバーが示したコードで session_join を呼ぶこと', async () => {
    current = snapshot({ test_room_invite_code: 'HJK567MNP' });
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-test-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('test_room');

    await waitFor(() => expect(callsTo('session_join').map((c) => c.args)).toEqual([{ code: 'HJK567MNP' }]));
  });

  it('ルームの中でメニューの「退室」を選んだとき、退室の確認を出し、まだ退室しないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('leave_room');

    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(callsTo('session_leave')).toHaveLength(0);
  });

  it('ルームの中でウィンドウを閉じようとしたとき、退室の確認を出し、まだ退室も終了もしないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');

    expect(await screen.findByRole('dialog')).toBeInTheDocument();
    expect(callsTo('session_leave')).toHaveLength(0);
    expect(callsTo('window_quit_app')).toHaveLength(0);
  });

  it('ウィンドウを閉じようとして出た確認で退室を選んだとき、session_leave のあとで window_quit_app を呼ぶこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');
    const dialog = await screen.findByRole('dialog');
    fireEvent.click(within(dialog).getByRole('button', { name: i18n.t('session.leave.quitButton') }));

    await waitFor(() => expect(callsTo('window_quit_app')).toHaveLength(1));
    expect(calls.map((c) => c.cmd).filter((c) => c === 'session_leave' || c === 'window_quit_app')).toEqual([
      'session_leave',
      'window_quit_app',
    ]);
  });

  it('ウィンドウを閉じようとして出た確認をキャンセルしたとき、退室も終了もしないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');
    const dialog = await screen.findByRole('dialog');
    fireEvent.click(within(dialog).getByRole('button', { name: i18n.t('common.button.cancel') }));

    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    expect(callsTo('session_leave')).toHaveLength(0);
    expect(callsTo('window_quit_app')).toHaveLength(0);
  });

  it('キャンセルしたあとに退室ボタンから退室したとき、アプリを終了しないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');
    fireEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: i18n.t('common.button.cancel') })
    );
    await waitFor(() => expect(screen.queryByRole('dialog')).not.toBeInTheDocument());
    fireEvent.click(screen.getByTestId('leave-room'));
    fireEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: i18n.t('session.leave.confirmButton') })
    );

    await waitFor(() => expect(callsTo('session_leave')).toHaveLength(1));
    expect(callsTo('window_quit_app')).toHaveLength(0);
  });

  it('終了のための退室に失敗したとき、それでもアプリを終了すること', async () => {
    current = inRoom();
    const base = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'session_leave') {
        calls.push({ cmd, args });
        throw new Error('leave failed');
      }
      return base(cmd, args);
    });
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');
    fireEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: i18n.t('session.leave.quitButton') })
    );

    await waitFor(() => expect(callsTo('session_leave')).toHaveLength(1));
    await waitFor(() => expect(callsTo('window_quit_app')).toHaveLength(1));
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  /** The `hold` arguments `streaming_hold_mute` was called with, in order. */
  const holds = () => callsTo('streaming_hold_mute').map((c) => c.args?.hold);

  it('退室の確認を出している間、マイクのミュートを保つこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');

    fireEvent.click(screen.getByTestId('leave-room'));
    await screen.findByRole('dialog');

    await waitFor(() => expect(holds()).toEqual([true]));
  });

  it('退室の確認をキャンセルしたとき、ミュートの保持をやめて元に戻すこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    fireEvent.click(await screen.findByTestId('leave-room'));
    const dialog = await screen.findByRole('dialog');

    fireEvent.click(within(dialog).getByRole('button', { name: i18n.t('common.button.cancel') }));

    await waitFor(() => expect(holds()).toEqual([true, false]));
  });

  it('退室したとき、ミュートの保持をやめて元に戻すこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    fireEvent.click(await screen.findByTestId('leave-room'));
    const dialog = await screen.findByRole('dialog');

    fireEvent.click(within(dialog).getByRole('button', { name: i18n.t('session.leave.confirmButton') }));

    await waitFor(() => expect(holds()).toEqual([true, false]));
  });

  it('ウィンドウを閉じようとして出た確認から終了するとき、終了までミュートの保持をやめないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');
    fireEvent.click(
      within(await screen.findByRole('dialog')).getByRole('button', { name: i18n.t('session.leave.quitButton') })
    );

    await waitFor(() => expect(callsTo('window_quit_app')).toHaveLength(1));
    expect(holds()).toEqual([true]);
  });

  it('ルームの外で終了の確認が届いたとき(すでに退室していたとき)、確認なしで window_quit_app を呼ぶこと', async () => {
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-create-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('quit_requested');

    expect(callsTo('window_quit_app')).toHaveLength(1);
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('ルームの中でメニューの「招待コードをコピー」を選んだとき、そのルームの招待コードをクリップボードに入れること', async () => {
    const writeText = vi.fn(() => Promise.resolve());
    Object.assign(navigator, { clipboard: { writeText } });
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('copy_invite_code');

    expect(writeText).toHaveBeenCalledWith('ABC234XYZ');
  });

  it('ルームの中でメニューの「設定依頼をする」を選んだとき、依頼の画面を開くこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('ask_for_help');

    expect(await screen.findByTestId('settings-help-ask')).toBeInTheDocument();
  });

  it('ルームの中にいないのにメニューから退室が届いたとき、何もしないこと', async () => {
    render(<MainScreen />);
    await screen.findByTestId('connection-panel-create-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('leave_room');

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('ルームの中にいるのにメニューからルームの作成が届いたとき、作らないこと', async () => {
    current = inRoom();
    render(<MainScreen />);
    await screen.findByTestId('leave-room');
    await waitFor(() => expect(listeners.has('menu:action')).toBe(true));

    chooseFromMenu('create_room');

    expect(callsTo('session_create')).toHaveLength(0);
  });
});

describe('MainScreen のチャット欄の描き直し', () => {
  /** `streaming_status` and the chat answer with new objects at every call, as the real IPC does. */
  function answerWithNewObjects(chat: () => unknown[]) {
    const answer = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'signaling_get_chat_messages') return chat();
      return structuredClone(await answer(cmd, args));
    });
  }

  const message = (id: string) => ({
    id,
    sender_id: 'b',
    sender_name: 'Aki',
    content: `hello ${id}`,
    timestamp: 1,
    is_system: false,
    reactions: [],
  });

  it('音声の状態の取得が毎回新しい配列を返すとき、チャット欄が描き直されないこと', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    answerWithNewObjects(() => [message('m1')]);

    render(<MainScreen />);
    expect(await screen.findByText('hello m1')).toBeInTheDocument();
    await waitFor(() => expect(callsTo('streaming_status').length).toBeGreaterThanOrEqual(2));
    const drawn = chatPanelDraws.count;
    const polls = callsTo('streaming_status').length;

    await waitFor(() => expect(callsTo('streaming_status').length).toBeGreaterThanOrEqual(polls + 10), {
      timeout: 4000,
    });

    expect(chatPanelDraws.count).toBe(drawn);
  });

  it('新しいメッセージが届いたとき、チャット欄が描き直されて表示されること', async () => {
    current = inRoom();
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    let messages = [message('m1')];
    answerWithNewObjects(() => structuredClone(messages));

    render(<MainScreen />);
    expect(await screen.findByText('hello m1')).toBeInTheDocument();

    messages = [message('m1'), message('m2')];

    expect(await screen.findByText('hello m2', {}, { timeout: 3000 })).toBeInTheDocument();
  });
});

describe('MainScreen のバージョン違いと拒否の理由', () => {
  it('音声のバージョンが違う相手がいるとき、その参加者の行にだけ理由が出ること', async () => {
    current = inRoom();
    current.room!.participants = [
      { id: 'b', name: 'Aki', features: [], audio_mismatch: 'they_must_update' },
      { id: 'c', name: 'Bo', features: [], audio_mismatch: null },
    ];

    render(<MainScreen />);

    const reason = await screen.findByTestId('participant-audio-mismatch');
    expect(reason).toHaveTextContent(
      i18n.t('session.participant.audioMismatch.theyMustUpdate')
    );
    expect(reason.closest('[data-testid="participant"]')).toHaveTextContent('Aki');
    expect(
      screen.queryByText(i18n.t('session.audioMismatch.youMustUpdate'))
    ).not.toBeInTheDocument();
  });

  it('自分のバージョンが古くて音声をやり取りできない相手がいるとき、行の理由に加えて更新を促す通知が出ること', async () => {
    current = inRoom();
    current.room!.participants = [
      { id: 'b', name: 'Aki', features: [], audio_mismatch: 'you_must_update' },
    ];

    render(<MainScreen />);

    expect(await screen.findByTestId('participant-audio-mismatch')).toHaveTextContent(
      i18n.t('session.participant.audioMismatch.youMustUpdate')
    );
    expect(screen.getByText(i18n.t('session.audioMismatch.youMustUpdate'))).toBeInTheDocument();
  });

  it('入室が update_required で断られたとき、サーバーの文面でなく更新が必要だという文言を出すこと', async () => {
    current = snapshot({
      phase: 'error',
      error: 'Signaling server refused',
      error_code: 'update_required',
    });

    render(<MainScreen />);

    expect(
      await screen.findByText(new RegExp(i18n.t('error.update.required.message')))
    ).toBeInTheDocument();
    expect(screen.queryByText(/Signaling server refused/)).not.toBeInTheDocument();
  });

  it('同じ端末の別の接続に置き換えられたとき、退室した理由を出し、ルームを作れること', async () => {
    current = snapshot({
      phase: 'error',
      error: 'Left the room: another jamuru on this device joined it',
      error_code: 'replaced',
    });

    render(<MainScreen />);

    expect(
      await screen.findByText(new RegExp(i18n.t('error.room.replaced.message')))
    ).toBeInTheDocument();
    expect(screen.getByTestId('connection-panel-create-room')).toBeEnabled();
  });

  it('知らないコードで断られたとき、汎用の文言にサーバーの文面を添えて出すこと', async () => {
    current = snapshot({
      phase: 'error',
      error: 'Something the server says',
      error_code: 'unknown',
    });

    render(<MainScreen />);

    const shown = await screen.findByText(/Something the server says/);
    expect(shown).toHaveTextContent(i18n.t('error.generic.title'));
  });

  it('在室中に update_required で入り直せないとき、音声が止まっていないことと更新の手順を出すこと', async () => {
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'Update required',
      signaling_reconnect_error_code: 'update_required',
    });

    render(<MainScreen />);

    expect(
      await screen.findByText(i18n.t('session.signalingReconnect.updateRequired'))
    ).toBeInTheDocument();
    expect(i18n.t('session.signalingReconnect.updateRequired')).toMatch(/Audio is still running/);
  });

  it('在室中にルームが無くなって入り直せないとき、ルームを作り直すよう出すこと', async () => {
    statusLinks = [link('b', 'connected', { up: 5, down: 5 })];
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'Room not found',
      signaling_reconnect_error_code: 'room_not_found',
    });

    render(<MainScreen />);

    expect(
      await screen.findByText(i18n.t('session.signalingReconnect.roomGone'))
    ).toBeInTheDocument();
  });

  it('在室中に満室で入り直せないとき、理由をサーバーの文面でなく画面の言葉で出すこと', async () => {
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'Room is full (server words)',
      signaling_reconnect_error_code: 'room_full',
    });
    statusLinks = [];

    render(<MainScreen />);

    expect(
      await screen.findByText(
        i18n.t('session.signalingReconnect.failed', { reason: i18n.t('error.room.full.title') })
      )
    ).toBeInTheDocument();
  });

  it('在室中に入り直せず音声のつながりも無いとき、音声が止まっていないとは言わないこと', async () => {
    statusLinks = [];
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'Update required',
      signaling_reconnect_error_code: 'update_required',
    });

    render(<MainScreen />);

    expect(
      await screen.findByText(i18n.t('session.signalingReconnect.updateRequiredNoAudio'))
    ).toBeInTheDocument();
    expect(
      i18n.t('session.signalingReconnect.updateRequiredNoAudio')
    ).not.toMatch(/Audio is still running/);
  });

  it('音声のバージョンが違う相手がいるとき、その相手のミキサーのチャンネルは出さないこと', async () => {
    current = inRoom();
    current.room!.participants = [
      { id: 'b', name: 'Aki', features: [], audio_mismatch: 'they_must_update' },
      { id: 'c', name: 'Bo', features: [], audio_mismatch: null },
    ];

    render(<MainScreen />);

    await screen.findByTestId('participant-audio-mismatch');
    const ids = screen
      .getAllByTestId('channel-strip')
      .map((strip) => strip.getAttribute('data-channel-id'));
    expect(ids).toEqual(['local', 'c']);
  });

  it.each(['room_not_found', 'update_required', 'invalid_message'] as const)(
    'もう一度試しても通らない理由 (%s) で入り直せないとき、再接続のボタンを出さないこと',
    async (code) => {
      current = inRoom({
        connection_id: null,
        signaling_reconnect: 'failed',
        signaling_reconnect_error: 'refused',
        signaling_reconnect_error_code: code,
      });

      render(<MainScreen />);

      await screen.findByTestId('participant');
      expect(
        screen.queryByRole('button', { name: i18n.t('session.reconnect.retry') })
      ).not.toBeInTheDocument();
    }
  );

  it('時間をおけば通る理由で入り直せないとき、再接続のボタンを出すこと', async () => {
    current = inRoom({
      connection_id: null,
      signaling_reconnect: 'failed',
      signaling_reconnect_error: 'Server is busy',
      signaling_reconnect_error_code: 'server_busy',
    });

    render(<MainScreen />);

    expect(
      await screen.findByRole('button', { name: i18n.t('session.reconnect.retry') })
    ).toBeInTheDocument();
  });
});
