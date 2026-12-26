import { useCallback, useEffect, useState } from "react";
import { listenEvent } from "../lib/backend";

interface Numbered {
  revision: number;
}

export function useNewest<T extends Numbered>() {
  const [newest, setNewest] = useState<T | null>(null);
  const show = useCallback((next: T) => {
    setNewest((shown) => (shown && shown.revision > next.revision ? shown : next));
  }, []);
  return [newest, show, setNewest] as const;
}

export function useSnapshot<T extends Numbered>(event: string, read: () => Promise<T>, what: string) {
  const [snapshot, show, setSnapshot] = useNewest<T>();

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | undefined;
    listenEvent<T>(event, show)
      .then((stop) => {
        if (cancelled) stop();
        else unlisten = stop;
      })
      .catch((e) => console.error(`Failed to follow ${what}:`, e))
      .then(() => (cancelled ? undefined : read().then(show)))
      .catch((e) => console.error(`Failed to read ${what}:`, e));
    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [event, read, show, what]);

  return [snapshot, show, setSnapshot] as const;
}
