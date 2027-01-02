import { describe, it, expect } from 'vitest';
import { render, screen, fireEvent } from '@testing-library/react';
import '@testing-library/jest-dom/vitest';
import { useState } from 'react';

import { VerticalTabs } from './VerticalTabs';

const TABS = [
  { id: 'one', label: 'One' },
  { id: 'two', label: 'Two' },
  { id: 'three', label: 'Three' },
];

function Tabs({ start }: { start: string }) {
  const [selected, setSelected] = useState(start);
  return <VerticalTabs tabs={TABS} selectedId={selected} onSelect={setSelected} />;
}

const tab = (name: string) => screen.getByRole('tab', { name });

describe('the vertical tabs', () => {
  it.each([
    ['ArrowDown', 'one', 'Two'],
    ['ArrowDown', 'three', 'One'],
    ['ArrowUp', 'two', 'One'],
    ['ArrowUp', 'one', 'Three'],
    ['Home', 'three', 'One'],
    ['End', 'one', 'Three'],
  ])('%s is pressed on the tab "%s", "%s" is selected and focused', (key, start, landed) => {
    render(<Tabs start={start} />);

    fireEvent.keyDown(screen.getByRole('tab', { selected: true }), { key });

    expect(tab(landed)).toHaveAttribute('aria-selected', 'true');
    expect(tab(landed)).toHaveFocus();
  });
});
