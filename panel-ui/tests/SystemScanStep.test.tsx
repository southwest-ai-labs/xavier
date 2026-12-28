import {
	act,
	cleanup,
	fireEvent,
	render,
	screen,
	waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { OnboardingFlow } from "../src/components/Onboarding/OnboardingFlow";
import { setLocale } from "../src/i18n";
import {
	loadBuildFeatures,
	resetBuildFeatures,
} from "../src/lib/buildFeatures";

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), { status });

describe("OnboardingFlow — background hardware scan & 2-step quickstart modal", () => {
	beforeEach(() => {
		localStorage.clear();
		resetBuildFeatures();
		setLocale("en");
	});

	afterEach(() => {
		cleanup();
		resetBuildFeatures();
		setLocale("en");
		vi.unstubAllGlobals();
	});

	it("fetches /health only once even when parent re-renders with a fresh onComplete callback", async () => {
		let healthCalls = 0;
		const fetchMock = vi.fn(async (input: unknown) => {
			const { pathname } = new URL(String(input), "http://localhost");
			if (pathname === "/build") return json({ features: ["telegram"] });
			if (pathname === "/health") {
				healthCalls += 1;
				return json({
					status: "online",
					system: { memory_total_mb: 16384, cpu_usage_pct: 12 },
				});
			}
			return json({}, 404);
		});
		vi.stubGlobal("fetch", fetchMock);

		const { rerender } = render(<OnboardingFlow onComplete={() => {}} />);

		await act(async () => {
			await loadBuildFeatures();
		});

		// Simulate App re-rendering with fresh inline callbacks
		for (let i = 0; i < 4; i += 1) {
			rerender(<OnboardingFlow onComplete={() => {}} />);
		}

		await waitFor(() => {
			expect(
				screen.getByText(/Runs on system RAM \(16 GB detected\)/),
			).toBeInTheDocument();
		});

		expect(healthCalls).toBe(1);
	});

	it("allows skipping on Step 1, persists hardware defaults, and completes immediately", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async (input: unknown) => {
				const { pathname } = new URL(String(input), "http://localhost");
				if (pathname === "/build") return json({ features: ["telegram"] });
				if (pathname === "/health") {
					return json({
						status: "online",
						system: { memory_total_mb: 8192 },
					});
				}
				return json({}, 404);
			}),
		);

		const onComplete = vi.fn();
		await act(async () => {
			render(<OnboardingFlow onComplete={onComplete} />);
			await loadBuildFeatures();
		});

		expect(screen.getByText("Local Quickstart")).toBeInTheDocument();
		expect(screen.getByTestId("quickstart-step-subtitle")).toHaveTextContent(
			"Step 1 of 3",
		);

		fireEvent.click(screen.getByTestId("quickstart-skip-header-btn"));

		await waitFor(() => {
			expect(onComplete).toHaveBeenCalledTimes(1);
		});
		expect(localStorage.getItem("xavier_onboarding_completed")).toBe("true");
		const savedConfig = JSON.parse(
			localStorage.getItem("xavier_initial_config") || "{}",
		);
		expect(savedConfig).toHaveProperty("use_gpu_model");
		expect(savedConfig.telegram_token).toBe("");
	});

	it("supports navigating Continue -> Back -> Finish across both steps and renders in Spanish", async () => {
		vi.stubGlobal(
			"fetch",
			vi.fn(async (input: unknown) => {
				const { pathname } = new URL(String(input), "http://localhost");
				if (pathname === "/build") return json({ features: ["telegram"] });
				if (pathname === "/health") {
					return json({
						status: "online",
						system: { memory_total_mb: 16384 },
					});
				}
				return json({}, 404);
			}),
		);

		setLocale("es");
		const onComplete = vi.fn();
		await act(async () => {
			render(<OnboardingFlow onComplete={onComplete} />);
			await loadBuildFeatures();
		});

		expect(screen.getByText("Inicio Rápido Local")).toBeInTheDocument();
		fireEvent.click(screen.getByTestId("hardware-card-cpu"));
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));

		// Step 2: Connect MCP Clients
		expect(screen.getByTestId("quickstart-step-subtitle")).toHaveTextContent(
			"Paso 2 de 3",
		);
		expect(screen.getByTestId("onboarding-mcp-step")).toBeInTheDocument();
		expect(screen.getByTestId("quickstart-back-btn")).toBeInTheDocument();

		// Step 3: Telegram
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		expect(screen.getByTestId("quickstart-step-subtitle")).toHaveTextContent(
			"Paso 3 de 3",
		);
		fireEvent.change(screen.getByTestId("onboarding-telegram-token-input"), {
			target: { value: "123:abc" },
		});

		// Back to Step 2 and Step 1
		fireEvent.click(screen.getByTestId("quickstart-back-btn"));
		expect(screen.getByTestId("quickstart-step-subtitle")).toHaveTextContent(
			"Paso 2 de 3",
		);
		fireEvent.click(screen.getByTestId("quickstart-back-btn"));
		expect(screen.getByTestId("quickstart-step-subtitle")).toHaveTextContent(
			"Paso 1 de 3",
		);

		// Forward again across all steps and Finish
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));

		await waitFor(() => {
			expect(onComplete).toHaveBeenCalledTimes(1);
		});
		expect(localStorage.getItem("xavier_onboarding_completed")).toBe("true");
		expect(
			JSON.parse(localStorage.getItem("xavier_initial_config") || "{}"),
		).toEqual({
			telegram_token: "123:abc",
			use_gpu_model: false,
		});
	});
});
