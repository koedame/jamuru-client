import { describe, it, expect, vi, beforeEach } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';

import i18n from '../../i18n';
import { ConsentScreen } from './ConsentScreen';

const TEXT = '# 利用規約\n\n## 第 1 条（本サービスでできること）\n\n1. 音声をやり取りします。';

describe('the consent screen', () => {
  beforeEach(async () => {
    await i18n.changeLanguage('en');
  });

  it('it is shown, the terms and the line saying other people can see the IP address are on screen', () => {
    render(<ConsentScreen text={TEXT} onAccept={() => {}} />);

    expect(screen.getByText('第 1 条（本サービスでできること）')).toBeInTheDocument();
    expect(screen.getByTestId('consent-ip-notice')).toHaveTextContent(
      'the other people in the room can see your IP address'
    );
  });

  it('neither box is checked, the button cannot be pressed', () => {
    render(<ConsentScreen text={TEXT} onAccept={() => {}} />);

    expect(screen.getByTestId('consent-start')).toBeDisabled();
  });

  it('only one of the two boxes is checked, the button cannot be pressed', () => {
    const onAccept = vi.fn();
    render(<ConsentScreen text={TEXT} onAccept={onAccept} />);

    fireEvent.click(screen.getByTestId('consent-agree'));
    expect(screen.getByTestId('consent-start')).toBeDisabled();
    fireEvent.click(screen.getByTestId('consent-agree'));
    fireEvent.click(screen.getByTestId('consent-adult'));
    expect(screen.getByTestId('consent-start')).toBeDisabled();
    fireEvent.click(screen.getByTestId('consent-start'));

    expect(onAccept).not.toHaveBeenCalled();
  });

  it('both boxes are checked, the button agrees once', () => {
    const onAccept = vi.fn();
    render(<ConsentScreen text={TEXT} onAccept={onAccept} />);

    fireEvent.click(screen.getByTestId('consent-agree'));
    fireEvent.click(screen.getByTestId('consent-adult'));
    fireEvent.click(screen.getByTestId('consent-start'));

    expect(onAccept).toHaveBeenCalledTimes(1);
  });

  it('the agreement is being saved, the button cannot be pressed again', () => {
    render(<ConsentScreen text={TEXT} onAccept={() => {}} accepting />);
    fireEvent.click(screen.getByTestId('consent-agree'));
    fireEvent.click(screen.getByTestId('consent-adult'));

    expect(screen.getByTestId('consent-start')).toBeDisabled();
  });

  it('the screen is shown in Japanese, the notice and the labels are in Japanese', async () => {
    await i18n.changeLanguage('ja');
    render(<ConsentScreen text={TEXT} onAccept={() => {}} />);

    expect(screen.getByTestId('consent-ip-notice')).toHaveTextContent('IP アドレスが見えます');
    expect(screen.getByText('同意して始める')).toBeInTheDocument();
  });

  it('the screen is shown in English, a line says the terms are in Japanese only and for users in Japan', () => {
    render(<ConsentScreen text={TEXT} onAccept={() => {}} />);

    expect(screen.getByTestId('consent-japanese-only-notice')).toHaveTextContent(
      'available in Japanese only'
    );
    expect(screen.getByTestId('consent-japanese-only-notice')).toHaveTextContent('users in Japan');
  });

  it('the screen is shown in English, the line about Japanese-only terms comes above the terms', () => {
    render(<ConsentScreen text={TEXT} onAccept={() => {}} />);

    const terms = screen.getByText('第 1 条（本サービスでできること）');

    expect(screen.getByTestId('consent-japanese-only-notice').compareDocumentPosition(terms)).toBe(
      Node.DOCUMENT_POSITION_FOLLOWING
    );
  });

  it('the screen is shown in Japanese, the line about Japanese-only terms is not shown', async () => {
    await i18n.changeLanguage('ja');
    render(<ConsentScreen text={TEXT} onAccept={() => {}} />);

    expect(screen.queryByTestId('consent-japanese-only-notice')).not.toBeInTheDocument();
  });
});
