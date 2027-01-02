import { describe, it, expect, afterAll } from 'vitest';
import { render, screen } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';

import i18n from '../../i18n';
import { ConnectionIndicator } from './ConnectionIndicator';

afterAll(() => i18n.changeLanguage('en'));

describe('ConnectionIndicator wording', () => {
  it.each([
    ['ja', 'disconnected', '未接続'],
    ['ja', 'connecting', '接続中...'],
    ['ja', 'connected', '接続中'],
    ['ja', 'unstable', '不安定'],
    ['ja', 'error', '切断されました'],
    ['en', 'disconnected', 'Disconnected'],
    ['en', 'connecting', 'Connecting...'],
    ['en', 'connected', 'Connected'],
    ['en', 'unstable', 'Unstable'],
    ['en', 'error', 'Disconnected'],
  ] as const)('in %s, the %s status reads "%s"', async (language, status, words) => {
    await i18n.changeLanguage(language);

    render(<ConnectionIndicator status={status} />);

    expect(screen.getByText(words, { exact: true })).toBeInTheDocument();
    expect(screen.getByRole('status')).toHaveAccessibleName(expect.stringContaining(words));
  });

  it.each([
    ['ja', '接続状態: 接続中 (15ms)'],
    ['en', 'Connection: Connected (15ms)'],
  ])('in %s, what is read out says it is about the connection: "%s"', async (language, words) => {
    await i18n.changeLanguage(language);

    render(<ConnectionIndicator status="connected" latencyMs={15} />);

    expect(screen.getByRole('status')).toHaveAccessibleName(words);
  });

  it('the status changes, what is read out changes with it', async () => {
    await i18n.changeLanguage('ja');
    const { rerender } = render(<ConnectionIndicator status="connected" />);
    expect(screen.getByRole('status')).toHaveAccessibleName(expect.stringContaining('接続中'));

    rerender(<ConnectionIndicator status="error" />);

    expect(screen.getByRole('status')).toHaveAccessibleName(expect.stringContaining('切断されました'));
  });
});
