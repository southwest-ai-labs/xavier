import {
	fireEvent,
	render,
	screen,
	waitFor,
	within,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAuthStore } from "../src/auth/AuthProvider";
import { MasterKeyPage } from "../src/auth/MasterKeyPage";
import ConfigModal from "../src/components/ConfigModal";
import { MessagingConfigInner } from "../src/components/MessagingConfigModal";
import {
	loadBuildFeatures,
	resetBuildFeatures,
} from "../src/lib/buildFeatures";
import ProvidersPage from "../src/pages/Settings/Providers";
import SecurityConfigPanel from "../src/pages/Settings/Security";

function jsonResponse(body: unknown, status = 200): Response {
	return new Response(JSON.stringify(body), {
		status,
		headers: { "Content-Type": "application/json" },
	});
}

describe("Settings daemon API wiring & unbacked control pruning", () => {
	const originalFetch = global.fetch;

	beforeEach(() => {
		window.location.hash = "";
		resetBuildFeatures();
		useAuthStore.setState({
			user: { id: "u1", email: "op@xavier.local", role: "admin" } as never,
			token: null,
			accessToken: null,
			refreshToken: null,
			isAuthenticated: true,
			requires2FA: false,
			pendingBackupCodes: null,
		});
	});

	afterEach(() => {
		global.fetch = originalFetch;
		vi.restoreAllMocks();
	});

	describe("MasterKeyPage", () => {
		it("shows unavailable notice instead of fake export/import stubs and preserves Backup Codes & Log Out", async () => {
			const alertSpy = vi.spyOn(window, "alert").mockImplementation(() => {});
			const logoutSpy = vi.fn().mockResolvedValue(undefined);
			useAuthStore.setState({ logout: logoutSpy });

			render(<MasterKeyPage />);

			expect(
				screen.getByTestId("master-key-unavailable-notice"),
			).toBeInTheDocument();
			expect(
				screen.queryByRole("button", { name: /export master key/i }),
			).not.toBeInTheDocument();
			expect(
				screen.queryByRole("button", { name: /import master key/i }),
			).not.toBeInTheDocument();

			fireEvent.click(screen.getByTestId("open-backup-codes-button"));
			expect(window.location.hash).toBe("#/2fa/backup");

			fireEvent.click(screen.getByTestId("logout-button"));
			await waitFor(() => {
				expect(logoutSpy).toHaveBeenCalledTimes(1);
				expect(window.location.hash).toBe("#/login");
			});
			expect(alertSpy).not.toHaveBeenCalled();
		});
	});

	describe("SecurityConfigPanel", () => {
		it("loads, creates, rotates, and revokes API tokens via daemon endpoints and omits mock sections", async () => {
			let tokens = [
				{
					id: "tok-1",
					name: "Desktop Operator",
					partial_hash: "xav_op_9f2a...",
					scopes: ["read", "write"],
					expires_at: null,
					created_at: new Date(Date.now() - 86400000).toISOString(),
					last_used_at: new Date(Date.now() - 240000).toISOString(),
				},
			];

			const calls: Array<{ url: string; method: string; body?: string }> = [];
			global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
				const url = typeof input === "string" ? input : input.toString();
				const method = (init?.method ?? "GET").toUpperCase();
				calls.push({
					url,
					method,
					body: typeof init?.body === "string" ? init.body : undefined,
				});

				if (url.endsWith("/security/tokens") && method === "GET") {
					return jsonResponse({ status: "ok", tokens });
				}
				if (url.endsWith("/security/tokens") && method === "POST") {
					const payload = JSON.parse(String(init?.body ?? "{}"));
					const created = {
						id: "tok-2",
						name: payload.name,
						partial_hash: "xav_ci_4b1c...",
						scopes: payload.scopes,
						expires_at: payload.expires_at ?? null,
						created_at: new Date().toISOString(),
						last_used_at: null,
					};
					tokens = [created, ...tokens];
					return jsonResponse(
						{ status: "ok", token: "xav_plaintext_created_123", metadata: created },
						201,
					);
				}
				if (url.endsWith("/security/tokens/tok-1/rotate") && method === "POST") {
					const rotated = {
						id: "tok-1-rot",
						name: "Desktop Operator",
						partial_hash: "xav_rot_77aa...",
						scopes: ["read", "write"],
						expires_at: null,
						created_at: new Date().toISOString(),
						last_used_at: null,
					};
					tokens = [rotated, ...tokens.filter((t) => t.id !== "tok-1")];
					return jsonResponse(
						{ status: "ok", token: "xav_plaintext_rotated_456", metadata: rotated },
						201,
					);
				}
				if (url.endsWith("/security/tokens/tok-2") && method === "DELETE") {
					tokens = tokens.filter((t) => t.id !== "tok-2");
					return jsonResponse({ status: "ok" });
				}
				return jsonResponse({ status: "ok" });
			}) as typeof fetch;

			const onNavigateProviders = vi.fn();
			const onOpenBackupCodes = vi.fn();

			render(
				<SecurityConfigPanel
					embedded
					token=""
					onNavigateProviders={onNavigateProviders}
					onOpenBackupCodes={onOpenBackupCodes}
				/>,
			);

			// Only 3 daemon-backed tabs
			expect(screen.getByRole("tab", { name: "API Tokens" })).toBeInTheDocument();
			expect(screen.getByRole("tab", { name: "Active Leases" })).toBeInTheDocument();
			expect(screen.getByRole("tab", { name: "Lease History" })).toBeInTheDocument();
			expect(screen.queryByRole("tab", { name: /Provider Keys/i })).not.toBeInTheDocument();
			expect(screen.queryByRole("tab", { name: /Audit Log/i })).not.toBeInTheDocument();
			expect(screen.queryByRole("tab", { name: /Network/i })).not.toBeInTheDocument();
			expect(screen.queryByText(/Failed auth attempt/i)).not.toBeInTheDocument();
			expect(screen.queryByText(/TPM Hardware Encryption/i)).not.toBeInTheDocument();

			// Live token rendered
			expect(await screen.findByText("Desktop Operator")).toBeInTheDocument();
			expect(screen.getByText("xav_op_9f2a...")).toBeInTheDocument();

			// Create token
			fireEvent.click(screen.getByTestId("new-token-button"));
			fireEvent.change(screen.getByLabelText("Label"), {
				target: { value: "CI Runner" },
			});
			fireEvent.click(screen.getByTestId("submit-create-token"));

			expect(await screen.findByTestId("revealed-token-value")).toHaveTextContent(
				"xav_plaintext_created_123",
			);
			expect(screen.getByText("CI Runner")).toBeInTheDocument();

			// Rotate token
			fireEvent.click(screen.getByRole("button", { name: "Rotate Desktop Operator" }));
			expect(await screen.findByTestId("revealed-token-value")).toHaveTextContent(
				"xav_plaintext_rotated_456",
			);
			expect(screen.getByText("xav_rot_77aa...")).toBeInTheDocument();

			// Revoke token
			fireEvent.click(screen.getByRole("button", { name: "Revoke CI Runner" }));
			await waitFor(() => {
				expect(screen.queryByText("CI Runner")).not.toBeInTheDocument();
			});

			// Info notice links
			fireEvent.click(screen.getByRole("button", { name: /Models & Providers/i }));
			expect(onNavigateProviders).toHaveBeenCalledTimes(1);
			fireEvent.click(screen.getByRole("button", { name: /Open Backup Codes/i }));
			expect(onOpenBackupCodes).toHaveBeenCalledTimes(1);

			expect(calls.some((c) => c.url.endsWith("/security/tokens") && c.method === "GET")).toBe(true);
			expect(calls.some((c) => c.url.endsWith("/security/tokens") && c.method === "POST")).toBe(true);
			expect(calls.some((c) => c.url.endsWith("/security/tokens/tok-1/rotate") && c.method === "POST")).toBe(true);
			expect(calls.some((c) => c.url.endsWith("/security/tokens/tok-2") && c.method === "DELETE")).toBe(true);
		});
	});

	describe("ConfigModal General tab", () => {
		it("renders only Server & Network and Topology Stats without unbacked sub-tabs", () => {
			global.fetch = vi.fn(async () => jsonResponse({})) as typeof fetch;

			render(<ConfigModal onClose={vi.fn()} initialTab="config" />);

			expect(
				screen.getByRole("button", { name: /Server & Network/i }),
			).toBeInTheDocument();
			expect(
				screen.getByRole("button", { name: /Topology Stats/i }),
			).toBeInTheDocument();

			expect(
				screen.queryByRole("button", { name: /Workspace Limits/i }),
			).not.toBeInTheDocument();
			expect(
				screen.queryByRole("button", { name: /Memory & Layers/i }),
			).not.toBeInTheDocument();
			expect(
				screen.queryByRole("button", { name: /AI Models & Routing/i }),
			).not.toBeInTheDocument();
			expect(
				screen.queryByRole("button", { name: /Embedding & Cache/i }),
			).not.toBeInTheDocument();
			expect(
				screen.queryByRole("button", { name: /Advanced & Security/i }),
			).not.toBeInTheDocument();
		});
	});

	describe("MessagingConfigInner", () => {
		it("fetches live status from GET /v1/messaging/status and removes Permissions and Advanced tabs", async () => {
			global.fetch = vi.fn(async (input: RequestInfo | URL) => {
				const url = typeof input === "string" ? input : input.toString();
				if (url.endsWith("/build")) {
					return jsonResponse({ features: ["telegram"] });
				}
				if (url.endsWith("/v1/messaging/status")) {
					return jsonResponse({
						telegram: { configured: true, active: true },
						discord: { configured: false, active: false },
						slack: { configured: false, active: false },
						whatsapp: { configured: false, active: false },
						teams: { configured: false, active: false },
					});
				}
				if (url.endsWith("/api/settings/telegram")) {
					return jsonResponse({
						status: "ok",
						data: { enabled: true, bot_token: "123:abc", notification_chat_id: "42" },
					});
				}
				return jsonResponse({ status: "ok", data: {} });
			}) as typeof fetch;

			await loadBuildFeatures();
			render(<MessagingConfigInner initialTab="telegram" />);

			expect(
				await screen.findByTestId("messaging-status-dot-telegram"),
			).toBeInTheDocument();
			expect(
				screen.queryByTestId("messaging-status-dot-discord"),
			).not.toBeInTheDocument();

			expect(screen.queryByRole("button", { name: /Permissions/i })).not.toBeInTheDocument();
			expect(screen.queryByRole("button", { name: /Advanced/i })).not.toBeInTheDocument();
			expect(screen.queryByText(/Mocks — backend pending/i)).not.toBeInTheDocument();
			expect(screen.getByLabelText("Bot Token")).toBeInTheDocument();
		});
	});

	describe("ProvidersPage", () => {
		it("wires provider switch to POST /v1/providers/switch, renders read-only scanned CLI agents, and omits simulated quota fields and HeadlessToggle", async () => {
			const calls: Array<{ url: string; method: string; body?: string }> = [];
			global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
				const url = typeof input === "string" ? input : input.toString();
				const method = (init?.method ?? "GET").toUpperCase();
				calls.push({
					url,
					method,
					body: typeof init?.body === "string" ? init.body : undefined,
				});

				if (url.endsWith("/v1/system/scan")) {
					return jsonResponse({
						ollama: { installed: true, running: true, version: "0.5.0", models: [], url: "http://127.0.0.1:11434" },
						cli_agents: [
							{
								name: "claude",
								installed: true,
								version: "1.2.0",
								logged_in: true,
								config_path: null,
								usage_tier: null,
							},
							{
								name: "codex",
								installed: true,
								version: "0.9.1",
								logged_in: false,
								config_path: null,
								usage_tier: null,
							},
						],
						gpu: { detected: false, vendor: null, model: null, vram_mb: null, driver_version: null, cuda_available: false },
						docker: { installed: false, running: false, version: null, containers: [] },
						env_vars: {},
						system_info: { os: "linux", arch: "x86_64", cpus: 8, memory_mb: 16384, xavier_version: "0.2.30" },
					});
				}
				if (url.endsWith("/v1/providers/quota")) {
					return jsonResponse([
						{
							provider: "anthropic",
							used_hourly: 100,
							used_today: 2500,
							used_weekly: 10000,
							used_monthly: 20000,
							weekly_quota: 1000000,
							cache_hits: 5,
							rate_limited_until: null,
							last_update: new Date().toISOString(),
						},
					]);
				}
				if (url.endsWith("/v1/config/providers")) {
					return jsonResponse({
						providers: [
							{ provider: "anthropic", model: "claude-sonnet-4", api_key: "********" },
						],
					});
				}
				if (url.endsWith("/v1/providers/switch") && method === "POST") {
					const payload = JSON.parse(String(init?.body ?? "{}"));
					return jsonResponse({
						success: true,
						previous: "claude",
						new: payload.provider,
						strategy: "manual",
						timestamp: new Date().toISOString(),
					});
				}
				return jsonResponse({ models: [] });
			}) as typeof fetch;

			render(<ProvidersPage token="" />);

			expect(await screen.findByText("AI Provider Ecosystem")).toBeInTheDocument();

			// Real scanned CLI agents, read-only (no toggle switches, no Login buttons, no hardcoded Swarm Master)
			const cliAgentsList = screen.getByTestId("cli-agents-list");
			expect(within(cliAgentsList).getByText("claude")).toBeInTheDocument();
			expect(within(cliAgentsList).getByText("codex")).toBeInTheDocument();
			expect(screen.queryByText("Swarm Master")).not.toBeInTheDocument();
			expect(within(cliAgentsList).queryByRole("switch")).not.toBeInTheDocument();
			expect(within(cliAgentsList).queryByRole("button", { name: /^Login$/i })).not.toBeInTheDocument();
			expect(screen.queryByText(/Headless Mode/i)).not.toBeInTheDocument();

			// Quota table shows real token counts, no simulated Requests column or hardcoded "2h" reset
			expect(screen.getByText("2.5K / 1000K")).toBeInTheDocument();
			expect(screen.queryByText("2h")).not.toBeInTheDocument();
			expect(screen.queryByText("Requests")).not.toBeInTheDocument();
			expect(screen.queryByText("Reset")).not.toBeInTheDocument();

			// Switching provider calls POST /v1/providers/switch
			fireEvent.click(screen.getByRole("button", { name: /Primary Provider/i }));
			fireEvent.click(screen.getByRole("option", { name: /ollama/i }));

			await waitFor(() => {
				expect(
					calls.some(
						(c) =>
							c.url.endsWith("/v1/providers/switch") &&
							c.method === "POST" &&
							c.body === JSON.stringify({ provider: "ollama" }),
					),
				).toBe(true);
			});
		});
	});
});
