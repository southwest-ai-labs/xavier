import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../src/App";
import { bindTokenOrigin, getEffectiveApiOrigin } from "../src/api/client";
import { useAuthStore } from "../src/auth/AuthProvider";
import InputArea from "../src/components/InputArea";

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

describe("Multiline InputArea composer behavior", () => {
	it("uses a textarea, allows Shift+Enter without submitting, and submits multiline text on Enter", () => {
		const onSendMessage = vi.fn();
		render(<InputArea onSendMessage={onSendMessage} onOpenConfig={vi.fn()} />);

		const textarea = screen.getByTestId("command-input");
		expect(textarea.tagName).toBe("TEXTAREA");

		// Shift+Enter should NOT submit
		fireEvent.change(textarea, { target: { value: "line 1" } });
		fireEvent.keyDown(textarea, { key: "Enter", shiftKey: true });
		expect(onSendMessage).not.toHaveBeenCalled();

		// Multiline pasted content preserved and submitted on Enter
		fireEvent.change(textarea, {
			target: { value: "fn main() {\n    println!(\"hi\");\n}" },
		});
		fireEvent.keyDown(textarea, { key: "Enter", shiftKey: false });
		expect(onSendMessage).toHaveBeenCalledWith(
			"fn main() {\n    println!(\"hi\");\n}",
		);
	});

	it("renders a Stop button while loading and calls onStop on click", () => {
		const onStop = vi.fn();
		render(
			<InputArea
				onSendMessage={vi.fn()}
				onOpenConfig={vi.fn()}
				onStop={onStop}
				isLoading
			/>,
		);

		const stopBtn = screen.getByTestId("stop-request-btn");
		expect(stopBtn).toBeEnabled();
		fireEvent.click(stopBtn);
		expect(onStop).toHaveBeenCalledTimes(1);
	});
});

describe("App composer error recovery, Retry/Dismiss, and AbortController cancellation", () => {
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
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("preserves draft on POST /panel/api/chat failure, shows Retry/Dismiss, and retries without duplicating the failed bubble", async () => {
		let chatAttempts = 0;

		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			if (urlStr.includes("/health")) {
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(
					JSON.stringify({ providers: [{ provider: "openai" }] }),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads") && init?.method === "POST") {
				return new Response(
					JSON.stringify({
						id: "t-retry",
						title: "Retry test",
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
				chatAttempts += 1;
				if (chatAttempts === 1) {
					return new Response("connection reset", { status: 502 });
				}
				return new Response(
					JSON.stringify({
						thread: {
							id: "t-retry",
							title: "Retry test",
							created_at: new Date().toISOString(),
							updated_at: new Date().toISOString(),
							last_preview: "Recovered!",
							message_count: 2,
						},
						messages: [
							{
								id: "u-server-1",
								role: "user",
								plain_text: "Line 1\nLine 2",
								created_at: new Date().toISOString(),
							},
							{
								id: "a-server-1",
								role: "assistant",
								plain_text: "Recovered!",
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

		const textarea = (await screen.findByTestId(
			"command-input",
		)) as HTMLTextAreaElement;
		fireEvent.change(textarea, { target: { value: "Line 1\nLine 2" } });
		fireEvent.keyDown(textarea, { key: "Enter" });

		// Failed message bar appears and draft is preserved in composer
		expect(await screen.findByTestId("failed-message-bar")).toHaveTextContent(
			"connection reset",
		);
		expect(textarea.value).toBe("Line 1\nLine 2");
		expect(screen.getAllByTestId("user-card")).toHaveLength(1);

		// Click Retry: resends without duplicating the failed bubble and clears draft on success
		fireEvent.click(screen.getByTestId("retry-message-btn"));

		expect(await screen.findByText("Recovered!")).toBeInTheDocument();
		expect(screen.queryByTestId("failed-message-bar")).not.toBeInTheDocument();
		expect(screen.getAllByTestId("user-card")).toHaveLength(1);
		await waitFor(() => {
			expect(textarea.value).toBe("");
		});
	});

	it("cancels an in-flight chat request when clicking Stop", async () => {
		let capturedSignal: AbortSignal | undefined;

		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			if (urlStr.includes("/health")) {
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(
					JSON.stringify({ providers: [{ provider: "openai" }] }),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads") && init?.method === "POST") {
				return new Response(
					JSON.stringify({
						id: "t-abort",
						title: "Abort test",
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
				capturedSignal = init?.signal ?? undefined;
				return new Promise<Response>((_resolve, reject) => {
					init?.signal?.addEventListener("abort", () => {
						reject(new DOMException("Aborted", "AbortError"));
					});
				});
			}
			return new Response(JSON.stringify([]), { status: 200 });
		});

		render(<App />);

		const textarea = (await screen.findByTestId(
			"command-input",
		)) as HTMLTextAreaElement;
		fireEvent.change(textarea, { target: { value: "Long running prompt" } });
		fireEvent.keyDown(textarea, { key: "Enter" });

		const stopBtn = await screen.findByTestId("stop-request-btn");
		fireEvent.click(stopBtn);

		await waitFor(() => {
			expect(capturedSignal?.aborted).toBe(true);
		});

		// Draft remains intact after cancellation
		expect(textarea.value).toBe("Long running prompt");
	});
});
