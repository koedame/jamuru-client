import { act, renderHook } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";
import { setBackend, tauriBackend } from "../lib/backend";
import { useSnapshot } from "./useSnapshot";

interface Count {
  revision: number;
}

function fakeBackend() {
  const calls: string[] = [];
  const handlers = new Set<(payload: Count) => void>();
  let arrive = () => {};
  setBackend({
    ...tauriBackend,
    listen: <T>(_event: string, handler: (payload: T) => void) => {
      calls.push("listen");
      return new Promise<() => void>((resolve) => {
        arrive = () => {
          const heard = handler as (payload: Count) => void;
          handlers.add(heard);
          resolve(() => handlers.delete(heard));
        };
      });
    },
  });
  const read = async () => {
    calls.push("read");
    return { revision: 2 };
  };
  return {
    calls,
    handlers,
    read,
    announce: (revision: number) => act(() => handlers.forEach((handler) => handler({ revision }))),
    arrive: () => act(async () => arrive()),
  };
}

afterEach(() => setBackend(tauriBackend));

test("the snapshot is asked for, it is read only once announcements are heard", async () => {
  const backend = fakeBackend();
  const { result } = renderHook(() => useSnapshot("changed", backend.read, "the count"));
  expect(backend.calls).toEqual(["listen"]);

  await backend.arrive();

  expect(backend.calls).toEqual(["listen", "read"]);
  expect(result.current[0]).toEqual({ revision: 2 });
});

test("an older announcement arrives after a newer one, the newer one stays", async () => {
  const backend = fakeBackend();
  const { result } = renderHook(() => useSnapshot("changed", backend.read, "the count"));
  await backend.arrive();

  backend.announce(5);
  backend.announce(4);

  expect(result.current[0]).toEqual({ revision: 5 });
});

test("the screen is left before announcements are heard, nothing is read or kept", async () => {
  const backend = fakeBackend();
  const { unmount } = renderHook(() => useSnapshot("changed", backend.read, "the count"));

  unmount();
  await backend.arrive();

  expect(backend.calls).toEqual(["listen"]);
  expect(backend.handlers.size).toBe(0);
});

test("announcements cannot be heard, the snapshot is still read once", async () => {
  const backend = fakeBackend();
  setBackend({ ...tauriBackend, listen: () => Promise.reject(new Error("no events")) });

  const { result } = renderHook(() => useSnapshot("changed", backend.read, "the count"));
  await act(async () => {});

  expect(backend.calls).toEqual(["read"]);
  expect(result.current[0]).toEqual({ revision: 2 });
});
