import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';

import i18n from '../../i18n';
import { LeaveDialog } from './LeaveDialog';

function open(pending = false) {
  const onConfirm = vi.fn();
  const onCancel = vi.fn();
  render(<LeaveDialog open pending={pending} onConfirm={onConfirm} onCancel={onCancel} />);
  return { onConfirm, onCancel };
}

const button = (name: string) => screen.getByRole('button', { name });

describe('the leave dialog', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en');
  });

  it('it is open, it is a modal dialog asking about leaving', () => {
    open();

    const dialog = screen.getByRole('dialog', { name: 'Are you sure you want to leave?' });
    expect(dialog).toHaveAttribute('aria-modal', 'true');
  });

  it('Cancel is pressed, leaving is cancelled and not confirmed', () => {
    const { onConfirm, onCancel } = open();

    fireEvent.click(button('Cancel'));

    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it('Escape is pressed, leaving is cancelled and not confirmed', () => {
    const { onConfirm, onCancel } = open();

    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });

    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it('Tab is pressed on the last button, focus goes to the first', () => {
    open();
    button('Cancel').focus();

    fireEvent.keyDown(button('Cancel'), { key: 'Tab' });

    expect(button('Leave')).toHaveFocus();
  });

  it('Shift+Tab is pressed on the first button, focus goes to the last', () => {
    open();
    button('Leave').focus();

    fireEvent.keyDown(button('Leave'), { key: 'Tab', shiftKey: true });

    expect(button('Cancel')).toHaveFocus();
  });

  it('leaving is under way, it says so and cannot be cancelled', () => {
    const { onCancel } = open(true);

    expect(screen.getByRole('dialog')).toHaveTextContent('Leaving...');
    expect(button('Cancel')).toBeDisabled();
    expect(button('Leaving...')).toBeDisabled();
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(onCancel).not.toHaveBeenCalled();
  });
});
