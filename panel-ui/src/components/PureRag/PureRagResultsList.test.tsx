import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { PureRagResultsList } from "./PureRagResultsList";
import type { PureRagItem } from "./types";

afterEach(() => {
	cleanup();
});

const sampleItems: PureRagItem[] = [
	{
		id: "rag-1",
		title: "Vector Search Architecture",
		path: "docs/architecture/vector-search.md",
		modality: "text",
		content: "Hybrid BM25 and sqlite-vec retrieval pipeline.",
		excerpt: "Hybrid BM25 and sqlite-vec retrieval pipeline.",
		score: 0.942,
		similarityPercent: 94.2,
		kind: "doc",
		workspaceId: "ws-core",
	},
	{
		id: "rag-2",
		title: "Memory Store Impl",
		path: "src/memory/store.rs",
		modality: "code",
		content: "SQLite connection pool and cosine similarity query.",
		excerpt: "SQLite connection pool and cosine similarity query.",
		score: 0.815,
		similarityPercent: 81.5,
		kind: "code",
		workspaceId: "ws-core",
	},
];

describe("PureRagResultsList", () => {
	it("renders each result as a native button with aria-pressed state", () => {
		const onSelectItem = vi.fn();
		render(
			<PureRagResultsList
				items={sampleItems}
				selectedItem={sampleItems[0]}
				onSelectItem={onSelectItem}
				query="vector"
			/>,
		);

		const buttons = screen.getAllByTestId("purerag-result-item");
		expect(buttons).toHaveLength(2);

		for (const button of buttons) {
			expect(button.tagName).toBe("BUTTON");
			expect(button.getAttribute("type")).toBe("button");
			expect(button.tabIndex).toBe(0);
		}

		expect(buttons[0].getAttribute("aria-pressed")).toBe("true");
		expect(buttons[1].getAttribute("aria-pressed")).toBe("false");
	});

	it("selects an item when focused and activated", () => {
		const onSelectItem = vi.fn();
		render(
			<PureRagResultsList
				items={sampleItems}
				selectedItem={null}
				onSelectItem={onSelectItem}
				query=""
			/>,
		);

		const secondResult = screen.getAllByTestId("purerag-result-item")[1];
		secondResult.focus();
		expect(document.activeElement).toBe(secondResult);

		fireEvent.click(secondResult);
		expect(onSelectItem).toHaveBeenCalledTimes(1);
		expect(onSelectItem).toHaveBeenCalledWith(sampleItems[1]);
	});
});
