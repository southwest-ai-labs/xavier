import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { ApiClient } from "../api/client";
import type { MemoryEntry } from "../types";
import MemoryBrowser from "./MemoryBrowser";

afterEach(() => {
	cleanup();
	vi.restoreAllMocks();
});

const longContent =
	"This is a long memory entry that exceeds two hundred characters so that the Show more toggle button renders as an independent sibling button outside the stretched card trigger button without any nested interactive controls whatsoever in the DOM tree.";

const mockMemories: MemoryEntry[] = [
	{
		id: "mem-long-001",
		kind: "note",
		content: longContent,
		source: "panel-ui",
		priority: "high",
		created_at: "2026-12-20T10:00:00Z",
	},
];

describe("MemoryBrowser", () => {
	it("renders non-nested card trigger and sibling Show more button, and closes detail modal on Escape", async () => {
		vi.spyOn(ApiClient.prototype, "searchMemories").mockResolvedValue(
			mockMemories,
		);

		render(<MemoryBrowser token="test-token" />);

		const cardButton = await screen.findByRole("button", {
			name: /This is a long memory entry/i,
		});
		const showMoreButton = screen.getByRole("button", { name: "Show more" });

		// Card wrapper is a non-interactive <article> with zero nested interactive controls
		const article = cardButton.closest("article");
		expect(article).not.toBeNull();
		expect(
			cardButton.querySelector("button, a, input, select, textarea"),
		).toBeNull();
		expect(cardButton.contains(showMoreButton)).toBe(false);
		expect(article?.contains(showMoreButton)).toBe(true);

		// Toggling Show more does not open MemoryDetailModal
		fireEvent.click(showMoreButton);
		expect(screen.getByRole("button", { name: "Show less" })).toBeTruthy();
		expect(screen.queryByRole("dialog")).toBeNull();

		// Activating the card trigger opens MemoryDetailModal
		cardButton.focus();
		expect(document.activeElement).toBe(cardButton);
		fireEvent.click(cardButton);
		expect(
			screen.getByRole("dialog", { name: "Memory details" }),
		).toBeTruthy();

		// Pressing Escape dismisses MemoryDetailModal
		fireEvent.keyDown(window, { key: "Escape" });
		expect(screen.queryByRole("dialog")).toBeNull();
	});
});
