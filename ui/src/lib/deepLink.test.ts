/**
 * Invite link parsing tests
 *
 * This parser has to agree with `parse_invite_url` in
 * `src/network/signaling.rs`. The cases below are deliberately the same ones
 * `test_invite_url_round_trips` uses, so a change to one side that is not
 * mirrored on the other shows up here.
 */

import { describe, it, expect, vi } from 'vitest';

import { parseInviteUrl, readOpenedLink } from './deepLink';

describe('parseInviteUrl', () => {
  it('extracts the code from a well-formed link', () => {
    expect(parseInviteUrl('jamuru://join/ABC234XYZ')).toBe('ABC234XYZ');
  });

  it('upper-cases, because mail and chat clients lower-case links', () => {
    expect(parseInviteUrl('jamuru://join/abc234xyz')).toBe('ABC234XYZ');
  });

  it('tolerates a query string and a trailing slash', () => {
    expect(parseInviteUrl('jamuru://join/ABC234XYZ?from=chat')).toBe('ABC234XYZ');
    expect(parseInviteUrl('jamuru://join/ABC234XYZ/')).toBe('ABC234XYZ');
    expect(parseInviteUrl('  jamuru://join/ABC234XYZ  ')).toBe('ABC234XYZ');
  });

  it.each([
    ['wrong scheme', 'https://example.com/join/ABC234XYZ'],
    ['wrong action', 'jamuru://leave/ABC234XYZ'],
    ['too short', 'jamuru://join/ABC'],
    ['too long', 'jamuru://join/ABC2345'],
    ['excluded confusable characters', 'jamuru://join/ABC01I'],
    ['no code', 'jamuru://join/'],
    ['deeper path', 'jamuru://join/ABC234XYZ/extra'],
    ['empty', ''],
  ])('rejects %s rather than guessing', (_label, url) => {
    expect(parseInviteUrl(url)).toBeNull();
  });

  it('accepts every character of the invite alphabet', () => {
    // The alphabet excludes 0, O, I, 1 and L as confusable, so a code built
    // from it must parse while one containing an excluded character must not.
    expect(parseInviteUrl('jamuru://join/ZYXW98765')).toBe('ZYXW98765');
    expect(parseInviteUrl('jamuru://join/ZYXW9876O')).toBeNull();
  });
});

describe('readOpenedLink', () => {
  it('reads the code of an invite link', () => {
    expect(readOpenedLink(['jamuru://join/ABC234XYZ'])).toEqual({ kind: 'invite', code: 'ABC234XYZ' });
  });

  it('finds nothing when no link is waiting', () => {
    expect(readOpenedLink([])).toBeNull();
  });

  it('ignores a URL that is not an invite link', () => {
    expect(readOpenedLink(['jamuru://something-else'])).toBeNull();
  });

  it('reports a URL with the invite scheme but a malformed code', () => {
    expect(readOpenedLink(['jamuru://join/ABC-123'])).toEqual({ kind: 'invalid' });
  });

  it('logs a malformed invite link, the link itself stays out of the log', () => {
    const warn = vi.spyOn(console, 'warn').mockImplementation(() => {});

    readOpenedLink(['jamuru://join/ABC-123']);

    expect(warn).toHaveBeenCalled();
    expect(warn.mock.calls.flat().join(' ')).not.toContain('ABC-123');
    warn.mockRestore();
  });

  it('opens only the first invite link in a batch', () => {
    expect(readOpenedLink(['jamuru://join/ABC234XYZ', 'jamuru://join/ZYXW98765'])).toEqual({
      kind: 'invite',
      code: 'ABC234XYZ',
    });
  });
});
