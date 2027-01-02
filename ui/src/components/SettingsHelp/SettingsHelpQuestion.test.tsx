/**
 * SettingsHelpQuestion: a question that has just appeared does not
 * take Allow, from the very frame it is drawn.
 */

import { describe, it, expect, vi } from "vitest";
import { act, fireEvent, render, screen } from "@testing-library/react";
import { useLayoutEffect } from "react";

import { SettingsHelpQuestion } from "./SettingsHelpQuestion";

/**
 * Reads Allow's state right after the question is drawn and before its own
 * effects run - the frame a click could land in.
 */
function FirstFrame({ open, onSeen }: { open: boolean; onSeen: (held: string | null) => void }) {
  useLayoutEffect(() => {
    onSeen(document.querySelector("[data-testid='settings-help-allow']")?.getAttribute("aria-disabled") ?? null);
  });
  return (
    <SettingsHelpQuestion
      open={open}
      message="Aki wants to help with your audio settings"
      allowLabel="Allow"
      declineLabel="Decline"
      onAllow={() => {}}
      onDecline={() => {}}
    />
  );
}

describe("SettingsHelpQuestion", () => {
  it("a question drawn for the first time holds Allow back from its first frame", () => {
    const seen: (string | null)[] = [];
    render(<FirstFrame open onSeen={(held) => seen.push(held)} />);

    expect(seen[0]).toBe("true");
  });

  it("Allow takes no press until the question has been up for half a second", () => {
    vi.useFakeTimers();
    try {
      const onAllow = vi.fn();
      render(
        <SettingsHelpQuestion open message="Help?" allowLabel="Allow" declineLabel="Decline" onAllow={onAllow} onDecline={() => {}} />
      );

      act(() => vi.advanceTimersByTime(499));
      fireEvent.click(screen.getByTestId("settings-help-allow"));
      expect(onAllow).not.toHaveBeenCalled();
      act(() => vi.advanceTimersByTime(1));
      fireEvent.click(screen.getByTestId("settings-help-allow"));

      expect(onAllow).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("Escape is pressed on the question, it is answered as not now", () => {
    const onAllow = vi.fn();
    const onDecline = vi.fn();
    render(
      <SettingsHelpQuestion open message="Help?" allowLabel="Allow" declineLabel="Decline" onAllow={onAllow} onDecline={onDecline} />
    );

    fireEvent.keyDown(screen.getByTestId("settings-help-question"), { key: "Escape" });

    expect(onDecline).toHaveBeenCalledTimes(1);
    expect(onAllow).not.toHaveBeenCalled();
  });

  it("a click outside the question answers nothing and leaves it up", () => {
    const onAllow = vi.fn();
    const onDecline = vi.fn();
    render(
      <SettingsHelpQuestion open message="Help?" allowLabel="Allow" declineLabel="Decline" onAllow={onAllow} onDecline={onDecline} />
    );

    fireEvent.click(screen.getByTestId("settings-help-question").parentElement!);

    expect(onAllow).not.toHaveBeenCalled();
    expect(onDecline).not.toHaveBeenCalled();
    expect(screen.getByTestId("settings-help-question")).toBeInTheDocument();
  });

  it("a question shown again after it closed holds Allow back from its first frame again", async () => {
    const seen: (string | null)[] = [];
    const onSeen = (held: string | null) => seen.push(held);
    const { rerender } = render(<FirstFrame open onSeen={onSeen} />);
    await new Promise((resolve) => setTimeout(resolve, 600));
    rerender(<FirstFrame open onSeen={onSeen} />);
    expect(seen[seen.length - 1]).toBe("false");

    rerender(<FirstFrame open={false} onSeen={onSeen} />);
    rerender(<FirstFrame open onSeen={onSeen} />);

    expect(seen[seen.length - 1]).toBe("true");
  });
});
