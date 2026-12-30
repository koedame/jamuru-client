/**
 * Invite link parsing
 *
 * The backend keeps the link the OS hands over (`src-tauri/src/links.rs`) and
 * gives it to the screen once (`inviteLinkTake`).
 *
 * Parsing mirrors `parse_invite_url` in `src/network/signaling.rs`: same scheme,
 * same action, same alphabet and lengths (`./inviteCode`). Both reject rather
 * than guess, so a malformed link fails here with a clear cause instead of
 * reaching the server as "room not found".
 */

import { isValidInviteCode } from './inviteCode';

const INVITE_URL_PREFIX = 'jamuru://join/';

/**
 * Extract the invite code from an invite URL, or null if it is not one.
 *
 * Upper-cases first, so a link that was lower-cased in transit still works.
 * Tolerates a trailing slash and a query string, but not a deeper path.
 */
export function parseInviteUrl(url: string): string | null {
  const trimmed = url.trim();
  if (!trimmed.startsWith(INVITE_URL_PREFIX)) {
    return null;
  }

  const rest = trimmed.slice(INVITE_URL_PREFIX.length);
  const code = rest.split(/[?#]/)[0].replace(/\/+$/, '');
  if (code.includes('/')) {
    return null;
  }

  const upper = code.toUpperCase();
  return isValidInviteCode(upper) ? upper : null;
}

/** What an opened link asks for: the room of `code`, or nothing that can be followed. */
export type OpenedLink = { kind: 'invite'; code: string } | { kind: 'invalid' };

/**
 * The invite link among `urls`, or null if there is none. One link opens one
 * room: only the first is read. The link stays out of the log, malformed or
 * not: it lets whoever reads the file join the room.
 */
export function readOpenedLink(urls: string[]): OpenedLink | null {
  for (const url of urls) {
    const code = parseInviteUrl(url);
    if (code) {
      console.info('Received an invite link');
      return { kind: 'invite', code };
    }
    if (url.trim().startsWith(INVITE_URL_PREFIX)) {
      console.warn('Ignoring an invite link with a malformed code');
      return { kind: 'invalid' };
    }
    console.warn('Ignoring a URL that is not an invite link');
  }
  return null;
}
