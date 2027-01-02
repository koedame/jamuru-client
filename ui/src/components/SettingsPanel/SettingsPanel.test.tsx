/**
 * SettingsPanel tabs: which item lives in which tab
 */

import { describe, it, expect, beforeAll } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { SettingsPanel, type SettingsPanelProps } from './SettingsPanel';
import i18n from '../../i18n';

// The real translations, so the tests read the same English as the screen.
beforeAll(() => i18n.changeLanguage('en'));

const noop = () => {};

const baseProps: SettingsPanelProps = {
  language: 'en',
  displayName: 'Taro',
  inputDevices: [],
  outputDevices: [],
  selectedInputId: null,
  selectedOutputId: null,
  onLanguageChange: noop,
  onDisplayNameChange: noop,
  onInputDeviceChange: noop,
  onOutputDeviceChange: noop,
  onUsageReportingChange: noop,
  onOpenLogFolder: noop,
  onOpenReportProblem: noop,
  onRunDiagnostics: noop,
  legal: {
    onOpenTerms: noop,
    onOpenLicense: noop,
    onOpenPrivacy: noop,
    onOpenAnnouncements: noop,
  },
};

function open(tab: string) {
  fireEvent.click(screen.getByRole('tab', { name: tab }));
}

describe('SettingsPanel tabs', () => {
  it('the panel is shown, the tabs are General, Audio, Privacy, Troubleshooting and About in that order', () => {
    render(<SettingsPanel {...baseProps} />);

    expect(screen.getAllByRole('tab').map((tab) => tab.textContent)).toEqual([
      'General',
      'Audio',
      'Privacy',
      'Troubleshooting',
      'About',
    ]);
  });

  it('the General tab is open, the display name, the language and the server are there and the rest is not', () => {
    render(<SettingsPanel {...baseProps} initialTab="general" />);

    expect(screen.getByLabelText('Display Name')).toHaveValue('Taro');
    expect(screen.getByLabelText('Language')).toBeInTheDocument();
    expect(document.getElementById('server-url-input')).not.toBeNull();
    expect(screen.queryByTestId('settings-legal')).not.toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  });

  it('the General tab is open, the choice between asking each time and taking no asks to buffer is there', () => {
    render(
      <SettingsPanel
        {...baseProps}
        initialTab="general"
        bufferAsks="ask"
        onBufferAsksChange={noop}
      />
    );

    const choice = screen.getByLabelText(/When someone asks me to buffer/);
    expect(choice).toHaveValue('ask');
    expect(
      Array.from(choice.querySelectorAll('option')).map((option) => option.textContent)
    ).toEqual(['Ask me each time', 'Do not take asks']);
  });

  it('a tab other than General is open, the choice for asks to buffer is not there', () => {
    render(
      <SettingsPanel
        {...baseProps}
        initialTab="general"
        bufferAsks="ask"
        onBufferAsksChange={noop}
      />
    );

    for (const tab of ['Audio', 'Privacy', 'Troubleshooting']) {
      open(tab);
      expect(screen.queryByLabelText(/When someone asks me to buffer/)).not.toBeInTheDocument();
    }
  });

  it('the Privacy tab is open, usage reporting is there and the diagnostics are not', () => {
    render(<SettingsPanel {...baseProps} initialTab="privacy" />);

    expect(screen.getByRole('switch', { name: 'Send usage data' })).toBeInTheDocument();
    expect(screen.queryByTestId('diagnostics-open-log-folder')).not.toBeInTheDocument();
    expect(screen.queryByRole('button', { name: 'Run Diagnostics' })).not.toBeInTheDocument();
  });

  it('the Troubleshooting tab is open, the diagnostics, the log folder and the problem report are there and usage reporting is not', () => {
    render(<SettingsPanel {...baseProps} initialTab="diagnostics" />);

    expect(screen.getByRole('button', { name: 'Run Diagnostics' })).toBeInTheDocument();
    expect(screen.getByTestId('diagnostics-open-log-folder')).toBeInTheDocument();
    expect(screen.getByTestId('diagnostics-report-problem')).toBeInTheDocument();
    expect(screen.queryByRole('switch')).not.toBeInTheDocument();
  });

  it('the About tab is chosen, the terms, the license, the privacy page and the announcements are there', () => {
    render(<SettingsPanel {...baseProps} />);

    open('About');

    for (const row of ['terms', 'license', 'privacy', 'announcements']) {
      expect(screen.getByTestId(`settings-legal-${row}`)).toBeInTheDocument();
    }
  });

  it('the Audio tab is chosen, the devices and the sample rate and buffer size are there', () => {
    render(<SettingsPanel {...baseProps} />);

    open('Audio');

    expect(document.getElementById('input-device')).not.toBeNull();
    expect(document.getElementById('sample-rate')).not.toBeNull();
    expect(document.getElementById('buffer-size')).not.toBeNull();
  });

  it('the Audio tab is chosen, both devices, both channel pairs and the delay estimate are there', () => {
    render(<SettingsPanel {...baseProps} />);

    open('Audio');

    expect(document.getElementById('output-device')).not.toBeNull();
    for (const channel of ['input-channel-l', 'input-channel-r', 'output-channel-l', 'output-channel-r']) {
      expect(document.getElementById(channel)).not.toBeNull();
    }
    expect(document.querySelector('.latency-card')).not.toBeNull();
  });

  it('the launch before did not end cleanly, its report is in the Privacy tab and not in Troubleshooting', () => {
    render(
      <SettingsPanel
        {...baseProps}
        previousHang={{ stage: 'device_open', stalled_ms: 20000 }}
        onSendPreviousHang={noop}
      />
    );

    open('Privacy');
    expect(screen.getByTestId('privacy-previous-hang')).toBeInTheDocument();

    open('Troubleshooting');
    expect(screen.queryByTestId('privacy-previous-hang')).not.toBeInTheDocument();
  });

  it('no rows for the terms are given, there is no About tab', () => {
    render(<SettingsPanel {...baseProps} legal={undefined} />);

    expect(screen.queryByRole('tab', { name: 'About' })).not.toBeInTheDocument();
  });

  it('the display name is typed in the General tab, the field stops at 32 characters', () => {
    render(<SettingsPanel {...baseProps} initialTab="general" />);

    expect(screen.getByLabelText('Display Name')).toHaveAttribute('maxlength', '32');
  });
});
