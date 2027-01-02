import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';

import i18n from '../../i18n';
import { EntryNameDialog } from './EntryNameDialog';

function open(props: Partial<React.ComponentProps<typeof EntryNameDialog>> = {}) {
  const onConfirm = vi.fn();
  const onCancel = vi.fn();
  render(
    <EntryNameDialog
      open
      initialName="Aki"
      confirmLabel="Join"
      onConfirm={onConfirm}
      onCancel={onCancel}
      {...props}
    />
  );
  return { onConfirm, onCancel };
}

describe('the entry name dialog', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en');
  });

  it('it is open, it asks for the name with the given name in the field', () => {
    open();

    expect(screen.getByRole('dialog', { name: 'Enter your name' })).toBeInTheDocument();
    expect(screen.getByLabelText('Display name')).toHaveValue('Aki');
  });

  it('it is open, the field stops at 32 characters', () => {
    open();

    expect(screen.getByLabelText('Display name')).toHaveAttribute('maxlength', '32');
  });

  it('it is open, it is a modal dialog', () => {
    open();

    expect(screen.getByRole('dialog')).toHaveAttribute('aria-modal', 'true');
  });

  it('Tab is pressed on the last control, focus goes to the first', () => {
    open();
    const last = screen.getByRole('button', { name: 'Cancel' });
    last.focus();

    fireEvent.keyDown(last, { key: 'Tab' });

    expect(screen.getByLabelText('Display name')).toHaveFocus();
  });

  it('Shift+Tab is pressed on the first control, focus goes to the last', () => {
    open();
    const first = screen.getByLabelText('Display name');
    first.focus();

    fireEvent.keyDown(first, { key: 'Tab', shiftKey: true });

    expect(screen.getByRole('button', { name: 'Cancel' })).toHaveFocus();
  });

  it('it is closed, it shows nothing', () => {
    open({ open: false });

    expect(screen.queryByRole('dialog')).not.toBeInTheDocument();
  });

  it('the name is changed and confirmed, the new name is handed on without stopping the check', () => {
    const { onConfirm } = open();

    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: '  Taro ' } });
    fireEvent.click(screen.getByRole('button', { name: 'Join' }));

    expect(onConfirm).toHaveBeenCalledWith('Taro', false);
  });

  it('"use this name from now on" is ticked, confirming says to stop asking', () => {
    const { onConfirm } = open();

    fireEvent.click(screen.getByLabelText('Use this name from now on'));
    fireEvent.click(screen.getByRole('button', { name: 'Join' }));

    expect(onConfirm).toHaveBeenCalledWith('Aki', true);
  });

  it('the name is empty, it cannot be confirmed', () => {
    const { onConfirm } = open({ initialName: '' });

    expect(screen.getByRole('button', { name: 'Join' })).toBeDisabled();
    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: '   ' } });
    expect(screen.getByRole('button', { name: 'Join' })).toBeDisabled();
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it('Enter is pressed in the field, the name is confirmed', () => {
    const { onConfirm } = open();

    const field = screen.getByLabelText<HTMLInputElement>('Display name');
    expect(fireEvent.keyDown(field, { key: 'Enter' })).toBe(true);
    const defaultButton = field.form!.querySelector<HTMLButtonElement>('button[type="submit"]');
    expect(defaultButton).toBe(screen.getByRole('button', { name: 'Join' }));
    fireEvent.click(defaultButton!);

    expect(onConfirm).toHaveBeenCalledWith('Aki', false);
  });

  it('cancel or Escape is chosen, the dialog is cancelled and nothing is confirmed', () => {
    const { onConfirm, onCancel } = open();

    fireEvent.click(screen.getByRole('button', { name: 'Cancel' }));
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });

    expect(onCancel).toHaveBeenCalledTimes(2);
    expect(onConfirm).not.toHaveBeenCalled();
  });

  it('the name is being saved, nothing can be pressed or cancelled', () => {
    const { onCancel } = open({ pending: true });

    expect(screen.getByRole('button', { name: 'Join' })).toBeDisabled();
    expect(screen.getByRole('button', { name: 'Cancel' })).toBeDisabled();
    expect(screen.getByLabelText('Display name')).toBeDisabled();
    expect(screen.getByLabelText('Use this name from now on')).toBeDisabled();
    fireEvent.keyDown(screen.getByRole('dialog'), { key: 'Escape' });
    expect(onCancel).not.toHaveBeenCalled();
  });

  it('the name could not be saved, the reason is shown', () => {
    open({ error: 'Could not save the name' });

    expect(screen.getByRole('alert')).toHaveTextContent('Could not save the name');
  });

  it('it is opened again, the field and the tick start over', () => {
    const onConfirm = vi.fn();
    const props = { initialName: 'Aki', confirmLabel: 'Join', onConfirm, onCancel: vi.fn() };
    const { rerender } = render(<EntryNameDialog open {...props} />);
    fireEvent.change(screen.getByLabelText('Display name'), { target: { value: 'Other' } });
    fireEvent.click(screen.getByLabelText('Use this name from now on'));

    rerender(<EntryNameDialog open={false} {...props} />);
    rerender(<EntryNameDialog open {...props} />);

    expect(screen.getByLabelText('Display name')).toHaveValue('Aki');
    expect(screen.getByLabelText('Use this name from now on')).not.toBeChecked();
  });
});
