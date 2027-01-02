import { describe, it, expect, vi } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";

import { ChatInput } from "./ChatInput";

function typeAndPress(keys: { metaKey?: boolean; ctrlKey?: boolean; shiftKey?: boolean }) {
  const onSend = vi.fn();
  render(<ChatInput onSend={onSend} />);
  const input = screen.getByTestId("chat-input") as HTMLTextAreaElement;
  fireEvent.change(input, { target: { value: "こんにちは" } });
  const leftToTheField = fireEvent.keyDown(input, { key: "Enter", ...keys });
  return { onSend, input, leftToTheField };
}

describe("ChatInput keys", () => {
  it.each([
    ["Cmd+Enter", { metaKey: true }],
    ["Ctrl+Enter", { ctrlKey: true }],
  ])("%s を押したとき、改行を入れずに送ること", async (_, keys) => {
    const { onSend, input, leftToTheField } = typeAndPress(keys);

    expect(onSend).toHaveBeenCalledWith("こんにちは");
    expect(leftToTheField).toBe(false);
    await waitFor(() => expect(input.value).toBe(""));
  });

  it.each([
    ["Enter", {}],
    ["Shift+Enter", { shiftKey: true }],
  ])("%s を押したとき、送らずに改行の操作を入力欄に任せること", (_, keys) => {
    const { onSend, leftToTheField } = typeAndPress(keys);

    expect(onSend).not.toHaveBeenCalled();
    expect(leftToTheField).toBe(true);
  });
});
