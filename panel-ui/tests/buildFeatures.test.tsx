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
vi.mock("../src/components/Onboarding/WelcomeStep", () => ({
	WelcomeStep: ({ onNext }: { onNext: () => void }) => (
		<button type="button" onClick={onNext}>
			welcome
		</button>
	),
}));
vi.mock("../src/components/Onboarding/SystemScanStep", () => ({
	SystemScanStep: ({ onNext }: { onNext: (info: object) => void }) => (
		<button type="button" onClick={() => onNext({ has_gpu: false })}>
			scan
		</button>
	),
}));
vi.mock("../src/components/Onboarding/HardwareStep", () => ({
	HardwareStep: ({ onNext }: { onNext: () => void }) => (
		<button type="button" onClick={onNext}>
			hardware
		</button>
	),
}));
vi.mock("../src/components/Onboarding/AuthStep", () => ({
	AuthStep: () => <div>auth-step</div>,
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

	it("shows Telegram settings and shortcut", async () => {
		await renderLoaded(
			<>
				<TopStatusBar />
				<MessagingConfigInner />
			</>,
		);
		expect(screen.getByLabelText("Configure Telegram")).toBeInTheDocument();
		expect(screen.getByLabelText("Chat ID")).toBeInTheDocument();
	});

	it("keeps the Telegram onboarding step", async () => {
		await renderLoaded(<OnboardingFlow onComplete={() => {}} />);
		for (const step of ["welcome", "scan", "hardware"]) {
			fireEvent.click(screen.getByText(step));
		}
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
		await renderLoaded(
			<>
				<TopStatusBar />
				<MessagingConfigInner initialTab="telegram" />
			</>,
		);
		expect(screen.getByLabelText("Configure Discord")).toBeInTheDocument();
		expect(screen.getByLabelText("Webhook URL")).toBeInTheDocument();
		expect(screen.queryByText("Telegram")).not.toBeInTheDocument();
		expect(
			screen.queryByLabelText("Configure Telegram"),
		).not.toBeInTheDocument();
	});

	it("skips the Telegram onboarding step", async () => {
		await renderLoaded(<OnboardingFlow onComplete={() => {}} />);
		for (const step of ["welcome", "scan", "hardware"]) {
			fireEvent.click(screen.getByText(step));
		}
		expect(screen.getByText("auth-step")).toBeInTheDocument();
	});
});
