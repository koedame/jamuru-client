/**
 * Usage reporting in the settings panel, against a backend that behaves like
 * the app's: the switch sets the one setting with `config_set_usage_reporting`,
 * and `usage_preview` returns nothing while it is off.
 */

import { describe, it, expect, beforeEach, vi } from 'vitest';
import { render, screen, fireEvent, waitFor } from '@testing-library/react';

import i18n from '../../i18n';
import en from '../../../locales/en.json';
import ja from '../../../locales/ja.json';
import { SettingsPanelAdapter } from './SettingsPanelAdapter';
import { audioSettings } from './audioSettingsFixture';

const invoke = vi.hoisted(() => vi.fn());
vi.mock('@tauri-apps/api/core', () => ({ invoke }));
vi.mock('@tauri-apps/api/event', () => ({ listen: vi.fn(() => Promise.resolve(() => {})) }));

const INSTALL_LINE =
  '{"v":1,"seq":1,"event":"app_start","install_id":"a91d5c0e7b3f4a68b2c1d0e9f8a7b6c5"}';

/** A stand-in for the app: `usage_reporting` lives in the saved config. */
function fakeBackend(saved: { usage_reporting: boolean }) {
  const calls: { command: string; args: unknown }[] = [];
  invoke.mockImplementation(async (command: string, args?: unknown) => {
    calls.push({ command, args });
    switch (command) {
      case 'config_load':
        return { ...saved, buffer_size: 64 };
      case 'config_set_usage_reporting':
        saved.usage_reporting = (args as { enabled: boolean }).enabled;
        return undefined;
      case 'usage_preview':
        return saved.usage_reporting ? INSTALL_LINE : '';
      case 'settings_get':
        return audioSettings();
      case 'config_get_peer_name':
        return 'Taro';
      default:
        return undefined;
    }
  });
  return calls;
}

describe('the usage reporting switch in the settings panel', () => {
  beforeEach(async () => {
    invoke.mockReset();
    await i18n.changeLanguage('en');
  });

  it('the app is opened for the first time, the switch is off and no dialog asks about it', async () => {
    fakeBackend({ usage_reporting: false });
    render(<SettingsPanelAdapter initialTab="privacy" />);

    const toggle = await screen.findByRole('switch', { name: en.settings.privacy.usageToggle });

    expect(toggle).not.toBeChecked();
    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
    expect(screen.queryByRole('alertdialog')).not.toBeInTheDocument();
  });

  it('the setting is saved on, the switch starts on', async () => {
    fakeBackend({ usage_reporting: true });
    render(<SettingsPanelAdapter initialTab="privacy" />);

    const toggle = await screen.findByRole('switch', { name: en.settings.privacy.usageToggle });

    await waitFor(() => expect(toggle).toBeChecked());
  });

  it('the saved settings are not read yet, no switch claims it is off, and it appears on once they are', async () => {
    fakeBackend({ usage_reporting: true });
    const backend = invoke.getMockImplementation()!;
    let answer = () => {};
    const held = new Promise<void>((resolve) => (answer = resolve));
    invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'config_load') await held;
      return backend(command, args);
    });
    render(<SettingsPanelAdapter initialTab="privacy" />);
    await waitFor(() => expect(invoke.mock.calls.map(([command]) => command)).toContain('config_load'));

    expect(screen.queryByRole('switch', { name: en.settings.privacy.usageToggle })).not.toBeInTheDocument();

    answer();

    expect(await screen.findByRole('switch', { name: en.settings.privacy.usageToggle })).toBeChecked();
  });

  it('the user turns the switch on, the setting is saved as on and nothing else in the config changes', async () => {
    const saved = { usage_reporting: false };
    const calls = fakeBackend(saved);
    render(<SettingsPanelAdapter initialTab="privacy" />);

    fireEvent.click(await screen.findByRole('switch', { name: en.settings.privacy.usageToggle }));

    await waitFor(() => expect(saved.usage_reporting).toBe(true));
    // Only the switch's own setting travels: nothing read earlier is written
    // back over a change made meanwhile.
    expect(calls).toContainEqual({ command: 'config_set_usage_reporting', args: { enabled: true } });
  });

  it('saving fails, the switch goes back and the reason is shown', async () => {
    fakeBackend({ usage_reporting: false });
    const backend = invoke.getMockImplementation()!;
    invoke.mockImplementation(async (command: string, args?: unknown) => {
      if (command === 'config_set_usage_reporting') throw 'disk full';
      return backend(command, args);
    });
    render(<SettingsPanelAdapter initialTab="privacy" />);

    const toggle = await screen.findByRole('switch', { name: en.settings.privacy.usageToggle });
    fireEvent.click(toggle);

    expect(await screen.findByRole('alert')).toHaveTextContent('disk full');
    await waitFor(() => expect(toggle).not.toBeChecked());
  });

  it('the user turns it on and asks what is sent, the lines with the install ID are shown', async () => {
    const saved = { usage_reporting: false };
    fakeBackend(saved);
    render(<SettingsPanelAdapter initialTab="privacy" />);

    fireEvent.click(await screen.findByRole('switch', { name: en.settings.privacy.usageToggle }));
    await waitFor(() => expect(saved.usage_reporting).toBe(true));
    fireEvent.click(screen.getByRole('button', { name: en.settings.privacy.usageShow }));

    expect(await screen.findByTestId('privacy-usage-preview')).toHaveTextContent(INSTALL_LINE);
  });

  it('the user turns it off while the lines are shown, they are replaced by a note that nothing is sent and there is no ID', async () => {
    fakeBackend({ usage_reporting: true });
    render(<SettingsPanelAdapter initialTab="privacy" />);

    const toggle = await screen.findByRole('switch', { name: en.settings.privacy.usageToggle });
    await waitFor(() => expect(toggle).toBeChecked());
    fireEvent.click(screen.getByRole('button', { name: en.settings.privacy.usageShow }));
    expect(await screen.findByTestId('privacy-usage-preview')).toHaveTextContent(INSTALL_LINE);

    fireEvent.click(toggle);

    await waitFor(() =>
      expect(screen.getByTestId('privacy-usage-preview')).toHaveTextContent(
        en.settings.privacy.usagePreviewOff
      )
    );
    expect(screen.getByTestId('privacy-usage-preview')).not.toHaveTextContent('install_id');
  });

  it.each([
    ['en', en],
    ['ja', ja],
  ])('the language is %s, the section reads in that language', async (language, bundle) => {
    fakeBackend({ usage_reporting: false });
    await i18n.changeLanguage(language);
    render(<SettingsPanelAdapter initialTab="privacy" />);

    await screen.findByRole('switch', { name: bundle.settings.privacy.usageToggle });

    const section = screen.getByTestId('privacy-usage');
    expect(section).toHaveTextContent(bundle.settings.privacy.usageSent);
    expect(section).toHaveTextContent(bundle.settings.privacy.usageNotSent);
    expect(section).toHaveTextContent(bundle.settings.privacy.usageDeviceNames);
    expect(section).toHaveTextContent(bundle.settings.privacy.usageIdNote);
  });
});
