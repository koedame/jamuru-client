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

describe('ConnectionPanel without a server connection', () => {
  it('there is no connection, creating and joining are off and say why', () => {
    render(
      <ConnectionPanel
        connected={false}
        notConnectedReason="Not connected to the server yet"
        code="ABC234XYZ"
        onCreateRoom={vi.fn()}
        onJoinRoom={vi.fn()}
      />,
    );

    for (const id of ['connection-panel-create-room', 'connection-panel-join']) {
      expect(screen.getByTestId(id)).toBeDisabled();
      expect(screen.getByTestId(id)).toHaveAttribute('title', 'Not connected to the server yet');
    }
  });
});

describe('ConnectionPanel errors', () => {
  it('the server could not be reached, its own words and the address are shown', () => {
    render(
      <ConnectionPanel
        state="error"
        errorKind="server"
        errorMessage="Connection Refused"
        rawErrorMessage="Connect failed: HTTP error: 530"
        serverUrl="wss://signal.example.test"
      />,
    );

    expect(screen.getByTestId('connection-panel-server-error-detail')).toHaveTextContent(
      'Connect failed: HTTP error: 530',
    );
    expect(screen.getByTestId('connection-panel-server-error-url')).toHaveTextContent(
      'wss://signal.example.test',
    );
    expect(screen.getByTestId('connection-panel-invite-code')).not.toHaveAttribute('aria-invalid');
  });

  it('the room could not be entered, the field is marked and tied to the reason', () => {
    render(<ConnectionPanel state="error" errorMessage="Room is Full" />);

    const field = screen.getByTestId('connection-panel-invite-code');
    expect(field).toHaveAttribute('aria-invalid', 'true');
    expect(field).toHaveAccessibleDescription('Room is Full');
    expect(field).toHaveClass('connection-panel__input--error');
    expect(screen.getByTestId('connection-panel-join')).toHaveClass('connection-panel__join-button--error');
  });
});

describe('ConnectionPanel while connecting', () => {
  it('Escape is pressed with focus on Cancel, the connection is cancelled', () => {
    const onCancel = vi.fn();
    render(<ConnectionPanel state="connecting" onCancel={onCancel} />);

    fireEvent.keyDown(screen.getByTestId('connection-panel-cancel'), { key: 'Escape' });

    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('Escape is pressed with nothing focused, the connection is cancelled', () => {
    const onCancel = vi.fn();
    render(<ConnectionPanel state="connecting" onCancel={onCancel} />);

    fireEvent.keyDown(document.body, { key: 'Escape' });

    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it('Escape is pressed in a dialog over it, the connection goes on', () => {
    const onCancel = vi.fn();
    render(
      <>
        <ConnectionPanel state="connecting" onCancel={onCancel} />
        <div role="dialog">
          <button>In the dialog</button>
        </div>
      </>
    );

    fireEvent.keyDown(screen.getByText('In the dialog'), { key: 'Escape' });

    expect(onCancel).not.toHaveBeenCalled();
  });

  it('it stopped connecting, Escape cancels nothing', () => {
    const onCancel = vi.fn();
    const { rerender } = render(<ConnectionPanel state="connecting" onCancel={onCancel} />);
    rerender(<ConnectionPanel state="idle" onCancel={onCancel} />);

    fireEvent.keyDown(document.body, { key: 'Escape' });

    expect(onCancel).not.toHaveBeenCalled();
  });
});

describe('ConnectionPanel invite code field', () => {
  it('lower-case letters are typed, they become upper case', () => {
    render(<ConnectionPanel />);

    fireEvent.change(screen.getByTestId('connection-panel-invite-code'), {
      target: { value: 'abc234xyz' },
    });

    expect(screen.getByTestId('connection-panel-invite-code')).toHaveValue('ABC234XYZ');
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
