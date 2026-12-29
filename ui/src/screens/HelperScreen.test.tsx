/**
 * HelperScreen: the window someone helping works in.
 *
 * The window is the helped app's own screen, drawn from the helped app's state
 * over the relay, so what these tests look at is what it asks of the helped app
 * (every command goes out as a call to it) and what it does not offer.
 * What the helped app allows is `src-tauri/src/rpc` and is tested there.
 */

import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { act, fireEvent, render, screen, waitFor, within } from '@testing-library/react';

import i18n from '../i18n';
import en from '../../locales/en.json';
import { setBackend, tauriBackend } from '../lib/backend';
import { helperBackend, REMOTE_EVENT } from '../lib/helperBackend';
import type { SessionSnapshot } from '../lib/tauri';
import type { MixerSnapshot } from '../lib/tauri';
import { presenceIdOf } from '../lib/presence';
import { audioSettings } from '../components/SettingsPanel/audioSettingsFixture';
import { HelperScreen } from './HelperScreen';

const invoke = vi.hoisted(() => vi.fn());
/** Who listens for each event name (every subscription to the helped app's events is one). */
const listeners = vi.hoisted(() => new Map<string, Array<(event: { payload: unknown }) => void>>());

vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn((name: string, handler: (event: { payload: unknown }) => void) => {
    listeners.set(name, [...(listeners.get(name) ?? []), handler]);
    return Promise.resolve(() =>
      listeners.set(name, (listeners.get(name) ?? []).filter((held) => held !== handler))
    );
  }),
  emit: vi.fn(),
  emitTo: vi.fn(),
}));
function inRoom(): SessionSnapshot {
  return {
    revision: 1,
    phase: 'connected',
    connection_id: 1,
    test_room_invite_code: null,
    joining_code: null,
    error: null,
    room: {
      room_id: 'room-1',
      invite_code: 'ABC234XYZ',
      peer_id: 'bo-id',
      peer_name: 'Bo',
      participants: [{ id: 'aki-id', name: 'Aki', features: ['peer_message'] }],
    },
    signaling_reconnect: 'idle',
    signaling_reconnect_error: null,
    streaming_peer_ids: [],
    streaming_peer_id: null,
  };
}

/** The calls the window made of the helped app, by method, with their parameters. */
let asked: Array<{ method: string; params: Record<string, unknown> }>;
/** Commands the window kept for itself. */
let own: string[];
let helpedSettings = audioSettings();
/** Whether the helped app says it took what the helper pointed at. */
let presenceDelivered = true;
let helpedMixer: MixerSnapshot;
/** What the helped app answers `settings_change` with, or fails with. */
let onChange: (params: Record<string, unknown>) => unknown;

function askedOf(method: string) {
  return asked.filter((c) => c.method === method);
}

/** The helped app announces an event. */
function hear(name: string, payload: unknown) {
  act(() => (listeners.get(REMOTE_EVENT) ?? []).forEach((heard) => heard({ payload: { name, payload } })));
}

beforeAll(async () => {
  await i18n.changeLanguage('en');
});

beforeEach(() => {
  asked = [];
  own = [];
  helpedMixer = {
    revision: 1,
    local: { volume: 80, pan: 0 },
    peers: { 'aki-id': { volume: 80, pan: 0, muted: false } },
  };
  helpedSettings = audioSettings({ revision: 1, buffer_size: 64 });
  presenceDelivered = true;
  onChange = () => audioSettings({ revision: 2, buffer_size: 128 });
  listeners.clear();
  setBackend(helperBackend);
  invoke.mockReset();
  invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd !== 'help_call') {
      own.push(cmd);
      if (cmd === 'help_window_info') return { peer_name: 'Bo' };
      return undefined;
    }
    const { method, params } = args as { method: string; params: Record<string, unknown> };
    asked.push({ method, params });
    switch (method) {
      case 'session_get':
        return inRoom();
      case 'help_presence':
        return { delivered: presenceDelivered };
      case 'settings_get':
        return helpedSettings;
      case 'settings_change': {
        const result = onChange(params);
        if (result instanceof Error) throw { code: 'failed', message: result.message };
        return result;
      }
      case 'streaming_status':
        return { is_active: false, device_problems: [] };
      case 'config_get_sample_rate':
        return 48000;
      case 'config_get_transmit_channels':
        return 2;
      case 'mixer_get':
      case 'mixer_set_peer_volume':
      case 'mixer_set_peer_pan':
        return helpedMixer;
      default:
        return undefined;
    }
  });
});

afterEach(() => {
  setBackend(tauriBackend);
});

describe('HelperScreen', () => {
  it('手伝いの画面を開いたとき、相手の名前を示す帯と、相手のルームの画面が出ること', async () => {
    render(<HelperScreen />);

    expect(await screen.findByTestId('settings-help-window-banner')).toHaveTextContent(
      "You are looking at Bo's jamuru settings together."
    );
    expect(await screen.findByTestId('room-code')).toHaveTextContent('ABC234XYZ');
    expect(await screen.findByTestId('participant-list')).toHaveTextContent('Aki');
  });

  it('画面が相手のアプリの状態を読むとき、呼びはすべて手伝いの口へ向かい、自分のアプリの状態を読まないこと', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');

    expect(askedOf('session_get')).toHaveLength(1);
    await waitFor(() => expect(askedOf('streaming_status').length).toBeGreaterThan(0));
    // The window's own business is answered here; nothing else is.
    expect(own.filter((cmd) => cmd !== 'help_call' && cmd !== 'help_window_info')).toEqual([]);
  });

  it('画面を出すとき、相手の代わりに話す・抜ける操作は出さず、相手の履歴・接続先は聞かないこと', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');

    expect(screen.queryByTestId('leave-room')).not.toBeInTheDocument();
    expect(screen.queryByTestId('settings-help-ask-open')).not.toBeInTheDocument();
    expect(screen.queryByRole('textbox', { name: /message/i })).not.toBeInTheDocument();
    const methods = asked.map((c) => c.method);
    for (const forbidden of [
      'config_get_effective_server_url',
      'signaling_send_chat',
      'session_leave',
    ]) {
      expect(methods).not.toContain(forbidden);
    }
    // Its size is its own to set, not the helped app's.
    expect(own).not.toContain('window_resize_main');
  });

  it('相手のアプリが残り時間を知らせてきたとき、何もしないと手伝いが終わるまでの時間が帯の下に出ること', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    expect(screen.queryByTestId('settings-help-window-remaining')).not.toBeInTheDocument();

    hear('help:remaining', { remaining_ms: 12 * 60 * 1000 - 500 });

    expect(await screen.findByTestId('settings-help-window-remaining')).toHaveTextContent(
      en.settingsHelp.helper.remaining.replace('{{time}}', '12:00')
    );
  });

  it('設定ボタンを押したとき、相手の音声の設定が読まれて手伝い用のパネルに出ること', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');

    fireEvent.click(screen.getByRole('button', { name: en.settings.title }));

    const panel = await screen.findByTestId('settings-help-panel');
    await waitFor(() => expect((panel.querySelector('#buffer-size') as HTMLSelectElement).value).toBe('64'));
    expect(askedOf('settings_get')).toHaveLength(1);
  });

  it.each([
    ['devices-input-limiter-toggle', 'input_limiter'],
    ['devices-output-limiter-toggle', 'output_limiter'],
  ])('パネルで %s を切ったとき、%s の切り替えが相手のアプリへ送られること', async (testId, setting) => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    fireEvent.click(screen.getByRole('button', { name: en.settings.title }));
    await screen.findByTestId('settings-help-panel');

    fireEvent.click(await screen.findByTestId(testId));

    await waitFor(() =>
      expect(askedOf('settings_change')).toEqual([
        { method: 'settings_change', params: { change: { setting, enabled: false } } },
      ])
    );
  });

  it('パネルで設定を選んだとき、その 1 件が相手のアプリの settings_change として送られ、返った設定が出ること', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    fireEvent.click(screen.getByRole('button', { name: en.settings.title }));
    const panel = await screen.findByTestId('settings-help-panel');

    fireEvent.change(panel.querySelector('#buffer-size')!, { target: { value: '128' } });

    await waitFor(() =>
      expect(askedOf('settings_change')).toEqual([
        { method: 'settings_change', params: { change: { setting: 'buffer_size', samples: 128 } } },
      ])
    );
    await waitFor(() => expect((panel.querySelector('#buffer-size') as HTMLSelectElement).value).toBe('128'));
  });

  it('相手のアプリが設定を知らせてきたとき、パネルがそれに追いつき、古い知らせでは戻らないこと', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    fireEvent.click(screen.getByRole('button', { name: en.settings.title }));
    const panel = await screen.findByTestId('settings-help-panel');
    await waitFor(() => expect((panel.querySelector('#buffer-size') as HTMLSelectElement).value).toBe('64'));

    hear('audio:config-changed', audioSettings({ revision: 5, buffer_size: 256 }));
    await waitFor(() => expect((panel.querySelector('#buffer-size') as HTMLSelectElement).value).toBe('256'));

    hear('audio:config-changed', audioSettings({ revision: 3, buffer_size: 32 }));
    expect((panel.querySelector('#buffer-size') as HTMLSelectElement).value).toBe('256');
  });

  it('相手のアプリが設定を適用できなかったとき、決まった理由が利用者の言葉で出ること', async () => {
    onChange = () => new Error('device_gone');
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    fireEvent.click(screen.getByRole('button', { name: en.settings.title }));
    const panel = await screen.findByTestId('settings-help-panel');

    fireEvent.change(panel.querySelector('#buffer-size')!, { target: { value: '128' } });

    expect(await screen.findByTestId('settings-help-panel-status')).toHaveTextContent(
      en.settingsHelp.helper.refused.device_gone.replace('{{name}}', 'Bo')
    );
  });

  it('相手のメーターの読み取りがまだ返らないとき、次の読み取りを頼まないこと', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    let answer: (status: unknown) => void = () => {};
    const base = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'help_call' && (args as { method: string }).method === 'streaming_status') {
        asked.push({ method: 'streaming_status', params: {} });
        return new Promise((resolve) => (answer = resolve));
      }
      return base(cmd, args);
    });
    try {
      render(<HelperScreen />);
      await screen.findByTestId('room-code');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(2000);
      });
      expect(askedOf('streaming_status')).toHaveLength(1);

      answer({ is_active: false, device_problems: [] });
      await act(async () => {
        await vi.advanceTimersByTimeAsync(300);
      });
      expect(askedOf('streaming_status').length).toBeGreaterThan(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it('窓が見えていないとき、相手のメーターを読みに行かないこと', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const visibility = vi.spyOn(document, 'visibilityState', 'get').mockReturnValue('hidden');
    try {
      render(<HelperScreen />);
      await screen.findByTestId('room-code');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(1000);
      });

      expect(askedOf('streaming_status')).toHaveLength(0);

      visibility.mockReturnValue('visible');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(300);
      });
      expect(askedOf('streaming_status').length).toBeGreaterThan(0);
    } finally {
      visibility.mockRestore();
      vi.useRealTimers();
    }
  });

  it('相手のメーターがすぐ返るとき、読み取りは 1 秒に 10 回を超えないこと', async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    const readAt: number[] = [];
    const base = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'help_call' && (args as { method: string }).method === 'streaming_status') readAt.push(Date.now());
      return base(cmd, args);
    });
    try {
      render(<HelperScreen />);
      await screen.findByTestId('room-code');
      await act(async () => {
        await vi.advanceTimersByTimeAsync(3000);
      });

      expect(readAt.length).toBeGreaterThan(20);
      const tooClose = readAt.slice(10).filter((at, i) => at - readAt[i] < 1000);
      expect(tooClose).toEqual([]);
    } finally {
      vi.useRealTimers();
    }
  });

  it('相手が録音しているとき、手伝う人の画面には録音のカードも通知も出さず、録音の状態を聞かないこと', async () => {
    const base = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (cmd: string, args?: Record<string, unknown>) => {
      if (cmd === 'help_call' && (args as { method: string }).method === 'recording_status') {
        asked.push({ method: 'recording_status', params: {} });
        return { recording: true, seconds: 5, dropped_frames: 0, self_dropped_frames: 0, file_name: 'a.wav', last: null, peers: [] };
      }
      return base(cmd, args);
    });
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    await waitFor(() => expect(askedOf('streaming_status').length).toBeGreaterThan(1));

    expect(screen.queryByTestId('recording-panel')).not.toBeInTheDocument();
    expect(screen.queryByTestId('recording-mark')).not.toBeInTheDocument();
    expect(askedOf('recording_status')).toHaveLength(0);
  });

  it('手伝いの画面を開いたとき、動きが相手にも見えていることが示され、相手の画面に届いたときだけ印が点くこと', async () => {
    presenceDelivered = false;
    render(<HelperScreen />);

    const notice = await screen.findByTestId('settings-help-window-presence');
    expect(notice).toHaveTextContent('Bo can also see where you point and focus');
    await waitFor(() => expect(askedOf('help_presence').length).toBeGreaterThan(0));
    expect(notice).toHaveAttribute('data-delivered', 'false');

    presenceDelivered = true;
    const button = await screen.findByRole('button', { name: en.settings.title });
    fireEvent.pointerMove(button, { clientX: 5, clientY: 5 });

    await waitFor(() => expect(notice).toHaveAttribute('data-delivered', 'true'));
  });

  it('設定パネルを開いたとき、その旨が相手の画面に伝わり、閉じるとそれも伝わること', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');
    await waitFor(() => expect(askedOf('help_presence').length).toBeGreaterThan(0));
    expect(askedOf('help_presence').slice(-1)[0]?.params).toMatchObject({ presence: { panel: false } });

    fireEvent.click(screen.getByRole('button', { name: en.settings.title }));
    await waitFor(() =>
      expect(askedOf('help_presence').slice(-1)[0]?.params).toMatchObject({ presence: { panel: true } })
    );

    fireEvent.click(screen.getByRole('button', { name: en.common.button.close }));
    await waitFor(() =>
      expect(askedOf('help_presence').slice(-1)[0]?.params).toMatchObject({ presence: { panel: false } })
    );
  });

  it('ボタンの上にポインタを置いたとき、部品の名前と位置だけが送られ、文字や座標は送られないこと', async () => {
    render(<HelperScreen />);
    const button = await screen.findByRole('button', { name: en.settings.title });
    await waitFor(() => expect(askedOf('help_presence').length).toBeGreaterThan(0));
    asked = [];

    fireEvent.pointerMove(button, { clientX: 3, clientY: 4 });

    await waitFor(() => expect(askedOf('help_presence').length).toBeGreaterThan(0));
    const sent = askedOf('help_presence')[0].params as { presence: { hover: Record<string, unknown> } };
    expect(Object.keys(sent)).toEqual(['presence']);
    expect(Object.keys(sent.presence.hover).sort()).toEqual(['id', 'x', 'y']);
    expect(JSON.stringify(sent)).not.toContain(en.settings.title);
  });

  it('相手が部品を指していると知らせてきたとき、その部品に枠が出て、指すのをやめると消えること', async () => {
    render(<HelperScreen />);
    const button = await screen.findByRole('button', { name: en.settings.title });
    const id = presenceIdOf(button)!;

    hear('help:presence', { hover: { id, x: 0.5, y: 0.5 }, focus: null });
    // jsdom has no layout: the part is given the room it would take.
    button.getBoundingClientRect = () =>
      ({ left: 10, top: 20, width: 40, height: 30, right: 50, bottom: 50, x: 10, y: 20, toJSON: () => ({}) }) as DOMRect;
    hear('help:presence', { hover: { id, x: 0.5, y: 0.5 }, focus: null });

    const mark = await screen.findByTestId('presence-mark-hover');
    expect(mark).toHaveStyle({ left: '10px', top: '20px', width: '40px', height: '30px' });
    expect(mark).toHaveTextContent('Bo');

    hear('help:presence', { hover: null, focus: null });
    await waitFor(() => expect(screen.queryByTestId('presence-mark-hover')).not.toBeInTheDocument());
  });

  it('相手が画面にない部品の名前を知らせてきたとき、枠は出ないこと', async () => {
    render(<HelperScreen />);
    await screen.findByTestId('room-code');

    hear('help:presence', { hover: { id: 'no-such-part', x: 0.5, y: 0.5 }, focus: { id: 'nor-this', x: 0.5, y: 0.5 } });

    expect(screen.queryByTestId('presence-marks')).not.toBeInTheDocument();
  });

  const fader = (key: 'volumeLabel' | 'panLabel') =>
    screen.findByLabelText(i18n.t(`mixer.channel.${key}`, { name: 'Aki' }));

  it('手伝う人が相手のマイクのミュートを押したとき、相手のアプリへ streaming_set_mute が送られること', async () => {
    render(<HelperScreen />);
    const [own] = await screen.findAllByTestId('channel-strip');

    fireEvent.click(within(own).getByTestId('channel-mute'));

    await waitFor(() =>
      expect(askedOf('streaming_set_mute').map((c) => c.params)).toEqual([{ muted: true }])
    );
  });

  it('手伝う人が参加者の音量と左右の位置を動かしたとき、相手のアプリへその値が送られること', async () => {
    render(<HelperScreen />);

    fireEvent.change(await fader('volumeLabel'), { target: { value: '30' } });
    fireEvent.change(await fader('panLabel'), { target: { value: '-40' } });

    await waitFor(() =>
      expect(askedOf('mixer_set_peer_volume').map((c) => c.params)).toEqual([{ peerId: 'aki-id', volume: 30 }])
    );
    await waitFor(() =>
      expect(askedOf('mixer_set_peer_pan').map((c) => c.params)).toEqual([{ peerId: 'aki-id', pan: -40 }])
    );
  });

  it('相手のアプリが音量と左右の位置の変化を知らせてきたとき、手伝う人の画面のフェーダーが追いつくこと', async () => {
    render(<HelperScreen />);
    await waitFor(async () => expect(await fader('volumeLabel')).toHaveValue('80'));

    hear('mixer:changed', {
      ...helpedMixer,
      revision: 2,
      peers: { 'aki-id': { volume: 55, pan: 35, muted: false } },
    });

    await waitFor(async () => expect(await fader('volumeLabel')).toHaveValue('55'));
    expect(await fader('panLabel')).toHaveValue('35');
  });

  it('相手が部品にフォーカスしていると知らせてきたとき、その部品にフォーカスの枠が出ること', async () => {
    render(<HelperScreen />);
    const button = await screen.findByRole('button', { name: en.settings.title });
    const id = presenceIdOf(button)!;
    button.getBoundingClientRect = () =>
      ({ left: 10, top: 20, width: 40, height: 30, right: 50, bottom: 50, x: 10, y: 20, toJSON: () => ({}) }) as DOMRect;

    hear('help:presence', { hover: null, focus: { id, x: 0.5, y: 0.5 } });

    const mark = await screen.findByTestId('presence-mark-focus');
    expect(mark).toHaveStyle({ left: '10px', top: '20px', width: '40px', height: '30px' });
    expect(screen.queryByTestId('presence-mark-hover')).not.toBeInTheDocument();
  });
});
