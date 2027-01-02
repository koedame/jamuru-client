import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { act, render, renderHook } from '@testing-library/react';

vi.mock('@tauri-apps/api/core', () => ({
  invoke: vi.fn(),
  isTauri: vi.fn(),
}));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => () => {}),
  emit: vi.fn(),
}));

import { invoke as tauriInvoke, isTauri } from '@tauri-apps/api/core';
import { installFrontendLogging } from './logging';
import { useRoomRecording } from '../components/RecordingPanel/useRoomRecording';
import { useRoomAlignment } from '../components/RecordingPanel/useRoomAlignment';
import { useDeviceDelay } from '../components/SettingsPanel/useDeviceDelay';
import { ChatPanelAdapter } from '../components/ChatPanel/ChatPanelAdapter';

const backend = vi.mocked(tauriInvoke);

const answers: Record<string, unknown> = {
  recording_status: {
    recording: false,
    seconds: 0,
    dropped_frames: 0,
    self_dropped_frames: 0,
    file_name: null,
    last: null,
    peers: [],
  },
  alignment_status: { mode: 'off', latest_ms: null, voices: [] },
  delay_measure_status: { running: false },
  signaling_get_chat_messages: [],
};

const askedFor = (command: string) => backend.mock.calls.filter(([cmd]) => cmd === command).length;

const successLines = () =>
  backend.mock.calls
    .filter(([cmd]) => cmd === 'log_frontend')
    .map(([, args]) => (args as unknown as { message: string }).message)
    .filter((message) => / ok \(\d+ms\)/.test(message));

const pass = (ms: number) => act(() => vi.advanceTimersByTimeAsync(ms));

const polledReads: [string, () => unknown][] = [
  ['recording_status', () => renderHook(() => useRoomRecording(true))],
  ['alignment_status', () => renderHook(() => useRoomAlignment(true))],
  ['delay_measure_status', () => renderHook(() => useDeviceDelay(true))],
  ['signaling_get_chat_messages', () => render(<ChatPanelAdapter connId={1} myPeerId="peer-a" />)],
];

describe('the reads the screen repeats on a timer', () => {
  let uninstall: () => void;

  beforeEach(() => {
    vi.useFakeTimers();
    backend.mockReset();
    backend.mockImplementation(async (cmd) => answers[cmd]);
    vi.mocked(isTauri).mockReturnValue(true);
    uninstall = installFrontendLogging();
  });

  afterEach(() => {
    uninstall();
    vi.useRealTimers();
  });

  it.each(polledReads)('%s keeps succeeding, it adds no line to the log file', async (command, start) => {
    start();
    await pass(100);
    const askedAtStart = askedFor(command);
    const linesAtStart = successLines().length;

    await pass(30_000);

    expect(askedFor(command)).toBeGreaterThan(askedAtStart + 10);
    expect(successLines().slice(linesAtStart)).toEqual([]);
  });
});

const sources = import.meta.glob('../**/*.{ts,tsx}', {
  query: '?raw',
  import: 'default',
  eager: true,
}) as Record<string, string>;

const TIMERS_THAT_ASK_THE_APP_NOTHING = [
  '../components/MixerPanel/usePeakHold.ts',
  '../components/SettingsHelp/useHelpPresence.tsx',
  '../components/SettingsHelp/useHelpRemaining.ts',
  '../components/SettingsPanel/SettingsPanelAdapter.tsx',
];

describe('timers in the screen sources', () => {
  it('a file starts its own setInterval, it is one that asks the app nothing (a repeated read goes through pollEvery)', () => {
    const withOwnInterval = Object.entries(sources)
      .filter(([path]) => !/\.(test|stories)\.tsx?$/.test(path) && path !== './polling.ts')
      .filter(([, code]) => /\bsetInterval\s*\(/.test(code))
      .map(([path]) => path)
      .sort();

    expect(withOwnInterval).toEqual(TIMERS_THAT_ASK_THE_APP_NOTHING);
  });
});
