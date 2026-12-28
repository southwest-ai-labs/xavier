import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../src/App";
import { bindTokenOrigin, getEffectiveApiOrigin } from "../src/api/client";
import { useAuthStore } from "../src/auth/AuthProvider";
import type { ThreadSummary } from "../src/types";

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

describe("Workspace-scoped threads and ChatThreadSwitcher delete flow", () => {
	beforeEach(() => {
		vi.clearAllMocks();
		localStorage.clear();
		localStorage.setItem("xavier_onboarding_completed", "true");
		localStorage.setItem("xavier_security_onboarding_completed", "true");
		localStorage.setItem("xavier_active_workspace", "ws-alpha");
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

	it("sends X-Workspace-Id on thread list and detail requests and clears messages on xavier:workspace-changed", async () => {
		const workspaceHeadersSeen: Array<{ url: string; workspace: string | null }> =
			[];

		const alphaThreads: ThreadSummary[] = [
			{
				id: "t-alpha-1",
				title: "Alpha Thread",
				created_at: new Date(Date.now() - 120_000).toISOString(),
				updated_at: new Date(Date.now() - 120_000).toISOString(),
				last_preview: "Alpha msg",
				message_count: 6,
			},
		];

		const betaThreads: ThreadSummary[] = [
			{
				id: "t-beta-1",
				title: "Beta Thread",
				created_at: new Date(Date.now() - 3_600_000).toISOString(),
				updated_at: new Date(Date.now() - 3_600_000).toISOString(),
				last_preview: "Beta msg",
				message_count: 4,
			},
		];

		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			const headers = init?.headers as Record<string, string> | undefined;
			const ws = headers?.["X-Workspace-Id"] ?? null;

			if (urlStr.includes("/panel/api/threads")) {
				workspaceHeadersSeen.push({ url: urlStr, workspace: ws });
			}

			if (urlStr.includes("/health")) {
				return new Response(JSON.stringify({ status: "ok" }), { status: 200 });
			}
			if (urlStr.includes("/v1/config/providers")) {
				return new Response(
					JSON.stringify({ providers: [{ provider: "openai" }] }),
					{ status: 200 },
				);
			}
			if (urlStr.endsWith("/panel/api/threads/t-alpha-1")) {
				return new Response(
					JSON.stringify({
						thread: alphaThreads[0],
						messages: [
							{
								id: "m-alpha",
								role: "user",
								plain_text: "Alpha workspace prompt",
								created_at: new Date().toISOString(),
							},
						],
					}),
					{ status: 200 },
				);
			}
			if (urlStr.endsWith("/panel/api/threads/t-beta-1")) {
				return new Response(
					JSON.stringify({
						thread: betaThreads[0],
						messages: [
							{
								id: "m-beta",
								role: "user",
								plain_text: "Beta workspace prompt",
								created_at: new Date().toISOString(),
							},
						],
					}),
					{ status: 200 },
				);
			}
			if (urlStr.includes("/panel/api/threads")) {
				return new Response(
					JSON.stringify(ws === "ws-beta" ? betaThreads : alphaThreads),
					{ status: 200 },
				);
			}
			return new Response(JSON.stringify([]), { status: 200 });
		});

		render(<App />);

		expect(
			await screen.findByText("Alpha workspace prompt"),
		).toBeInTheDocument();

		// Both list and detail sent X-Workspace-Id: ws-alpha
		expect(
			workspaceHeadersSeen.some(
				(e) => e.url.endsWith("/panel/api/threads") && e.workspace === "ws-alpha",
			),
		).toBe(true);
		expect(
			workspaceHeadersSeen.some(
				(e) =>
					e.url.endsWith("/panel/api/threads/t-alpha-1") &&
					e.workspace === "ws-alpha",
			),
		).toBe(true);

		// Switch workspace and dispatch xavier:workspace-changed
		localStorage.setItem("xavier_active_workspace", "ws-beta");
		fireEvent(window, new CustomEvent("xavier:workspace-changed"));

		// Previous message cleared and new workspace thread loaded
		await waitFor(() => {
			expect(
				screen.queryByText("Alpha workspace prompt"),
			).not.toBeInTheDocument();
		});
		expect(
			await screen.findByText("Beta workspace prompt"),
		).toBeInTheDocument();

		expect(
			workspaceHeadersSeen.some(
				(e) => e.url.endsWith("/panel/api/threads") && e.workspace === "ws-beta",
			),
		).toBe(true);
		expect(
			workspaceHeadersSeen.some(
				(e) =>
					e.url.endsWith("/panel/api/threads/t-beta-1") &&
					e.workspace === "ws-beta",
			),
		).toBe(true);
	});

	it("displays relative timestamps & message counts and deletes a thread with inline confirmation", async () => {
		const deletedUrls: string[] = [];
		const threads: ThreadSummary[] = [
			{
				id: "t-del-1",
				title: "Auth middleware refactor",
				created_at: new Date(Date.now() - 120_000).toISOString(),
				updated_at: new Date(Date.now() - 120_000).toISOString(),
				last_preview: "Zero copy",
				message_count: 6,
			},
			{
				id: "t-del-2",
				title: "PureRAG chunking audit",
				created_at: new Date(Date.now() - 3_600_000).toISOString(),
				updated_at: new Date(Date.now() - 3_600_000).toISOString(),
				last_preview: "Chunking",
				message_count: 4,
			},
		];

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
			if (init?.method === "DELETE" && urlStr.includes("/panel/api/threads/")) {
				deletedUrls.push(urlStr);
				return new Response(null, { status: 204 });
			}
			if (urlStr.endsWith("/panel/api/threads/t-del-1")) {
				return new Response(
					JSON.stringify({
						thread: threads[0],
						messages: [
							{
								id: "m-1",
								role: "user",
								plain_text: "Active thread message",
								created_at: new Date().toISOString(),
							},
						],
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

		expect(await screen.findByText("Active thread message")).toBeInTheDocument();

		// Open thread switcher
		fireEvent.click(screen.getByTestId("thread-switcher-btn"));

		// Verify timestamps and message counts
		expect(screen.getByTestId("thread-meta-t-del-1")).toHaveTextContent(
			"2m ago · 6 msgs",
		);
		expect(screen.getByTestId("thread-meta-t-del-2")).toHaveTextContent(
			"1h ago · 4 msgs",
		);

		// Click delete on selected thread -> shows inline Delete? confirmation
		fireEvent.click(screen.getByTestId("delete-thread-t-del-1"));
		const confirmBtn = screen.getByTestId("confirm-delete-thread-t-del-1");
		expect(confirmBtn).toHaveTextContent("Delete?");

		// Confirm delete -> sends DELETE /panel/api/threads/t-del-1, removes from menu, clears active view
		fireEvent.click(confirmBtn);

		await waitFor(() => {
			expect(deletedUrls).toContain("/panel/api/threads/t-del-1");
		});
		await waitFor(() => {
			expect(
				screen.queryByTestId("thread-item-t-del-1"),
			).not.toBeInTheDocument();
		});
		expect(
			await screen.findByTestId("chat-empty-state"),
		).toBeInTheDocument();
	});
});
