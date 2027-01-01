let inPollTick = false;

export function isInPollTick(): boolean {
  return inPollTick;
}

export function pollEvery(intervalMs: number, askBeforeAnyAwait: () => unknown): () => void {
  const timer = setInterval(() => {
    inPollTick = true;
    try {
      void askBeforeAnyAwait();
    } finally {
      inPollTick = false;
    }
  }, intervalMs);
  return () => clearInterval(timer);
}
