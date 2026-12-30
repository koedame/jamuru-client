/**
 * ConnectionPanel: the way into the connection and device check before joining
 */

import { describe, it, expect, vi, beforeAll } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { ConnectionPanel } from './ConnectionPanel';
import i18n from '../../i18n';

// The real translations, so the tests read the same English as the screen.
beforeAll(() => i18n.changeLanguage('en'));

describe('ConnectionPanel connection check link', () => {
  it('the person presses the link, the check is asked for', () => {
    const onCheckConnection = vi.fn();
    render(<ConnectionPanel onCheckConnection={onCheckConnection} />);

    fireEvent.click(screen.getByTestId('connection-panel-check-connection'));

    expect(onCheckConnection).toHaveBeenCalledTimes(1);
  });

  it('no handler is given, the link is not shown', () => {
    render(<ConnectionPanel />);

    expect(
      screen.queryByTestId('connection-panel-check-connection'),
    ).not.toBeInTheDocument();
  });
});

describe('ConnectionPanel join button', () => {
  const type = (code: string) =>
    fireEvent.change(screen.getByTestId('connection-panel-invite-code'), {
      target: { value: code },
    });

  it('the code is one character short, joining is not offered', () => {
    render(<ConnectionPanel onJoinRoom={vi.fn()} />);

    type('ABC234XY');

    expect(screen.getByTestId('connection-panel-join')).toBeDisabled();
  });

  it('the code is nine characters long, joining is offered', () => {
    render(<ConnectionPanel onJoinRoom={vi.fn()} />);

    type('ABC234XYZ');

    expect(screen.getByTestId('connection-panel-join')).toBeEnabled();
  });
});
