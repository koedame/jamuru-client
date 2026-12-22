/**
 * The card that lines up the voices of the recording and the stream, and the
 * hook that reads and changes it.
 */

import { describe, it, expect, beforeEach, vi } from "vitest";
import { act, render, screen, fireEvent } from "@testing-library/react";

import i18n from "../../i18n";
import en from "../../../locales/en.json";
import ja from "../../../locales/ja.json";
import type { AlignmentStatus } from "../../lib/tauri";
import { AlignmentPanel, referenceValue, type AlignmentPanelProps } from "./AlignmentPanel";
import { ALIGNMENT_POLL_MS, useRoomAlignment } from "./useRoomAlignment";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

function status(more: Partial<AlignmentStatus> = {}): AlignmentStatus {
  return {
    on: false,
    reference: "self",
    reference_peer: null,
    extra_ms: 0,
    own_manual_ms: 0,
    own_delay_ms: null,
    latest_ms: null,
    voices: [],
    ...more,
  };
}

const PEOPLE = [
  { id: "me", name: "Mio" },
  { id: "a", name: "Aki" },
  { id: "b", name: "Ben" },
];

function panel(more: Partial<AlignmentPanelProps> = {}) {
  const props: AlignmentPanelProps = {
    status: status(),
    participants: PEOPLE,
    ownId: "me",
    onChange: vi.fn(),
    ...more,
  };
  render(<AlignmentPanel {...props} />);
  return props;
}

beforeEach(async () => {
  invoke.mockReset();
  await i18n.changeLanguage("en");
});

describe("the card that lines up the voices", () => {
  it("lining up is off, the card shows the switch alone and turning it on asks for it", () => {
    const props = panel();
    expect(screen.queryByTestId("alignment-reference")).toBeNull();
    fireEvent.click(screen.getByTestId("alignment-on"));
    expect(props.onChange).toHaveBeenCalledWith({ on: true });
  });

  it("lining up is off, the card still says that the line delays are told to the room", () => {
    panel();
    expect(screen.getByTestId("alignment-sharing").textContent).toContain("Even when this is off");
  });

  it("lining up is on, the card says the same about the line delays that are told to the room", () => {
    panel({ status: status({ on: true }) });
    expect(screen.getByTestId("alignment-sharing")).toBeTruthy();
  });

  it("the card is shown in Japanese, it says that the numbers are told also when it is off", async () => {
    await i18n.changeLanguage("ja");
    panel();
    expect(screen.getByTestId("alignment-sharing").textContent).toContain("オフのときも");
  });

  it("lining up is on, the choice of whose beat offers me, the others and no one but not me twice", () => {
    panel({ status: status({ on: true }) });
    const options = Array.from(screen.getByTestId("alignment-reference").querySelectorAll("option")).map(
      (o) => [o.getAttribute("value"), o.textContent]
    );
    expect(options).toEqual([
      ["self", "Me"],
      ["peer:a", "Aki"],
      ["peer:b", "Ben"],
      ["nobody", "No one (nothing is held back)"],
    ]);
  });

  it("someone is chosen, their beat is asked for by their id", () => {
    const props = panel({ status: status({ on: true }) });
    fireEvent.change(screen.getByTestId("alignment-reference"), { target: { value: "peer:b" } });
    expect(props.onChange).toHaveBeenCalledWith({ reference: { kind: "peer", peer: "b" } });
  });

  it("no one is chosen, the others are only held back and it is asked for so", () => {
    const props = panel({ status: status({ on: true }) });
    fireEvent.change(screen.getByTestId("alignment-reference"), { target: { value: "nobody" } });
    expect(props.onChange).toHaveBeenCalledWith({ reference: { kind: "nobody" } });
  });

  it("the extra hold back is typed, it is asked for in ms", () => {
    const props = panel({ status: status({ on: true }) });
    fireEvent.change(screen.getByTestId("alignment-extra"), { target: { value: "40" } });
    expect(props.onChange).toHaveBeenCalledWith({ extra_ms: 40 });
  });

  it("the own voice is held back, the card says by how long", () => {
    panel({ status: status({ on: true, own_delay_ms: 41.6 }) });
    expect(screen.getByTestId("alignment-own-delay").textContent).toBe("Your own voice is held back by 42 ms");
  });

  it("the change was refused, the card says why", () => {
    panel({ error: "600 ms is not between 0 and 500" });
    expect(screen.getByTestId("alignment-error").textContent).toContain("600 ms");
  });

  it("the reference is a participant, the value of the choice carries their id", () => {
    expect(referenceValue({ reference: "peer", reference_peer: "a" })).toBe("peer:a");
    expect(referenceValue({ reference: "nobody", reference_peer: null })).toBe("nobody");
  });
});

describe("the texts of the card", () => {
  it("every text of the card is in both languages", () => {
    for (const key of Object.keys(en.alignment)) {
      expect((ja.alignment as Record<string, string>)[key], key).toBeTruthy();
    }
    expect(Object.keys(ja.alignment).sort()).toEqual(Object.keys(en.alignment).sort());
  });
});

describe("reading and changing how the voices are lined up", () => {
  function Probe({ active }: { active: boolean }) {
    const alignment = useRoomAlignment(active);
    return (
      <>
        <span data-testid="on">{String(alignment.status.on)}</span>
        <span data-testid="error">{alignment.error ?? ""}</span>
        <button onClick={() => alignment.change({ on: true })}>turn on</button>
      </>
    );
  }

  it("a session is up, the status is read now and again after each interval", async () => {
    vi.useFakeTimers();
    try {
      invoke.mockResolvedValue(status());
      render(<Probe active />);
      await act(async () => {});
      const first = invoke.mock.calls.length;
      expect(invoke).toHaveBeenCalledWith("alignment_status", undefined, undefined);
      await act(async () => {
        await vi.advanceTimersByTimeAsync(ALIGNMENT_POLL_MS);
      });
      expect(invoke.mock.calls.length).toBeGreaterThan(first);
    } finally {
      vi.useRealTimers();
    }
  });

  it("no session is up, nothing is read", async () => {
    render(<Probe active={false} />);
    await act(async () => {});
    expect(invoke).not.toHaveBeenCalled();
  });

  it("the switch is turned on, the change is sent and what comes back is shown", async () => {
    invoke.mockImplementation((name: string) =>
      Promise.resolve(name === "alignment_set" ? status({ on: true }) : status())
    );
    render(<Probe active />);
    await act(async () => {});
    fireEvent.click(screen.getByText("turn on"));
    await act(async () => {});
    expect(invoke).toHaveBeenCalledWith("alignment_set", { change: { on: true } }, undefined);
    expect(screen.getByTestId("on").textContent).toBe("true");
  });

  it("the change is refused, the reason is kept", async () => {
    invoke.mockImplementation((name: string) =>
      name === "alignment_set" ? Promise.reject("refused") : Promise.resolve(status())
    );
    render(<Probe active />);
    await act(async () => {});
    fireEvent.click(screen.getByText("turn on"));
    await act(async () => {});
    expect(screen.getByTestId("error").textContent).toBe("refused");
  });
});
