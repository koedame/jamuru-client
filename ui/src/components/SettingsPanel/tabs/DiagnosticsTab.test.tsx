/**
 * DiagnosticsTab log file and report-a-problem sections
 */

import { describe, it, expect, vi, beforeAll } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { DiagnosticsTab } from './DiagnosticsTab';
import type { CompleteDiagnosticsResult } from '../../../lib/tauri';
import i18n from '../../../i18n';

// The real translations, so the tests read the same English as the screen.
beforeAll(() => i18n.changeLanguage('en'));

describe('DiagnosticsTab log file section', () => {
  it('the user presses the button, the handler runs', () => {
    const onOpenLogFolder = vi.fn();
    render(<DiagnosticsTab state="idle" onOpenLogFolder={onOpenLogFolder} />);

    fireEvent.click(screen.getByRole('button', { name: 'Open log folder' }));

    expect(onOpenLogFolder).toHaveBeenCalledTimes(1);
  });

  it('the folder could not be opened, the reason with its path is shown as an alert', () => {
    render(
      <DiagnosticsTab
        state="idle"
        onOpenLogFolder={() => {}}
        logFolderError="Could not open the log folder /logs/me.koeda.jamuru: No such file"
      />
    );

    expect(screen.getByRole('alert')).toHaveTextContent('/logs/me.koeda.jamuru');
  });

  it('the folder was opened, its path is shown under the button', () => {
    render(
      <DiagnosticsTab state="idle" onOpenLogFolder={() => {}} logFolder="/logs/me.koeda.jamuru" />
    );

    expect(screen.getByText('/logs/me.koeda.jamuru')).toBeInTheDocument();
  });

  it('no handler is given, the section is not shown', () => {
    render(<DiagnosticsTab state="idle" />);

    expect(screen.queryByTestId('diagnostics-log-file')).not.toBeInTheDocument();
  });
});

describe('DiagnosticsTab report a problem section', () => {
  it('nothing is rendered when there is no handler to start it', () => {
    render(<DiagnosticsTab state="idle" />);

    expect(screen.queryByTestId('diagnostics-report-problem')).not.toBeInTheDocument();
  });

  it('idle state shows a button that starts the flow', () => {
    const onOpenReportProblem = vi.fn();
    render(<DiagnosticsTab state="idle" onOpenReportProblem={onOpenReportProblem} />);

    fireEvent.click(screen.getByTestId('diagnostics-report-problem-start'));

    expect(onOpenReportProblem).toHaveBeenCalledTimes(1);
  });

  it('ready state shows exactly the preview text that would be sent', () => {
    render(
      <DiagnosticsTab
        state="idle"
        onOpenReportProblem={() => {}}
        reportProblemState="ready"
        reportProblemPreview={"line one\nline two"}
      />
    );

    expect(screen.getByTestId('diagnostics-report-problem-preview')).toHaveTextContent(
      'line one line two'
    );
  });

  it('the comment field is capped at 2000 characters', () => {
    render(
      <DiagnosticsTab state="idle" onOpenReportProblem={() => {}} reportProblemState="ready" />
    );

    expect(screen.getByTestId('diagnostics-report-problem-comment')).toHaveAttribute(
      'maxlength',
      '2000'
    );
  });

  it('pressing send calls the handler with no separate consent step', () => {
    const onSendReportProblem = vi.fn();
    render(
      <DiagnosticsTab
        state="idle"
        onOpenReportProblem={() => {}}
        reportProblemState="ready"
        onSendReportProblem={onSendReportProblem}
      />
    );

    fireEvent.click(screen.getByTestId('diagnostics-report-problem-send'));

    expect(onSendReportProblem).toHaveBeenCalledTimes(1);
  });

  it('sending state disables the send and cancel buttons', () => {
    render(
      <DiagnosticsTab
        state="idle"
        onOpenReportProblem={() => {}}
        reportProblemState="sending"
        onSendReportProblem={() => {}}
        onCancelReportProblem={() => {}}
      />
    );

    expect(screen.getByTestId('diagnostics-report-problem-send')).toBeDisabled();
    expect(screen.getByTestId('diagnostics-report-problem-cancel')).toBeDisabled();
  });

  it('sent state shows a confirmation instead of the form', () => {
    render(
      <DiagnosticsTab
        state="idle"
        onOpenReportProblem={() => {}}
        reportProblemState="sent"
        onCancelReportProblem={() => {}}
      />
    );

    expect(screen.queryByTestId('diagnostics-report-problem-comment')).not.toBeInTheDocument();
    fireEvent.click(screen.getByTestId('diagnostics-report-problem-close'));
  });

  it('error state shows the reason as an alert and offers a retry', () => {
    render(
      <DiagnosticsTab
        state="idle"
        onOpenReportProblem={() => {}}
        reportProblemState="error"
        reportProblemError="送信できませんでした"
        onSendReportProblem={() => {}}
      />
    );

    expect(screen.getByRole('alert')).toHaveTextContent('送信できませんでした');
    expect(screen.getByTestId('diagnostics-report-problem-send')).toHaveTextContent('Try again');
  });
});

const result = (
  peerReach: 'Wide' | 'Narrow' | 'Unknown',
  problems: CompleteDiagnosticsResult['problems'] = [],
): CompleteDiagnosticsResult =>
  ({
    overall_score: 80,
    recommended_preset: 'Balanced',
    zero_latency_compatible: false,
    network: {
      ip_support: {
        ipv4_available: true,
        ipv6_available: false,
        ipv4_addresses: [],
        ipv6_addresses: [],
        public_ipv4: null,
        public_ipv6: null,
      },
      nat_type: 'PerDestination',
      ipv6: 'NoAddress',
      upnp: 'Off',
      peer_reach: peerReach,
      connection_stability: 'A',
      jitter_ms: null,
      stability_metrics: {
        avg_rtt_ms: null,
        min_rtt_ms: null,
        max_rtt_ms: null,
        successful_probes: 0,
        failed_probes: 0,
        packet_loss_rate: 0,
      },
      signaling: { connected: true, connection_time_ms: 10, error: null },
      problems: [],
    },
    audio: {
      input_devices: [],
      output_devices: [],
      selected_input: null,
      selected_output: null,
      input_source: 'OsDefault',
      output_source: 'OsDefault',
      asio_devices: [],
      low_latency_support: {
        supports_32: false,
        supports_64: false,
        min_buffer_size: null,
        estimated_min_latency_ms: null,
      },
      overall_grade: 'A',
      problems: [],
    },
    cpu: {
      system: { cpu_cores: 4 },
      benchmarks: [],
      realtime_capable: true,
      grade: 'A',
      problems: [],
    },
    problems,
  }) as unknown as CompleteDiagnosticsResult;

describe('DiagnosticsTab connection summary', () => {

  it.each([
    ['Wide', 'settings.diagnostics.reach.wide'],
    ['Narrow', 'settings.diagnostics.reach.narrow'],
    ['Unknown', 'settings.diagnostics.reach.unknown'],
  ] as const)(
    'the network reaches %s, the summary row says so',
    (reach, key) => {
      render(<DiagnosticsTab state='complete' result={result(reach)} />);

      expect(screen.getByText(i18n.t(key))).toBeInTheDocument();
    },
  );

  it('IPv6 and UPnP are shown as rows of the network card', () => {
    render(<DiagnosticsTab state='complete' result={result('Narrow')} />);

    expect(
      screen.getByText(i18n.t('settings.diagnostics.ipv6Status.noAddress')),
    ).toBeInTheDocument();
    expect(
      screen.getByText(i18n.t('settings.diagnostics.upnpStatus.off')),
    ).toBeInTheDocument();
  });
});

describe('DiagnosticsTab result details', () => {
  const rows = (container: HTMLElement) =>
    Array.from(container.querySelectorAll('.diagnostics-tab__row-label')).map((row) => row.textContent);

  it('the results are shown, reachability is the first row of the network card', () => {
    const { container } = render(<DiagnosticsTab state="complete" result={result('Wide')} />);

    expect(rows(container)[0]).toBe('Reachability');
  });

  it.each([
    ['en', 'Min Buffer (guide)'],
    ['ja', '最小バッファ（目安）'],
  ])('the language is %s, the smallest buffer is shown as a guide', async (language, label) => {
    await i18n.changeLanguage(language);

    const { container } = render(<DiagnosticsTab state="complete" result={result('Wide')} />);

    expect(rows(container)).toContain(label);
    await i18n.changeLanguage('en');
  });

  it.each([
    [
      'en',
      'Another router sits outside your router',
      "Turn off the router function of the line's device (ONU or home gateway) or set it to bridge mode. If IPv6 works, peers connect over IPv6.",
    ],
    [
      'ja',
      'ルーターの外側に、もう 1 つルーターがあります',
      '回線の機器（ONU やホームゲートウェイ）のルーター機能を切るか、ブリッジにしてください。IPv6 が使えるなら、IPv6 でつながります。',
    ],
  ])('the language is %s, a problem found is listed with what to do about it', async (language, message, suggestion) => {
    await i18n.changeLanguage(language);

    render(
      <DiagnosticsTab
        state="complete"
        result={result('Wide', [
          { category: 'network', severity: 'Warning', code: { type: 'UpnpDoubleNat' } },
        ] as unknown as CompleteDiagnosticsResult['problems'])}
      />
    );

    expect(screen.getByText(message)).toBeInTheDocument();
    expect(screen.getByText(suggestion)).toBeInTheDocument();
    await i18n.changeLanguage('en');
  });
});
