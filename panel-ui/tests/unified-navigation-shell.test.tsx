import { fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../src/App";
import { bindTokenOrigin, getEffectiveApiOrigin } from "../src/api/client";
import { useAuthStore } from "../src/auth/AuthProvider";
import ConfigModal, { SETTINGS_TABS } from "../src/components/ConfigModal";
import { resetBuildFeatures } from "../src/lib/buildFeatures";

vi.mock("../src/components/ParticleBackground", () => ({
	default: () => <div data-testid="particle-bg" />,
}));

vi.mock("../src/components/Brain2/Brain2VramDashboard", () => ({
	Brain2VramDashboard: () => <div data-testid="brain2-view">VRAM & Runtime View</div>,
}));

vi.mock("../src/components/PureRag/PureRagView", () => ({
	PureRagView: () => <div data-testid="purerag-view">Knowledge View</div>,
}));

vi.mock("../src/components/RoadmapGraphView", () => ({
	default: () => <div data-testid="roadmap-graph-view">Roadmap View</div>,
}));

vi.mock("../src/components/BookmarksView", () => ({
	default: () => <div data-testid="bookmarks-view">Saved Artifacts View</div>,
}));

vi.mock("../src/components/AgentsView", () => ({
	default: () => <div data-testid="agents-view">Agents View</div>,
}));

vi.mock("../src/components/UsageMetricsPanel", () => ({
	default: () => <div data-testid="usage-view">Usage Metrics View</div>,
}));

vi.mock("../src/maloca", () => ({
	MalocaView: () => <div data-testid="maloca-view">Operations View</div>,
}));

vi.mock("../src/components/Mesh/MeshHubView", () => ({
	MeshHubView: () => <div data-testid="mesh-view">Mesh Hub View</div>,
}));

vi.mock("../src/components/WalletView", () => ({
	default: () => <div data-testid="wallet-view">Wallet View</div>,
}));

vi.mock("../src/components/Telecom/TelecomHubView", () => ({
	default: () => <div data-testid="telecom-view">Telecom View</div>,
}));

vi.mock("../src/features/training-studio/TrainingStudioView", () => ({
	TrainingStudioView: () => <div data-testid="studio-view">Training Studio View</div>,
}));

vi.mock("../src/auth/AuthProvider", () => ({
	useAuthStore: vi.fn(),
}));

describe("Unified Left Sidebar & Slim Header Shell", () => {
	beforeEach(() => {
		vi.clearAllMocks();
		resetBuildFeatures();
		localStorage.clear();
		window.location.hash = "";
		window.history.replaceState({}, "", "/");
		localStorage.setItem("xavier_onboarding_completed", "true");
		localStorage.setItem("xavier_security_onboarding_completed", "true");
		bindTokenOrigin("mock-token", getEffectiveApiOrigin());
		const authState = {
			token: "mock-token",
			user: { id: "1", name: "Operator", email: "operator@xavier.local" },
			isAuthenticated: true,
			isVerifyingSession: false,
		};
		(useAuthStore as any).mockReturnValue(authState);
		(useAuthStore as any).getState = () => authState;

		vi.spyOn(globalThis, "fetch").mockImplementation(async (url) => {
			const urlStr = String(url);
			if (urlStr.includes("/build")) {
				return new Response(
					JSON.stringify({
						features: ["experimental-training", "experimental-telecom"],
					}),
					{ status: 200, headers: { "Content-Type": "application/json" } },
				);
			}
			if (urlStr.includes("/health")) {
				return new Response(
					JSON.stringify({
						status: "ok",
						version: "1.4.0",
						system: { cpu_usage: 21, ram_usage_percent: 40 },
					}),
					{ status: 200, headers: { "Content-Type": "application/json" } },
				);
			}
			return new Response(JSON.stringify([]), {
				status: 200,
				headers: { "Content-Type": "application/json" },
			});
		});
	});

	afterEach(() => {
		resetBuildFeatures();
		vi.restoreAllMocks();
		window.location.hash = "";
		window.history.replaceState({}, "", "/");
	});

	it("lands on Chat first in the left sidebar with plain-English labels", async () => {
		render(<App />);

		await waitFor(() => {
			expect(screen.getByTestId("desktop-sidebar-nav")).toBeInTheDocument();
		});

		const nav = screen.getByTestId("desktop-sidebar-nav");
		const buttons = within(nav).getAllByRole("button");
		expect(buttons[0]).toHaveTextContent("Chat");
		expect(buttons[0]).toHaveAttribute("aria-current", "page");
		expect(buttons[1]).toHaveTextContent("Knowledge");
		expect(buttons[2]).toHaveTextContent("VRAM & Runtime");
		expect(screen.queryByText("PURERAG")).not.toBeInTheDocument();
		expect(screen.queryByText("Brain 2 VRAM")).not.toBeInTheDocument();
	});

	it("opens all Workspace views and Network routes from the sidebar while staying inside the shell", async () => {
		render(<App />);

		await waitFor(() => {
			expect(screen.getByTestId("nav-telecom")).toBeInTheDocument();
		});

		// Workspace views
		fireEvent.click(screen.getByTestId("nav-roadmap"));
		expect(await screen.findByTestId("roadmap-graph-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Roadmap Graph");

		fireEvent.click(screen.getByTestId("nav-artifacts"));
		expect(await screen.findByTestId("bookmarks-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Saved Artifacts");

		fireEvent.click(screen.getByTestId("nav-agents"));
		expect(await screen.findByTestId("agents-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Agents");

		fireEvent.click(screen.getByTestId("nav-usage"));
		expect(await screen.findByTestId("usage-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Usage Metrics");

		// Network routes stay inside unified shell (sidebar + header remain mounted)
		fireEvent.click(screen.getByTestId("nav-operations"));
		expect(await screen.findByTestId("maloca-view")).toBeInTheDocument();
		expect(screen.getByTestId("app-sidebar")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Operations");

		fireEvent.click(screen.getByTestId("nav-mesh"));
		expect(await screen.findByTestId("mesh-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Mesh Hub");

		fireEvent.click(screen.getByTestId("nav-wallet"));
		expect(await screen.findByTestId("wallet-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Wallet");

		fireEvent.click(screen.getByTestId("nav-telecom"));
		expect(await screen.findByTestId("telecom-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Telecom");
	});

	it("preserves backward compatibility for ?tab= query parameters and #/ hash routes", async () => {
		window.history.replaceState({}, "", "/?tab=purerag");
		const { unmount } = render(<App />);

		expect(await screen.findByTestId("purerag-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("Knowledge");
		unmount();

		window.history.replaceState({}, "", "/?tab=brain2");
		const res2 = render(<App />);
		expect(await screen.findByTestId("brain2-view")).toBeInTheDocument();
		expect(screen.getByTestId("header-view-title")).toHaveTextContent("VRAM & Runtime");
		res2.unmount();

		window.history.replaceState({}, "", "/");
		window.location.hash = "#/wallet";
		render(<App />);
		expect(await screen.findByTestId("wallet-view")).toBeInTheDocument();
		expect(screen.getByTestId("app-sidebar")).toBeInTheDocument();
	});

	it("renders identical 8 settings tabs on desktop and mobile in ConfigModal including Customizations", () => {
		render(<ConfigModal onClose={vi.fn()} />);

		const desktopSidebar = screen.getByTestId("desktop-settings-sidebar");
		const mobileNav = screen.getByTestId("mobile-settings-nav");

		expect(SETTINGS_TABS).toHaveLength(8);

		const desktopTabs = SETTINGS_TABS.map((t) =>
			within(desktopSidebar).getByTestId(`settings-tab-${t.id}`).textContent?.trim(),
		);
		const mobileTabs = SETTINGS_TABS.map((t) =>
			within(mobileNav).getByTestId(`mobile-settings-tab-${t.id}`).textContent?.trim(),
		);

		expect(desktopTabs).toEqual([
			"General",
			"Appearance",
			"Account",
			"Browser",
			"Models & Providers",
			"Security & Keys",
			"Customizations",
			"Integrations",
		]);
		expect(mobileTabs).toEqual(desktopTabs);
		expect(within(desktopSidebar).queryByText("Projects")).not.toBeInTheDocument();
	});
});
