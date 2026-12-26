import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";
import { setBackend, tauriBackend } from "../lib/backend";
import { useWindowEvent } from "./useWindowEvents";

function slowBackend() {
  const handlers = new Set<(payload: string) => void>();
  const arrivals: (() => void)[] = [];
  let listened = 0;
  setBackend({
    ...tauriBackend,
    listen: <T>(_event: string, handler: (payload: T) => void) => {
      listened += 1;
      return new Promise<() => void>((resolve) => {
        arrivals.push(() => {
          const heard = handler as (payload: string) => void;
          handlers.add(heard);
          resolve(() => handlers.delete(heard));
        });
      });
    },
  });
  return {
    handlers,
    listened: () => listened,
    emit: (payload: string) => handlers.forEach((handler) => handler(payload)),
    arrive: () => act(async () => arrivals.splice(0).forEach((arrival) => arrival())),
  };
}

afterEach(() => setBackend(tauriBackend));

test("the screen is left before the subscription is in place, nothing stays subscribed", async () => {
  const backend = slowBackend();
  const heard: string[] = [];
  const { unmount } = renderHook(() => useWindowEvent<string>("changed", (p) => heard.push(p)));

  unmount();
  await backend.arrive();
  backend.emit("late");

  expect(backend.handlers.size).toBe(0);
  expect(heard).toEqual([]);
});

test("the handler changes between renders, the event reaches the newest one over the same subscription", async () => {
  const backend = slowBackend();
  const heard: string[] = [];
  const { rerender } = renderHook(
    ({ label }) => useWindowEvent<string>("changed", (p) => heard.push(`${label}:${p}`)),
    { initialProps: { label: "first" } }
  );
  await backend.arrive();

  rerender({ label: "second" });
  await backend.arrive();
  backend.emit("go");

  expect(heard).toEqual(["second:go"]);
  expect(backend.listened()).toBe(1);
});
