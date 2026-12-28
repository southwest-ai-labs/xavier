import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import ChatHistory from "../src/components/ChatHistory";
import { RenderSurface } from "../src/components/OpenUi/RenderSurface";
import type { PanelMessage } from "../src/types";
import type { OpenUiNode } from "../src/utils/openuiParser";

describe("ChatHistory Markdown rendering, code copy, actions, and immediate display", () => {
	const writeTextMock = vi.fn().mockResolvedValue(undefined);

	beforeEach(() => {
		writeTextMock.mockClear();
		Object.defineProperty(navigator, "clipboard", {
			value: { writeText: writeTextMock },
			writable: true,
			configurable: true,
		});
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("renders headings, GFM tables, lists, links, inline code, and syntax-highlighted fenced code blocks immediately", async () => {
		const markdownReply = [
			"## Zero-Copy Bearer Extraction",
			"",
			"Use `FromRequestParts` and review [Axum docs](https://docs.rs/axum):",
			"",
			"- Borrow headers directly",
			"- Avoid cloning extensions",
			"",
			"| Extractor | Clones Body |",
			"| --- | --- |",
			"| FromRequestParts | No |",
			"",
			"```rust",
			"pub fn verify(token: &str) -> bool {",
			"    !token.is_empty()",
			"}",
			"```",
		].join("\n");

		const messages: PanelMessage[] = [
			{
				id: "a-md-1",
				role: "assistant",
				plain_text: markdownReply,
				created_at: new Date().toISOString(),
			},
		];

		render(<ChatHistory messages={messages} streamingMessageId={null} />);

		// Heading, list, inline code, link, and GFM table render immediately (no timer)
		expect(
			screen.getByRole("heading", { name: "Zero-Copy Bearer Extraction" }),
		).toBeInTheDocument();
		expect(screen.getByText("Borrow headers directly")).toBeInTheDocument();
		const link = screen.getByRole("link", { name: "Axum docs" });
		expect(link).toHaveAttribute("href", "https://docs.rs/axum");
		expect(link).toHaveAttribute("rel", "noopener noreferrer");

		// GFM table
		expect(screen.getByRole("table")).toBeInTheDocument();
		expect(screen.getByText("Clones Body")).toBeInTheDocument();
		expect(screen.getByText("No")).toBeInTheDocument();

		// Fenced code block header + syntax-highlighted code + Copy button
		expect(screen.getByTestId("code-block-language")).toHaveTextContent("rust");
		const codeBlock = screen.getByTestId("markdown-code-block");
		expect(codeBlock.querySelector("code.hljs")).toBeInTheDocument();

		const copyCodeBtn = screen.getByTestId("copy-code-btn");
		fireEvent.click(copyCodeBtn);
		await waitFor(() => {
			expect(writeTextMock).toHaveBeenCalledWith(
				"pub fn verify(token: &str) -> bool {\n    !token.is_empty()\n}",
			);
		});
		expect(copyCodeBtn).toHaveTextContent("Copied");
	});

	it("renders raw HTML/script tags safely as inert text without executing scripts", () => {
		const messages: PanelMessage[] = [
			{
				id: "a-xss-1",
				role: "assistant",
				plain_text: 'Safe reply\n\n<script>window.__xss = true;</script><img src=x onerror="window.__xss=true" />',
				created_at: new Date().toISOString(),
			},
		];

		const { container } = render(
			<ChatHistory messages={messages} streamingMessageId={null} />,
		);

		expect(container.querySelector("script")).toBeNull();
		expect(container.querySelector("img")).toBeNull();
		expect(
			(window as unknown as Record<string, unknown>).__xss,
		).toBeUndefined();
	});

	it("renders Markdown images as plain external links instead of <img> elements", () => {
		const messages: PanelMessage[] = [
			{
				id: "a-md-img",
				role: "assistant",
				plain_text: [
					"See ![Architecture diagram](https://example.com/arch.png)",
					"",
					"Fallback: ![](https://example.com/pixel.gif)",
				].join("\n"),
				created_at: new Date().toISOString(),
			},
		];

		const { container } = render(
			<ChatHistory messages={messages} streamingMessageId={null} />,
		);

		expect(container.querySelector("img")).toBeNull();

		const altLink = screen.getByRole("link", { name: "Architecture diagram" });
		expect(altLink).toHaveAttribute("href", "https://example.com/arch.png");
		expect(altLink).toHaveAttribute("target", "_blank");
		expect(altLink).toHaveAttribute("rel", "noopener noreferrer");

		const urlFallbackLink = screen.getByRole("link", {
			name: "https://example.com/pixel.gif",
		});
		expect(urlFallbackLink).toHaveAttribute(
			"href",
			"https://example.com/pixel.gif",
		);
		expect(urlFallbackLink).toHaveAttribute("target", "_blank");
		expect(urlFallbackLink).toHaveAttribute("rel", "noopener noreferrer");
	});

	it("exposes Copy and Regenerate actions on assistant message cards", async () => {
		const onRegenerate = vi.fn();
		const messages: PanelMessage[] = [
			{
				id: "u-1",
				role: "user",
				plain_text: "Explain WAL mode",
				created_at: new Date().toISOString(),
			},
			{
				id: "a-1",
				role: "assistant",
				plain_text: "WAL allows concurrent readers and a single writer.",
				created_at: new Date().toISOString(),
			},
		];

		render(
			<ChatHistory
				messages={messages}
				streamingMessageId={null}
				onRegenerate={onRegenerate}
			/>,
		);

		const copyBtn = screen.getByTestId("copy-message-btn");
		fireEvent.click(copyBtn);
		await waitFor(() => {
			expect(writeTextMock).toHaveBeenCalledWith(
				"WAL allows concurrent readers and a single writer.",
			);
		});

		const regenBtn = screen.getByTestId("regenerate-message-btn");
		fireEvent.click(regenBtn);
		expect(onRegenerate).toHaveBeenCalledWith("a-1");
	});

	it("preserves line breaks in user message bubbles with whitespace-pre-wrap", () => {
		const messages: PanelMessage[] = [
			{
				id: "u-multiline",
				role: "user",
				plain_text: "Line 1\nLine 2\n  indented",
				created_at: new Date().toISOString(),
			},
		];

		render(<ChatHistory messages={messages} streamingMessageId={null} />);

		const userBubble = screen.getByTestId("user-plain-text");
		expect(userBubble.className).toContain("whitespace-pre-wrap");
		expect(userBubble.textContent).toBe("Line 1\nLine 2\n  indented");
	});

	it("renders full text immediately without waiting on a 20ms typewriter timer", () => {
		const onComplete = vi.fn();
		const longReply = "A".repeat(200);
		const messages: PanelMessage[] = [
			{
				id: "a-instant",
				role: "assistant",
				plain_text: longReply,
				created_at: new Date().toISOString(),
			},
		];

		render(
			<ChatHistory
				messages={messages}
				streamingMessageId="a-instant"
				onStreamingComplete={onComplete}
			/>,
		);

		expect(screen.getByText(longReply)).toBeInTheDocument();
		expect(onComplete).toHaveBeenCalledWith("a-instant");
	});

	it("renders Markdown inside OpenUI RenderSurface TextContent and text nodes", () => {
		const nodes: OpenUiNode[] = [
			{
				id: "tc-md",
				type: "TextContent",
				content: "### Diagnostics\n\nUse `PRAGMA journal_mode=WAL;`.",
			},
			{
				id: "t-md",
				type: "text",
				content: "**Status**: healthy",
			},
		];

		render(<RenderSurface nodes={nodes} />);

		expect(
			screen.getByRole("heading", { name: "Diagnostics" }),
		).toBeInTheDocument();
		expect(screen.getByText("PRAGMA journal_mode=WAL;")).toBeInTheDocument();
		expect(screen.getByText("Status").tagName).toBe("STRONG");
	});
});
