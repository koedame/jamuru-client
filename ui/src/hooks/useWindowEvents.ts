/**
 * Hook for listening to Tauri window events
 *
 * Provides unified access to events from the Rust backend.
 */

import { useEffect, useRef } from "react";
import { listenEvent } from "../lib/backend";

type UnlistenFn = () => void;

/**
 * Hook to listen for any window event
 *
 * @param eventName The event name to listen for
 * @param handler Event handler callback
 *
 * @example
 * ```tsx
 * function MyComponent() {
 *   useWindowEvent<{ volume: number }>("mixer:volume-changed", (payload) => {
 *     console.log("Volume changed to:", payload.volume);
 *   });
 * }
 * ```
 */
export function useWindowEvent<T = unknown>(
  eventName: string,
  handler: (payload: T) => void
) {
  const latest = useRef(handler);
  latest.current = handler;

  useEffect(() => {
    let cancelled = false;
    let unlisten: UnlistenFn | null = null;

    listenEvent<T>(eventName, (payload) => latest.current(payload)).then((stop) => {
      if (cancelled) {
        stop();
        return;
      }
      unlisten = stop;
    });

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [eventName]);
}
