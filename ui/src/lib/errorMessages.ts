import type { TFunction } from "i18next";
import type { RefusalCode } from "./tauri";

/**
 * Error message conversion utility
 *
 * Converts technical error messages from the backend to user-friendly
 * messages using i18n keys. This provides a consistent error display
 * experience across the application.
 */

/**
 * Error category types matching the i18n error structure
 */
export type ErrorCategory =
  | "connection.clockSkew"
  | "connection.timeout"
  | "connection.refused"
  | "connection.lost"
  | "audio.device"
  | "audio.permission"
  | "room.full"
  | "room.password"
  | "room.notFound"
  | "room.replaced"
  | "invite.invalidLink"
  | "update.installing"
  | "update.required"
  | "server.invalidMessage"
  | "server.busy"
  | "server.rateLimited"
  | "generic";

/**
 * Parsed error result
 */
export interface ParsedError {
  /** Error category for styling/handling */
  category: ErrorCategory;
  /** Original error message from the backend */
  originalMessage: string;
  /** i18n key for the error title */
  titleKey: string;
  /** i18n key for the error message */
  messageKey: string;
}

/**
 * How the backend words a refusal caused by the computer's clock (the
 * `ClockSkew` network error): the size of the gap, in seconds, is read back out
 * of it.
 */
const CLOCK_SKEW_PATTERN = /clock is (?:ahead of|behind) the server's by (\d+) seconds/i;

/**
 * Error pattern matchers
 *
 * Each pattern is a tuple of [regex, category]
 */
const ERROR_PATTERNS: Array<[RegExp, ErrorCategory]> = [
  // Connection errors
  [CLOCK_SKEW_PATTERN, "connection.clockSkew"],
  [/connection\s*refused/i, "connection.refused"],
  [/timed?\s*out/i, "connection.timeout"],
  [/timeout/i, "connection.timeout"],
  [/connection\s*(reset|lost)/i, "connection.lost"],
  [/network\s*(is\s*)?(unreachable|down)/i, "connection.lost"],
  [/disconnected/i, "connection.lost"],

  [/update is being installed/i, "update.installing"],

  // Room errors
  [/invalid\s*(invite\s*)?code/i, "room.notFound"],

  // Audio errors
  [/(audio|microphone|speaker)\s*device\s*not\s*found/i, "audio.device"],
  [/device\s*(is\s*)?busy/i, "audio.device"],
  [/(permission\s*denied|no\s*permission)/i, "audio.permission"],
  [/access\s*denied/i, "audio.permission"],
];

/**
 * Get the error category for a technical error message
 *
 * @param errorMessage Technical error message from the backend
 * @returns Error category for i18n lookup
 */
export function getErrorCategory(errorMessage: string): ErrorCategory {
  if (!errorMessage) {
    return "generic";
  }

  for (const [pattern, category] of ERROR_PATTERNS) {
    if (pattern.test(errorMessage)) {
      return category;
    }
  }

  return "generic";
}

/**
 * How far off the computer's clock is, in seconds, when the message says the
 * server refused the connection because of it; otherwise null.
 */
export function getClockSkewSeconds(errorMessage: string): number | null {
  const match = CLOCK_SKEW_PATTERN.exec(errorMessage);
  return match ? Number(match[1]) : null;
}

/**
 * A gap in the clock as a person reads it: "6 minutes" / "6分", in the
 * largest unit that is at least 1.5 of itself.
 */
export function formatClockGap(seconds: number, language?: string): string {
  const units: Array<[number, string]> = [
    [86400, "day"],
    [3600, "hour"],
    [60, "minute"],
  ];
  const [size, unit] = units.find(([size]) => seconds >= size * 1.5) ?? [1, "second"];
  const gap = new Intl.NumberFormat(language, {
    style: "unit",
    unit,
    unitDisplay: "long",
    maximumFractionDigits: 0,
  }).format(Math.round(seconds / size));
  // Japanese has no space between the number and its unit ("6 分" -> "6分").
  return language?.startsWith("ja") ? gap.replace(/\s+/g, "") : gap;
}

/**
 * Parse a technical error message into a user-friendly structure
 *
 * @param errorMessage Technical error message from the backend
 * @returns Parsed error with i18n keys
 */
export function parseErrorMessage(errorMessage: string): ParsedError {
  const category = getErrorCategory(errorMessage);

  return {
    category,
    originalMessage: errorMessage,
    titleKey: `error.${category}.title`,
    messageKey: `error.${category}.message`,
  };
}

/**
 * Format error message for display
 *
 * This is a convenience function that returns the i18n keys
 * and can be used with the useTranslation hook.
 *
 * @param errorMessage Technical error message
 * @param t i18n translation function
 * @param language Language the size of a clock gap is written in
 * @returns Object with title and message for display
 */
export function formatErrorForDisplay(
  errorMessage: string,
  t: TFunction,
  language?: string
): { title: string; message: string } {
  const parsed = parseErrorMessage(errorMessage);
  const clockSkew = getClockSkewSeconds(errorMessage);

  return {
    title: t(parsed.titleKey),
    message:
      clockSkew === null
        ? t(parsed.messageKey)
        : t(parsed.messageKey, { amount: formatClockGap(clockSkew, language) }),
  };
}

export function formatCategoryForDisplay(
  category: ErrorCategory,
  t: TFunction
): { title: string; message: string } {
  return {
    title: t(`error.${category}.title`),
    message: t(`error.${category}.message`),
  };
}

const REFUSAL_CATEGORIES: Record<Exclude<RefusalCode, "unknown">, ErrorCategory> = {
  room_not_found: "room.notFound",
  invalid_password: "room.password",
  room_full: "room.full",
  server_busy: "server.busy",
  rate_limited: "server.rateLimited",
  update_required: "update.required",
  invalid_message: "server.invalidMessage",
  replaced: "room.replaced",
};

export function formatRefusalForDisplay(
  code: RefusalCode,
  serverMessage: string,
  t: TFunction
): { title: string; message: string } {
  if (code === "unknown") {
    return {
      title: t("error.generic.title"),
      message: t("error.generic.serverReply", { reply: serverMessage }),
    };
  }
  return formatCategoryForDisplay(REFUSAL_CATEGORIES[code], t);
}
