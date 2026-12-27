import { fireEvent, render, screen } from "@testing-library/react";
import React from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiClient } from "../src/api/client";
import MemoryBrowser from "../src/components/MemoryBrowser";
import type { MemoryEntry } from "../src/types";

const LONG_MEMORY: MemoryEntry = {
  id: "mem-12345678",
  content:
    "This is a deliberately long memory entry designed to exceed the two hundred character threshold so that MemoryCard renders the nested Show more button inside the interactive card container for keyboard testing.",
  kind: "note",
  priority: "normal",
  source: "test",
  created_at: "2026-01-01T00:00:00Z",
};

describe("MemoryBrowser card keyboard handling", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("ignores Enter and Space bubbling from the inner Show more button so it expands text instead of opening the card", async () => {
    vi.spyOn(ApiClient.prototype, "searchMemories").mockResolvedValue([LONG_MEMORY]);

    render(<MemoryBrowser token="test-token" />);

    const showMoreButton = await screen.findByRole("button", { name: "Show more" });

    const enterNotPrevented = fireEvent.keyDown(showMoreButton, { key: "Enter" });
    expect(enterNotPrevented).toBe(true);
    expect(screen.queryByRole("button", { name: "Edit Note" })).toBeNull();

    // Native button activation triggers click only when keydown was not defaultPrevented
    if (enterNotPrevented) {
      fireEvent.click(showMoreButton);
    }
    expect(screen.getByRole("button", { name: "Show less" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Edit Note" })).toBeNull();

    const showLessButton = screen.getByRole("button", { name: "Show less" });
    const spaceNotPrevented = fireEvent.keyDown(showLessButton, { key: " " });
    expect(spaceNotPrevented).toBe(true);
    expect(screen.queryByRole("button", { name: "Edit Note" })).toBeNull();
  });

  it("opens the memory detail modal when pressing Enter directly on the card", async () => {
    vi.spyOn(ApiClient.prototype, "searchMemories").mockResolvedValue([LONG_MEMORY]);

    render(<MemoryBrowser token="test-token" />);

    const showMoreButton = await screen.findByRole("button", { name: "Show more" });
    const card = showMoreButton.closest('[role="button"]');
    expect(card).not.toBeNull();

    const enterNotPrevented = fireEvent.keyDown(card as HTMLElement, { key: "Enter" });
    expect(enterNotPrevented).toBe(false);
    expect(screen.getByRole("button", { name: "Edit Note" })).toBeDefined();
  });
});
