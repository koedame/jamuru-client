/**
 * The lining up of voices in the recording and the stream, as the main window
 * has it: what the backend says about it while a session is up, and the
 * changes the card asks for.
 */

import { useCallback, useEffect, useState } from "react";
import {
  alignmentSet,
  alignmentStatus,
  type AlignmentChange,
  type AlignmentStatus,
} from "../../lib/tauri";
import { pollEvery } from "../../lib/polling";

/** How often the delays are read while a session is up */
export const ALIGNMENT_POLL_MS = 1000;

const OFF: AlignmentStatus = {
  on: false,
  reference: "self",
  reference_peer: null,
  extra_ms: 0,
  own_manual_ms: 0,
  own_delay_ms: null,
  latest_ms: null,
  voices: [],
};

export interface RoomAlignment {
  status: AlignmentStatus;
  error: string | null;
  change: (change: AlignmentChange) => void;
}

/** `active`: a session is up (the room is entered) */
export function useRoomAlignment(active: boolean): RoomAlignment {
  const [status, setStatus] = useState<AlignmentStatus>(OFF);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!active) return;
    let alive = true;
    const read = () =>
      alignmentStatus()
        .then((next) => alive && setStatus(next))
        .catch((e) => console.error("Failed to get how the voices are lined up:", e));
    void read();
    const stop = pollEvery(ALIGNMENT_POLL_MS, read);
    return () => {
      alive = false;
      stop();
    };
  }, [active]);

  const change = useCallback((next: AlignmentChange) => {
    setError(null);
    alignmentSet(next)
      .then(setStatus)
      .catch((e) => setError(String(e)));
  }, []);

  return { status, error, change };
}
