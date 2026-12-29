/**
 * The switch for the name check before entering a room, in the settings
 * panel's General tab, against a backend that keeps `ask_name_on_entry` in the
 * saved config.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';

import i18n from '../../i18n';
import { SettingsPanelAdapter } from './SettingsPanelAdapter';
import { audioSettings } from './audioSettingsFixture';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));

function fakeBackend(saved: { ask_name_on_entry: boolean }, failToSave = false) {
  invoke.mockImplementation(async (command: string, args?: unknown) => {
    switch (command) {
      case 'config_load':
        return { ...saved, buffer_size: 64 };
      case 'config_set_ask_name_on_entry':
        if (failToSave) throw new Error('disk full');
        saved.ask_name_on_entry = (args as { enabled: boolean }).enabled;
        return undefined;
      case 'settings_get':
        return audioSettings();
      case 'config_get_peer_name':
        return 'Taro';
      default:
        return undefined;
    }
  });
}

describe('the name check switch in the settings panel', () => {
  beforeEach(async () => {
    invoke.mockReset();
    await i18n.changeLanguage('en');
  });

  it('the name is asked before entering, the switch is on', async () => {
    fakeBackend({ ask_name_on_entry: true });
    render(<SettingsPanelAdapter />);

    const toggle = await screen.findByTestId('general-ask-name-toggle');

    expect(toggle).toBeChecked();
  });

  it('the name check was stopped from the dialog, the switch is off', async () => {
    fakeBackend({ ask_name_on_entry: false });
    render(<SettingsPanelAdapter />);

    const toggle = await screen.findByTestId('general-ask-name-toggle');

    await waitFor(() => expect(toggle).not.toBeChecked());
  });

  it('the audio devices are still being listed, the saved name and switch are already shown', async () => {
    fakeBackend({ ask_name_on_entry: false });
    const backend = invoke.getMockImplementation()!;
    invoke.mockImplementation((command: string, args?: unknown) =>
      command === 'settings_get' ? new Promise(() => {}) : backend(command, args)
    );
    render(<SettingsPanelAdapter />);

    expect(screen.queryByDisplayValue('User')).not.toBeInTheDocument();
    expect(await screen.findByDisplayValue('Taro')).toBeInTheDocument();
    expect(await screen.findByTestId('general-ask-name-toggle')).not.toBeChecked();
  });

  it('the switch is turned back on, the setting is saved as on', async () => {
    const saved = { ask_name_on_entry: false };
    fakeBackend(saved);
    render(<SettingsPanelAdapter />);
    const toggle = await screen.findByTestId('general-ask-name-toggle');
    await waitFor(() => expect(toggle).not.toBeChecked());

    fireEvent.click(toggle);

    await waitFor(() => expect(saved.ask_name_on_entry).toBe(true));
    expect(invoke.mock.calls.filter(([command]) => command === 'config_set_ask_name_on_entry')).toEqual([
      ['config_set_ask_name_on_entry', { enabled: true }, undefined],
    ]);
  });

  it('saving fails, the switch goes back to what is saved', async () => {
    fakeBackend({ ask_name_on_entry: true }, true);
    render(<SettingsPanelAdapter />);
    const toggle = await screen.findByTestId('general-ask-name-toggle');

    fireEvent.click(toggle);

    await waitFor(() => expect(toggle).toBeChecked());
  });
});

describe('the display name in the settings panel', () => {
  beforeEach(async () => {
    invoke.mockReset();
    await i18n.changeLanguage('en');
  });

  it('the name is cleared, an error says one is needed and nothing is saved', async () => {
    fakeBackend({ ask_name_on_entry: true });
    render(<SettingsPanelAdapter />);
    const field = await screen.findByLabelText('Display Name');
    await waitFor(() => expect(field).toHaveValue('Taro'));

    fireEvent.change(field, { target: { value: '   ' } });

    expect(await screen.findByText(i18n.t('settings.profile.nameRequired'))).toBeTruthy();
    expect(invoke.mock.calls.map(([command]) => command)).not.toContain('config_set_peer_name');
  });
});
