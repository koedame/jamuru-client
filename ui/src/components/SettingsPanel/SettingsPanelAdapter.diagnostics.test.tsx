import { describe, it, expect, beforeEach, vi } from 'vitest';
import { act, render, screen, fireEvent, waitFor } from '@testing-library/react';

import i18n from '../../i18n';
import { SettingsPanelAdapter } from './SettingsPanelAdapter';
import { audioSettings } from './audioSettingsFixture';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(() => Promise.resolve(() => {})),
}));

describe('the diagnostics in the settings panel', () => {
  beforeEach(async () => {
    invoke.mockReset();
    invoke.mockImplementation(async (command: string) => {
      if (command === 'settings_get') return audioSettings();
      if (command === 'config_get_peer_name') return 'Taro';
      return undefined;
    });
    await i18n.changeLanguage('en');
  });

  const runs = () => invoke.mock.calls.filter(([command]) => command === 'diagnostics_run_complete');

  it('the Troubleshooting tab is opened, the diagnostics start only once Run Diagnostics is pressed', async () => {
    render(<SettingsPanelAdapter initialTab="diagnostics" />);
    const run = await screen.findByRole('button', { name: 'Run Diagnostics' });
    await act(async () => {
      await Promise.resolve();
    });
    expect(runs()).toHaveLength(0);

    fireEvent.click(run);

    await waitFor(() => expect(runs()).toHaveLength(1));
  });
});
