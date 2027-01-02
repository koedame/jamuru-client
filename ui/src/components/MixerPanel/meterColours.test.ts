import { describe, it, expect } from 'vitest';

const sheets = import.meta.glob<string>('./{StereoMeter,MasterSection}.css', {
  query: '?raw',
  import: 'default',
  eager: true,
});

const positionOf = (db: number) => ((db + 60) / 60) * 100;

function stopsOf(css: string) {
  return [...css.matchAll(/var\(--color-meter-(low|mid|high)\)\s+(\d+)%/g)].map(([, colour, at]) => ({
    colour,
    at: Number(at),
  }));
}

function colourAt(css: string, db: number) {
  const stops = stopsOf(css);
  const position = positionOf(db);
  const [below] = stops.filter((stop) => stop.at <= position).reverse();
  const above = stops.find((stop) => stop.at >= position);
  return below?.colour === above?.colour ? below?.colour : `${below?.colour} to ${above?.colour}`;
}

describe.each(Object.entries(sheets))('the colours of the meter in %s', (_file, css) => {
  it.each([
    [-60, 'low'],
    [-14, 'low'],
    [-10, 'mid'],
    [-6, 'mid'],
    [-5, 'mid'],
    [-1, 'high'],
    [0, 'high'],
  ])('at %d dB it is %s', (db, colour) => {
    expect(colourAt(css, db)).toBe(colour);
  });

  it.each([
    [-12, 'low to mid'],
    [-3, 'mid to high'],
  ])('at %d dB it turns from %s', (db, turn) => {
    expect(colourAt(css, db)).toBe(turn);
  });
});
