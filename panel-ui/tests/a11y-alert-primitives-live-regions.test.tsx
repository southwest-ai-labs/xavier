import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { authClient } from "../src/api/authClient";
import { ApiClient } from "../src/api/client";
import { useAuthStore } from "../src/auth/AuthProvider";
import { LoginPage } from "../src/auth/LoginPage";
import { RecoveryPage } from "../src/auth/RecoveryPage";
import { RegisterPage } from "../src/auth/RegisterPage";
import { TwoFactorSetup } from "../src/auth/TwoFactorSetup";
import AgentsView from "../src/components/AgentsView";
import { Brain2VramDashboard } from "../src/components/Brain2/Brain2VramDashboard";
import CloudSyncCard from "../src/components/CloudSyncCard";
import DataCommonsConfigUI from "../src/components/DataCommonsConfigUI";
import MemoryBrowser from "../src/components/MemoryBrowser";
import { DaoGovernancePanel } from "../src/components/Mesh/DaoGovernancePanel";
import MeshTopologyGraph from "../src/components/Mesh/MeshTopologyGraph";
import VoiceCallModal from "../src/components/Mesh/VoiceCallModal";
import MeshConfig from "../src/components/MeshConfig";
import NotificationsDropdown from "../src/components/NotificationsDropdown";
import { OfflineModelManager } from "../src/components/OfflineModelManager";
import { OllamaModelManager } from "../src/components/OllamaModelManager";
import { SecurityReminderBanner } from "../src/components/Onboarding/SecurityReminderBanner";
import { TwoFactorInput } from "../src/components/TwoFactorInput";
import UsageMetricsPanel from "../src/components/UsageMetricsPanel";
import { ErrorToast } from "../src/components/ui/ErrorToast";
import { FormError } from "../src/components/ui/FormError";
import { InlineAlert } from "../src/components/ui/InlineAlert";
import { BacklogTab } from "../src/maloca/components/BacklogTab";
import { GovernanceTab } from "../src/maloca/components/GovernanceTab";
import { IntrospectionTab } from "../src/maloca/components/IntrospectionTab";
import { MarketplaceView } from "../src/maloca/components/MarketplaceView";
import { OverviewTab } from "../src/maloca/components/OverviewTab";
import { RegistryTab } from "../src/maloca/components/RegistryTab";
import { RoadmapTab } from "../src/maloca/components/RoadmapTab";
import { SupportTab } from "../src/maloca/components/SupportTab";
import LeaseHistoryPage from "../src/pages/Settings/LeaseHistoryPage";
import LeasesPage from "../src/pages/Settings/LeasesPage";

vi.mock("../src/components/ParticleBackground", () => ({
	default: () => <div data-testid="particle-bg-mock" />,
}));

describe("Shared alert primitives (InlineAlert & FormError)", () => {
	it("renders InlineAlert variant='error' with role='alert' and assertive live semantics", () => {
		render(<InlineAlert variant="error" message="Sync failed" />);
		const alert = screen.getByRole("alert");
		expect(alert).toHaveTextContent("Sync failed");
		expect(alert).toHaveAttribute("aria-live", "assertive");
		expect(alert).toHaveAttribute("aria-atomic", "true");
	});

	it("renders InlineAlert variant='status' with role='status' and polite live semantics", () => {
		render(<InlineAlert variant="status" message="Magic link sent" />);
		const status = screen.getByRole("status");
		expect(status).toHaveTextContent("Magic link sent");
		expect(status).toHaveAttribute("aria-live", "polite");
		expect(status).toHaveAttribute("aria-atomic", "true");
	});

	it("supports persistent live-region mode when message is empty and announces when populated", () => {
		const { rerender } = render(
			<InlineAlert variant="error" message={null} persistent data-testid="persistent-alert" />,
		);
		const emptyAlert = screen.getByTestId("persistent-alert");
		expect(emptyAlert).toHaveAttribute("role", "alert");
		expect(emptyAlert).toHaveAttribute("aria-live", "assertive");
		expect(emptyAlert).toHaveClass("sr-only");
		expect(emptyAlert).toBeEmptyDOMElement();

		rerender(
			<InlineAlert variant="error" message="Request timed out" persistent data-testid="persistent-alert" />,
		);
		const populated = screen.getByTestId("persistent-alert");
		expect(populated).toHaveTextContent("Request timed out");
		expect(populated).not.toHaveClass("sr-only");
	});

	it("omits non-persistent InlineAlert from DOM when empty", () => {
		const { container } = render(<InlineAlert variant="error" message={null} />);
		expect(container).toBeEmptyDOMElement();
	});

	it("renders FormError with stable id and role='alert'", () => {
		render(<FormError id="email-error" message="Email is invalid" />);
		const alert = screen.getByRole("alert");
		expect(alert).toHaveAttribute("id", "email-error");
		expect(alert).toHaveTextContent("Email is invalid");
	});
});

describe("ErrorToast persistent dual-politeness live regions", () => {
	it("keeps both assertive and polite live regions mounted when zero toasts are active", () => {
		render(<ErrorToast />);
		const assertiveRegion = screen.getByTestId("error-toast-assertive-region");
		const politeRegion = screen.getByTestId("error-toast-polite-region");

		expect(assertiveRegion).toBeInTheDocument();
		expect(assertiveRegion).toHaveAttribute("role", "alert");
		expect(assertiveRegion).toHaveAttribute("aria-live", "assertive");

		expect(politeRegion).toBeInTheDocument();
		expect(politeRegion).toHaveAttribute("role", "status");
		expect(politeRegion).toHaveAttribute("aria-live", "polite");
		expect(screen.queryByTestId("error-toast-container")).not.toBeInTheDocument();
	});

	it("routes error/rate-limit to assertive region and success/info to polite region with contextual dismiss labels", () => {
		render(
			<ErrorToast
				structuredToasts={[
					{ id: "e1", message: "Server 500", type: "error" },
					{ id: "r1", message: "Too many requests", type: "rate-limit", cooldownSeconds: 10 },
					{ id: "s1", message: "Settings saved", type: "success" },
					{ id: "i1", message: "Syncing in background", type: "info" },
				]}
			/>,
		);

		const assertiveRegion = screen.getByTestId("error-toast-assertive-region");
		const politeRegion = screen.getByTestId("error-toast-polite-region");

		expect(within(assertiveRegion).getByText("Server 500")).toBeInTheDocument();
		expect(within(assertiveRegion).getByText("Too many requests")).toBeInTheDocument();
		expect(within(assertiveRegion).queryByText("Settings saved")).not.toBeInTheDocument();
		expect(within(assertiveRegion).queryByText("Syncing in background")).not.toBeInTheDocument();

		expect(within(politeRegion).getByText("Settings saved")).toBeInTheDocument();
		expect(within(politeRegion).getByText("Syncing in background")).toBeInTheDocument();
		expect(within(politeRegion).queryByText("Server 500")).not.toBeInTheDocument();

		// Individual toast items carry aria-atomic="true"
		for (const item of screen.getAllByTestId("error-toast-item")) {
			expect(item).toHaveAttribute("aria-atomic", "true");
		}

		// Contextual dismiss button labels (success/info never announce "Dismiss error")
		expect(within(assertiveRegion).getByRole("button", { name: "Dismiss error" })).toBeInTheDocument();
		expect(within(assertiveRegion).getByRole("button", { name: "Dismiss rate limit notice" })).toBeInTheDocument();
		expect(within(politeRegion).getAllByRole("button", { name: "Dismiss notification" })).toHaveLength(2);
		expect(within(politeRegion).queryByRole("button", { name: "Dismiss error" })).not.toBeInTheDocument();
	});
});

describe("TwoFactorInput ARIA prop forwarding", () => {
	it("forwards id, aria-invalid, aria-describedby, and aria-label to the input", () => {
		render(
			<TwoFactorInput
				id="otp-field"
				value="123"
				onChange={vi.fn()}
				aria-invalid={true}
				aria-describedby="otp-error"
				aria-label="Verification code"
			/>,
		);

		const input = screen.getByLabelText("Verification code");
		expect(input).toHaveAttribute("id", "otp-field");
		expect(input).toHaveAttribute("aria-invalid", "true");
		expect(input).toHaveAttribute("aria-describedby", "otp-error");
	});
});

describe("Auth forms WCAG 2.2 SC 3.3.1 & SC 4.1.3 bindings", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("RegisterPage announces validation errors with role='alert' and binds aria-invalid/aria-describedby", () => {
		render(<RegisterPage />);
		fireEvent.change(screen.getByLabelText("Name"), { target: { value: "Case-01" } });
		fireEvent.change(screen.getByLabelText("Email"), { target: { value: "case@xavier.local" } });
		fireEvent.change(screen.getByLabelText("Password"), { target: { value: "StrongPass1234" } });
		fireEvent.change(screen.getByLabelText("Confirm Password"), { target: { value: "DifferentPass1234" } });
		fireEvent.click(screen.getByRole("button", { name: "REGISTER ACCOUNT" }));

		const alert = screen.getByRole("alert");
		expect(alert).toHaveAttribute("id", "register-form-error");
		expect(alert).toHaveTextContent("Passwords do not match");

		expect(screen.getByLabelText("Password")).toHaveAttribute("aria-invalid", "true");
		expect(screen.getByLabelText("Password")).toHaveAttribute("aria-describedby", "register-form-error");
		expect(screen.getByLabelText("Confirm Password")).toHaveAttribute("aria-invalid", "true");
		expect(screen.getByLabelText("Confirm Password")).toHaveAttribute("aria-describedby", "register-form-error");
	});

	it("RecoveryPage announces validation errors with role='alert' and binds aria-invalid/aria-describedby", () => {
		render(<RecoveryPage />);
		fireEvent.change(screen.getByLabelText("Email"), { target: { value: "case@xavier.local" } });
		fireEvent.change(screen.getByLabelText("Seed Phrase"), { target: { value: "word1 word2" } });
		fireEvent.change(screen.getByLabelText("New Password"), { target: { value: "NewPass123456" } });
		fireEvent.change(screen.getByLabelText("Confirm New Password"), { target: { value: "Mismatch123456" } });
		fireEvent.click(screen.getByRole("button", { name: "RESET PASSWORD" }));

		const alert = screen.getByRole("alert");
		expect(alert).toHaveAttribute("id", "recovery-form-error");
		expect(alert).toHaveTextContent("Passwords do not match");

		expect(screen.getByLabelText("Email")).toHaveAttribute("aria-invalid", "true");
		expect(screen.getByLabelText("New Password")).toHaveAttribute("aria-invalid", "true");
		expect(screen.getByLabelText("New Password")).toHaveAttribute("aria-describedby", "recovery-form-error");
	});

	it("TwoFactorSetup announces verification errors with role='alert' and binds TwoFactorInput", async () => {
		vi.spyOn(authClient, "setup2FA").mockResolvedValue({
			qr_code: "<svg />",
			secret: "SECRET123",
			backup_codes: ["12345678"],
		});
		vi.spyOn(authClient, "verify2FA").mockRejectedValue(new Error("bad code"));

		render(<TwoFactorSetup />);
		const input = await screen.findByLabelText("Two-factor authentication code");
		fireEvent.change(input, { target: { value: "123456" } });
		fireEvent.click(screen.getByRole("button", { name: "ACTIVATE 2FA" }));

		const alert = await screen.findByRole("alert");
		expect(alert).toHaveAttribute("id", "two-factor-setup-error");
		expect(alert).toHaveTextContent("Invalid code. Please try again.");
		expect(input).toHaveAttribute("aria-invalid", "true");
		expect(input).toHaveAttribute("aria-describedby", "two-factor-setup-error");
	});

	it("LoginPage exposes role='alert' + aria-invalid/aria-describedby on error", async () => {
		useAuthStore.setState({
			sessionError: "Invalid credentials",
			requires2FA: true,
			isAuthenticated: false,
			accessToken: null,
			user: null,
		});

		render(<LoginPage />);
		const alert = screen.getByRole("alert");
		expect(alert).toHaveTextContent("Invalid credentials");
		const errorId = alert.getAttribute("id");
		expect(errorId).toBeTruthy();

		const emailInput = screen.getByLabelText("Email");
		expect(emailInput).toHaveAttribute("aria-invalid", "true");
		expect(emailInput).toHaveAttribute("aria-describedby", errorId);

		const passwordInput = screen.queryByLabelText("Password");
		if (passwordInput) {
			expect(passwordInput).toHaveAttribute("aria-invalid", "true");
			expect(passwordInput).toHaveAttribute("aria-describedby", errorId);
			const totpInput = screen.getByLabelText("Two-factor authentication code");
			expect(totpInput).toHaveAttribute("aria-invalid", "true");
			expect(totpInput).toHaveAttribute("aria-describedby", errorId);
		}

		useAuthStore.setState({ sessionError: null, requires2FA: false });
	});
});

describe("NotificationsDropdown & SecurityReminderBanner live regions", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("NotificationsDropdown renders persistent role='status' unread badge and role='log' list", async () => {
		vi.spyOn(globalThis, "fetch").mockResolvedValue(
			new Response(
				JSON.stringify([
					{
						id: "n1",
						title: "Build complete",
						body: "All checks passed",
						category: "system",
						severity: "info",
						read: false,
						created_at: new Date().toISOString(),
					},
				]),
				{ status: 200 },
			),
		);

		render(<NotificationsDropdown onClose={vi.fn()} />);

		const logRegion = screen.getByRole("log", { name: "Notifications" });
		expect(logRegion).toHaveAttribute("aria-live", "polite");

		await waitFor(() => {
			const statusBadge = screen.getByRole("status");
			expect(statusBadge).toHaveAttribute("aria-live", "polite");
			expect(statusBadge).toHaveTextContent("1");
		});
	});

	it("SecurityReminderBanner renders role='status' and aria-live='polite' on daemon health badge", () => {
		render(
			<SecurityReminderBanner
				health="degraded"
				onSetup2FA={vi.fn()}
				onDismiss={vi.fn()}
			/>,
		);

		const badge = screen.getByTestId("security-banner-status");
		expect(badge).toHaveAttribute("role", "status");
		expect(badge).toHaveAttribute("aria-live", "polite");
		expect(badge).toHaveAttribute("aria-atomic", "true");
	});
});

describe("CloudSyncCard & OllamaModelManager error bindings", () => {
	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("CloudSyncCard exposes role='alert' on sync error", async () => {
		vi.spyOn(globalThis, "fetch").mockImplementation(async (url, init) => {
			const urlStr = String(url);
			if (init?.method === "POST" || urlStr.includes("/sync/now") || urlStr.includes("/sync/trigger")) {
				return new Response(JSON.stringify({ message: "Cloud unavailable" }), { status: 503 });
			}
			return new Response(
				JSON.stringify({
					connected: true,
					initialized: true,
					last_sync_at: null,
					indexed_repos: 1,
					memory_entries: 10,
					cloud_endpoint: "https://xavier.swal.network",
				}),
				{ status: 200 },
			);
		});

		render(<CloudSyncCard token="test-token" />);
		const syncBtn = await screen.findByTestId("sync-now-button");
		fireEvent.click(syncBtn);

		const alert = await screen.findByRole("alert");
		expect(alert).toBeInTheDocument();
	});

	it("OllamaModelManager exposes role='alert' and aria-invalid/aria-describedby on pull failure", async () => {
		vi.spyOn(ApiClient.prototype, "getOllamaModels").mockResolvedValue({
			models: ["llama3:latest"],
		} as never);
		vi.spyOn(ApiClient.prototype, "getOllamaActive").mockResolvedValue({
			active_llm: "llama3:latest",
			active_embedding: "",
		} as never);
		vi.spyOn(ApiClient.prototype, "pullOllamaModel").mockRejectedValue(
			new Error("Model not found"),
		);

		render(<OllamaModelManager token="test-token" />);
		const pullInput = await screen.findByPlaceholderText("ej: deepseek-coder:1.5b");
		fireEvent.change(pullInput, { target: { value: "nonexistent:1b" } });
		fireEvent.click(screen.getByRole("button", { name: /Descargar/i }));

		const alert = await screen.findByRole("alert");
		expect(alert).toHaveAttribute("id", "ollama-pull-error");
		expect(alert).toHaveTextContent("Model not found");
		expect(pullInput).toHaveAttribute("aria-invalid", "true");
		expect(pullInput).toHaveAttribute("aria-describedby", "ollama-pull-error");
	});
});

describe("Migrated error-banner views expose role='alert'", () => {
	beforeEach(() => {
		vi.spyOn(globalThis, "fetch").mockRejectedValue(new Error("Network offline"));
	});

	afterEach(() => {
		vi.restoreAllMocks();
	});

	it("AgentsView renders role='alert' on fetch error", async () => {
		vi.spyOn(ApiClient.prototype, "getAgents").mockRejectedValue(new Error("Agents fetch failed"));
		render(<AgentsView token="tok" />);
		expect(await screen.findByRole("alert")).toHaveTextContent("Agents fetch failed");
	});

	it("DataCommonsConfigUI renders role='alert' on load error", async () => {
		vi.spyOn(ApiClient.prototype, "getDataCommons").mockRejectedValue(new Error("Config error"));
		render(<DataCommonsConfigUI token="tok" />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("MemoryBrowser renders role='alert' on search error", async () => {
		vi.spyOn(ApiClient.prototype, "searchMemories").mockRejectedValue(new Error("Memory query failed"));
		render(<MemoryBrowser token="tok" />);
		expect(await screen.findByRole("alert")).toHaveTextContent("Memory query failed");
	});

	it("DaoGovernancePanel renders role='alert' when error prop is set", () => {
		render(<DaoGovernancePanel proposals={[]} error="Quorum fetch failed" />);
		expect(screen.getByRole("alert")).toHaveTextContent("Quorum fetch failed");
	});

	it("VoiceCallModal renders role='alert' when microphone access fails", async () => {
		render(
			<VoiceCallModal
				isOpen={true}
				peer={{ node_id: "node-a", alias: "Node-A", status: "online" } as never}
				direction="outgoing"
				connectionState="connecting"
				onEndCall={vi.fn()}
			/>,
		);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("MeshConfig renders role='alert' when loading peers fails", async () => {
		vi.spyOn(ApiClient.prototype, "getMeshStatus").mockRejectedValue(new Error("Mesh unreachable"));
		render(<MeshConfig token="tok" />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("OfflineModelManager renders role='alert' when loading models fails", async () => {
		vi.spyOn(ApiClient.prototype, "getOfflineModels").mockRejectedValue(new Error("Offline engine down"));
		render(<OfflineModelManager token="tok" />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("UsageMetricsPanel renders role='alert' when metrics fetch fails", async () => {
		render(<UsageMetricsPanel />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("LeaseHistoryPage and LeasesPage render role='alert' on fetch error", async () => {
		vi.spyOn(ApiClient.prototype, "getLeaseHistory").mockRejectedValue(new Error("History error"));
		vi.spyOn(ApiClient.prototype, "getLeases").mockRejectedValue(new Error("Leases error"));

		const { unmount } = render(<LeaseHistoryPage token="tok" />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
		unmount();

		render(<LeasesPage token="tok" />);
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("Brain2VramDashboard renders role='alert' when graph query fails", async () => {
		render(<Brain2VramDashboard token="tok" />);
		const input = screen.getByPlaceholderText(/Buscar símbolo/i);
		fireEvent.change(input, { target: { value: "Memory" } });
		fireEvent.click(screen.getByRole("button", { name: /Consultar Grafo/i }));
		expect(await screen.findByRole("alert")).toBeInTheDocument();
	});

	it("MeshTopologyGraph renders role='alert' and binds aria-invalid on disconnect error", async () => {
		const onDisconnect = vi.fn().mockRejectedValue(new Error("Disconnect rejected"));
		render(
			<MeshTopologyGraph
				peers={[
					{
						node_id: "peer-1",
						alias: "Peer One",
						role: "employee",
						clearance: "L1",
						status: "online",
						last_seen: new Date().toISOString(),
					} as never,
				]}
				onDisconnectPeer={onDisconnect}
			/>,
		);
		fireEvent.click(screen.getByRole("button", { name: /Disconnect/i }));
		const confirmInput = screen.getByPlaceholderText("DISCONNECT");
		fireEvent.change(confirmInput, { target: { value: "DISCONNECT" } });
		fireEvent.click(screen.getByRole("button", { name: /Confirm & Revoke Node/i }));

		const alert = await screen.findByRole("alert");
		expect(alert).toHaveAttribute("id", "disconnect-confirm-error");
		expect(alert).toHaveTextContent("Disconnect rejected");
		expect(confirmInput).toHaveAttribute("aria-invalid", "true");
		expect(confirmInput).toHaveAttribute("aria-describedby", "disconnect-confirm-error");
	});

	it("Maloca views (IntrospectionTab, MarketplaceView, BacklogTab, GovernanceTab, OverviewTab, RegistryTab, RoadmapTab, SupportTab) render role='alert' on API error", async () => {
		const cases: Array<[string, React.ReactElement]> = [
			["IntrospectionTab", <IntrospectionTab key="i" />],
			["MarketplaceView", <MarketplaceView key="m" />],
			["BacklogTab", <BacklogTab key="b" />],
			["GovernanceTab", <GovernanceTab key="g" />],
			["OverviewTab", <OverviewTab key="o" />],
			["RegistryTab", <RegistryTab key="reg" />],
			["RoadmapTab", <RoadmapTab key="road" />],
			["SupportTab", <SupportTab key="s" />],
		];

		for (const [, el] of cases) {
			const { unmount } = render(el);
			expect(await screen.findByRole("alert")).toBeInTheDocument();
			unmount();
		}
	});
});
