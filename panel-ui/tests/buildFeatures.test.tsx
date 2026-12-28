import {
	act,
	cleanup,
	fireEvent,
	render,
	screen,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import App from "../src/App";
import { MessagingConfigInner } from "../src/components/MessagingConfigModal";
import { OnboardingFlow } from "../src/components/Onboarding/OnboardingFlow";
import TopStatusBar from "../src/components/TopStatusBar";
import {
	hasFeature,
	loadBuildFeatures,
	resetBuildFeatures,
} from "../src/lib/buildFeatures";
import MalocaView from "../src/maloca/MalocaView";

vi.mock("../src/components/ParticleBackground", () => ({
	default: () => null,
}));
vi.mock("../src/components/Telecom/TelecomHubView", () => ({
	default: () => <div data-testid="telecom-hub" />,
}));
vi.mock("../src/features/training-studio/TrainingStudioView", () => ({
	TrainingStudioView: () => <div data-testid="studio-view" />,
}));
vi.mock("../src/auth/AuthProvider", () => {
	const state = {
		token: "mock-token",
		user: { id: "1" },
		isAuthenticated: true,
		isVerifyingSession: false,
	};
	return {
		useAuthStore: Object.assign(
			(selector?: (s: typeof state) => unknown) =>
				selector ? selector(state) : state,
			{ getState: () => state },
		),
	};
});

const ALL = [
	"experimental-training",
	"experimental-humanchallenge",
	"experimental-telecom",
	"telegram",
];

type BuildReply = () => Promise<Response>;
const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status });

function stubFetch(build: BuildReply) {
	const mock = vi.fn(async (input: unknown) => {
		const { pathname } = new URL(String(input), "http://localhost");
		if (pathname === "/build") return build();
		if (pathname === "/health") return json({ status: "ok" });
		if (pathname.startsWith("/panel/api/")) return json([]);
		return json({}, 404);
	});
	vi.stubGlobal("fetch", mock);
	return mock;
}

/** Every way the daemon can fail to confirm a feature. */
const ABSENT: Array<[string, BuildReply]> = [
	[
		"the field is missing",
		async () => json({ service: "xavier", version: "1" }),
	],
	["the list does not name it", async () => json({ features: ["mcp"] })],
	["the request is rejected", async () => json({ features: ALL }, 500)],
	["the network fails", async () => Promise.reject(new Error("offline"))],
	["the body is not JSON", async () => new Response("<!doctype html>")],
];

beforeEach(() => {
	resetBuildFeatures();
	localStorage.clear();
	localStorage.setItem("xavier_onboarding_completed", "true");
	localStorage.setItem("xavier_security_onboarding_completed", "true");
	window.location.hash = "";
});

afterEach(() => {
	cleanup();
	resetBuildFeatures();
	window.location.hash = "";
	vi.unstubAllGlobals();
});

async function renderLoaded(ui: React.ReactElement) {
	await act(async () => {
		render(ui);
		await loadBuildFeatures();
	});
}

describe("hasFeature", () => {
	it("reports exactly the features listed, from a single request", async () => {
		const fetchMock = stubFetch(async () => json({ features: ["telegram"] }));
		expect(hasFeature("telegram")).toBe(false);
		await Promise.all([loadBuildFeatures(), loadBuildFeatures()]);
		await loadBuildFeatures();

		expect(hasFeature("telegram")).toBe(true);
		expect(hasFeature("experimental-telecom")).toBe(false);
		expect(fetchMock).toHaveBeenCalledTimes(1);
	});

	it.each(ABSENT)("is false when %s", async (_name, build) => {
		stubFetch(build);
		await loadBuildFeatures();
		expect(ALL.some((name) => hasFeature(name as "telegram"))).toBe(false);
	});

	it("re-reads the build after switching to another server", async () => {
		stubFetch(async () => json({ features: ALL }));
		await loadBuildFeatures();
		stubFetch(async () => json({ features: [] }));
		window.dispatchEvent(new CustomEvent("xavier-api-origin-changed"));
		await loadBuildFeatures();
		expect(hasFeature("telegram")).toBe(false);
	});
});

describe("gated views, features present", () => {
	beforeEach(() => {
		stubFetch(async () => json({ features: ALL }));
	});

	it("shows Training Studio", async () => {
		localStorage.setItem("xavier_active_top_tab", "studio");
		await renderLoaded(<App />);
		expect(screen.getByTestId("studio-tab")).toBeInTheDocument();
		expect(screen.getByTestId("studio-view")).toBeInTheDocument();
	});

	it("routes to telecom", async () => {
		window.location.hash = "#/telecom";
		await renderLoaded(<App />);
		expect(screen.getByTestId("telecom-hub")).toBeInTheDocument();
	});

	it("shows Introspection", async () => {
		await renderLoaded(<MalocaView />);
		expect(screen.getAllByText("Introspection").length).toBeGreaterThan(0);
	});

	it("shows Telegram settings", async () => {
		await renderLoaded(<MessagingConfigInner />);
		expect(screen.getByLabelText("Chat ID")).toBeInTheDocument();
	});

	it("keeps the Telegram onboarding step", async () => {
		await renderLoaded(<OnboardingFlow onComplete={() => {}} />);
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		expect(screen.getByTestId("onboarding-mcp-step")).toBeInTheDocument();
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		expect(screen.getByLabelText(/Telegram Bot Token/)).toBeInTheDocument();
	});
});

describe.each(ABSENT)("gated views when %s", (_name, build) => {
	beforeEach(() => {
		stubFetch(build);
	});

	it("hides Training Studio and falls back to chat", async () => {
		localStorage.setItem("xavier_active_top_tab", "studio");
		await renderLoaded(<App />);
		expect(screen.getByTestId("chat-tab")).toBeInTheDocument();
		expect(screen.queryByTestId("studio-tab")).not.toBeInTheDocument();
		expect(screen.queryByTestId("studio-view")).not.toBeInTheDocument();
	});

	it("does not route to telecom", async () => {
		window.location.hash = "#/telecom";
		await renderLoaded(<App />);
		expect(screen.getByTestId("chat-tab")).toBeInTheDocument();
		expect(screen.queryByTestId("telecom-hub")).not.toBeInTheDocument();
	});

	it("hides Introspection but keeps the rest of Maloca", async () => {
		await renderLoaded(<MalocaView />);
		expect(screen.getAllByText("Roadmap").length).toBeGreaterThan(0);
		expect(screen.queryByText("Introspection")).not.toBeInTheDocument();
	});

	it("hides Telegram but keeps Discord", async () => {
		await renderLoaded(<MessagingConfigInner initialTab="telegram" />);
		expect(screen.getByLabelText("Webhook URL")).toBeInTheDocument();
		expect(screen.queryByText("Telegram")).not.toBeInTheDocument();
	});

	it("skips the Telegram onboarding step", async () => {
		const onComplete = vi.fn();
		await renderLoaded(<OnboardingFlow onComplete={onComplete} />);
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		expect(screen.getByTestId("onboarding-mcp-step")).toBeInTheDocument();
		expect(
			screen.queryByLabelText(/Telegram Bot Token/),
		).not.toBeInTheDocument();
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		expect(
			screen.queryByLabelText(/Telegram Bot Token/),
		).not.toBeInTheDocument();
		expect(onComplete).toHaveBeenCalledTimes(1);
	});
});
