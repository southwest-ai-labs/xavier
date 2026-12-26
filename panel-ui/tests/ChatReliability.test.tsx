import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import App from "../src/App";
import { bindTokenOrigin, getEffectiveApiOrigin } from "../src/api/client";
import { useAuthStore } from "../src/auth/AuthProvider";
import ChatHistory from "../src/components/ChatHistory";
import type { PanelMessage, ThreadSummary } from "../src/types";

vi.mock("../src/components/ParticleBackground", () => ({
	default: () => <div data-testid="particle-bg" />,
}));

vi.mock("../src/components/TopStatusBar", () => ({
	default: () => <div data-testid="top-status-bar" />,
}));

vi.mock("../src/auth/AuthProvider", () => ({
	useAuthStore: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
	invoke: vi.fn(),
}));

describe("ChatHistory auto-scroll and manual scroll respect", () => {
	test("scrolls to bottom on new messages, pauses when user scrolls up, and jumps to latest on click", () => {
		const initialMessages: PanelMessage[] = [
			{
				id: "m1",
				role: "user",
				plain_text: "Hello",
				created_at: new Date().toISOString(),
			},
		];

		const { rerender } = render(
			<ChatHistory messages={initialMessages} streamingMessageId={null} />,
		);

		const container = screen.getByTestId("chat-scroll-container");
		Object.defineProperty(container, "scrollHeight", {
			value: 1000,
			configurable: true,
		});
		Object.defineProperty(container, "clientHeight", {
			value: 400,
			configurable: true,
		});

		// Appending a new message scrolls to bottom while pinned
		const twoMessages: PanelMessage[] = [
			...initialMessages,
			{
				id: "m2",
				role: "assistant",
				plain_text: "Hi there",
				created_at: new Date().toISOString(),
			},
		];
		rerender(<ChatHistory messages={twoMessages} streamingMessageId={null} />);
		expect(container.scrollTop).toBe(1000);

		// Simulate user scrolling up manually to read earlier turns
		container.scrollTop = 120;
		fireEvent.scroll(container);

		const jumpBtn = screen.getByTestId("jump-to-latest-btn");
		expect(jumpBtn).toBeInTheDocument();

		// New message arrives while scrolled up: scroll position must be preserved
		Object.defineProperty(container, "scrollHeight", {
			value: 1400,
			configurable: true,
		});
		const threeMessages: PanelMessage[] = [
			...twoMessages,
			{
				id: "m3",
				role: "assistant",
				plain_text: "Another reply",
				created_at: new Date().toISOString(),
			},
		];
		rerender(
			<ChatHistory messages={threeMessages} streamingMessageId="m3" />,
		);
		expect(container.scrollTop).toBe(120);

		// Clicking Jump to latest scrolls to bottom and hides the button
		fireEvent.click(jumpBtn);
		expect(container.scrollTop).toBe(1400);
		expect(screen.queryByTestId("jump-to-latest-btn")).not.toBeInTheDocument();
	});
});

describe("App chat reliability, empty state, threads, and alert routing", () => {
	const originalWindowTauri = (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;

	beforeEach(() => {
		vi.clearAllMocks();
		localStorage.clear();
		localStorage.setItem("xavier_onboarding_completed", "true");
		localStorage.setItem("xavier_security_onboarding_completed", "true");
		bindTokenOrigin("mock-token", getEffectiveApiOrigin());
		(useAuthStore as unknown as ReturnType<typeof vi.fn>).mockReturnValue({
			token: "mock-token",
			user: { id: "1", name: "Test User" },
			isAuthenticated: true,
			isVerifyingSession: false,
			requires2FA: false,
		});
		delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
	});

	afterEach(() => {
		vi.restoreAllMocks();
		if (originalWindowTauri !== undefined) {
			(window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ =
				originalWindowTauri;
		} else {
			delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
		}
	});

	test("renders empty state with starter prompts that submit on click", async () => {
		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			if (urlStr.includes("/health")) {
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(JSON.stringify({ providers: [{ provider: "openai" }] }), {
					status: 200,
				});
			}
			if (urlStr.includes("/panel/api/threads") && init?.method === "POST") {
				return new Response(
					JSON.stringify({
						id: "t-new",
						title: "Summarize workspace architecture",
						created_at: new Date().toISOString(),
						updated_at: new Date().toISOString(),
						last_preview: "",
						message_count: 0,
					}),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads")) {
				return new Response(JSON.stringify([]), { status: 200 });
			}
			if (urlStr.includes("/panel/api/chat")) {
				return new Response(
					JSON.stringify({
						thread: {
							id: "t-new",
							title: "Summarize workspace architecture",
							created_at: new Date().toISOString(),
							updated_at: new Date().toISOString(),
							last_preview: "Here is the summary",
							message_count: 2,
						},
						messages: [
							{
								id: "u1",
								role: "user",
								plain_text: "Summarize workspace architecture",
								created_at: new Date().toISOString(),
							},
							{
								id: "a1",
								role: "assistant",
								plain_text: "Here is the summary",
								created_at: new Date().toISOString(),
							},
						],
					}),
					{ status: 200 },
				);
			}
			return new Response(JSON.stringify([]), { status: 200 });
		});

		render(<App />);

		expect(
			await screen.findByText("Start a session with Xavier"),
		).toBeInTheDocument();
		const chips = screen.getAllByTestId("starter-prompt-chip");
		expect(chips).toHaveLength(3);

		fireEvent.click(chips[0]);

		await waitFor(() => {
			expect(screen.queryByTestId("chat-empty-state")).not.toBeInTheDocument();
		});
		expect(
			screen.getAllByTestId("user-plain-text")[0],
		).toHaveTextContent("Summarize workspace architecture");
		expect(screen.getByTestId("thread-switcher-btn")).toHaveTextContent(
			"Summarize workspace architecture",
		);
	});

	test("lists threads, switches threads, and creates a new thread from the header popover", async () => {
		const threads: ThreadSummary[] = [
			{
				id: "t1",
				title: "API Latency Audit",
				created_at: new Date().toISOString(),
				updated_at: new Date().toISOString(),
				last_preview: "Checked latency",
				message_count: 1,
			},
			{
				id: "t2",
				title: "VRAM Tuning",
				created_at: new Date().toISOString(),
				updated_at: new Date().toISOString(),
				last_preview: "Adjusted batch size",
				message_count: 1,
			},
		];

		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			if (urlStr.includes("/health")) {
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(JSON.stringify({ providers: [{ provider: "openai" }] }), {
					status: 200,
				});
			}
			if (urlStr.endsWith("/panel/api/threads/t1")) {
				return new Response(
					JSON.stringify({
						thread: threads[0],
						messages: [
							{
								id: "m-t1",
								role: "user",
								plain_text: "Audit API latency",
								created_at: new Date().toISOString(),
							},
						],
					}),
					{ status: 200 },
				);
			}
			if (urlStr.endsWith("/panel/api/threads/t2")) {
				return new Response(
					JSON.stringify({
						thread: threads[1],
						messages: [
							{
								id: "m-t2",
								role: "user",
								plain_text: "Tune VRAM allocation",
								created_at: new Date().toISOString(),
							},
						],
					}),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads") && init?.method === "POST") {
				return new Response(
					JSON.stringify({
						id: "t3",
						title: "New Session",
						created_at: new Date().toISOString(),
						updated_at: new Date().toISOString(),
						last_preview: "",
						message_count: 0,
					}),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads")) {
				return new Response(JSON.stringify(threads), { status: 200 });
			}
			return new Response(JSON.stringify([]), { status: 200 });
		});

		render(<App />);

		expect(await screen.findByText("Audit API latency")).toBeInTheDocument();

		const switcherBtn = screen.getByTestId("thread-switcher-btn");
		expect(switcherBtn).toHaveTextContent("API Latency Audit");

		// Open dropdown and switch to second thread
		fireEvent.click(switcherBtn);
		const menu = screen.getByTestId("thread-switcher-menu");
		expect(menu).toBeInTheDocument();

		fireEvent.click(screen.getByRole("menuitemradio", { name: "VRAM Tuning" }));
		expect(await screen.findByText("Tune VRAM allocation")).toBeInTheDocument();
		expect(switcherBtn).toHaveTextContent("VRAM Tuning");

		// Open dropdown and create a new thread
		fireEvent.click(switcherBtn);
		fireEvent.click(screen.getByTestId("new-thread-btn"));

		expect(await screen.findByTestId("chat-empty-state")).toBeInTheDocument();
		expect(switcherBtn).toHaveTextContent("New Session");
	});

	test("marks browser health failure offline with SystemAlertBanner Retry and clears on recovery", async () => {
		let healthy = false;
		vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
			const urlStr = String(url);
			if (urlStr.includes("/health")) {
				if (!healthy) {
					return new Response("Service Unavailable", { status: 503 });
				}
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(JSON.stringify({ providers: [{ provider: "openai" }] }), {
					status: 200,
				});
			}
			if (urlStr.includes("/panel/api/threads")) {
				return new Response(JSON.stringify([]), { status: 200 });
			}
			return new Response(JSON.stringify([]), { status: 200 });
		});

		render(<App />);

		// Offline banner appears with Retry, and ErrorToast is NOT opened
		const banner = await screen.findByTestId("system-alert-banner");
		expect(banner).toHaveTextContent("Daemon offline");
		expect(screen.queryByTestId("error-toast-container")).not.toBeInTheDocument();

		// Retry recovers when daemon is back
		healthy = true;
		fireEvent.click(screen.getByTestId("system-alert-retry-btn"));

		await waitFor(() => {
			expect(screen.queryByTestId("system-alert-banner")).not.toBeInTheDocument();
		});
	});

	test("routes transient chat errors exclusively to ErrorToast without opening SystemAlertBanner", async () => {
		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			if (urlStr.includes("/health")) {
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(JSON.stringify({ providers: [{ provider: "openai" }] }), {
					status: 200,
				});
			}
			if (urlStr.includes("/panel/api/threads") && init?.method === "POST") {
				return new Response(
					JSON.stringify({
						id: "t1",
						title: "Hello",
						created_at: new Date().toISOString(),
						updated_at: new Date().toISOString(),
						last_preview: "",
						message_count: 0,
					}),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads")) {
				return new Response(JSON.stringify([]), { status: 200 });
			}
			if (urlStr.includes("/panel/api/chat")) {
				return new Response("Upstream timeout", { status: 502 });
			}
			return new Response(JSON.stringify([]), { status: 200 });
		});

		render(<App />);

		const input = await screen.findByTestId("command-input");
		fireEvent.change(input, { target: { value: "Hello" } });
		fireEvent.keyDown(input, { key: "Enter", code: "Enter" });

		const toast = await screen.findByTestId("error-toast-container");
		expect(toast).toHaveTextContent("Upstream timeout");
		expect(screen.queryByTestId("system-alert-banner")).not.toBeInTheDocument();
	});
});
