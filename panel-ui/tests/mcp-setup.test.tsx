import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { buildFallbackPayload, McpSetupCard } from "../src/components/McpSetupCard";
import { OnboardingFlow } from "../src/components/Onboarding/OnboardingFlow";
import { setLocale } from "../src/i18n";
import { Overview } from "../src/pages/Overview";

const MOCK_SETUP_PAYLOAD = {
	...buildFallbackPayload(),
	token_status: { configured: true, source: "env", reference: "XAVIER_TOKEN" },
};

describe("MCP Setup Wizard & Overview Integration", () => {
	const writeTextMock = vi.fn().mockResolvedValue(undefined);

	beforeEach(() => {
		localStorage.clear();
		setLocale("en");
		writeTextMock.mockClear();
		Object.defineProperty(navigator, "clipboard", {
			value: { writeText: writeTextMock },
			configurable: true,
		});
		vi.stubGlobal(
			"fetch",
			vi.fn(async (input: RequestInfo | URL) => {
				const body = String(input).includes("/api/mcp/setup") ? MOCK_SETUP_PAYLOAD : { status: "ok" };
				return new Response(JSON.stringify(body), {
					status: 200,
					headers: { "Content-Type": "application/json" },
				});
			}),
		);
	});

	afterEach(() => {
		cleanup();
		vi.unstubAllGlobals();
	});

	it("renders all 8 client tabs, active MCP URL, token status without leaking secrets, and supports one-click copy", async () => {
		render(<Overview token="super-secret-raw-token-must-not-appear" />);

		await waitFor(() => expect(screen.getByTestId("mcp-source-badge")).toHaveTextContent("Daemon connected"));
		expect(screen.getByTestId("mcp-endpoint-url")).toHaveTextContent("http://127.0.0.1:8100/mcp");
		expect(screen.getByTestId("mcp-token-status")).toHaveTextContent("XAVIER_TOKEN (env)");
		expect(screen.getAllByRole("tab")).toHaveLength(8);

		fireEvent.click(screen.getByTestId("mcp-client-tab-windsurf"));
		expect(screen.getByTestId("mcp-cli-command")).toHaveTextContent("xavier mcp install --client windsurf --with-skill");

		fireEvent.click(screen.getByTestId("mcp-copy-cli-btn"));
		await waitFor(() => expect(writeTextMock).toHaveBeenCalledWith("xavier mcp install --client windsurf --with-skill"));

		fireEvent.click(screen.getByTestId("mcp-copy-snippet-btn"));
		await waitFor(() => expect(writeTextMock).toHaveBeenCalledWith(expect.stringContaining("http://127.0.0.1:8100/mcp")));
		expect(document.body.textContent).not.toContain("super-secret-raw-token-must-not-appear");
	});

	it("switches between HTTP and stdio transports", async () => {
		render(<McpSetupCard />);
		await waitFor(() => expect(screen.getByTestId("mcp-source-badge")).toHaveTextContent("Daemon connected"));

		fireEvent.click(screen.getByTestId("mcp-client-tab-codex"));
		expect(screen.getByTestId("mcp-snippet-code")).toHaveTextContent("bearer_token_env_var");

		fireEvent.click(screen.getByTestId("mcp-transport-stdio"));
		expect(screen.getByTestId("mcp-snippet-code")).toHaveTextContent('command = "xavier"');
	});

	it("shows the Connect MCP Clients step in OnboardingFlow alongside HardwareStep", async () => {
		const onComplete = vi.fn();
		render(<OnboardingFlow onComplete={onComplete} />);

		expect(screen.getByTestId("quickstart-modal")).toBeInTheDocument();
		expect(screen.getByTestId("hardware-card-gpu")).toBeInTheDocument();

		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		await waitFor(() => expect(screen.getByTestId("onboarding-mcp-step")).toBeInTheDocument());
		expect(screen.getByTestId("mcp-client-tab-cline")).toBeInTheDocument();

		fireEvent.click(screen.getByTestId("mcp-client-tab-cline"));
		fireEvent.click(screen.getByTestId("mcp-copy-snippet-btn"));
		await waitFor(() => expect(writeTextMock).toHaveBeenCalled());

		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		await waitFor(() => expect(onComplete).toHaveBeenCalledTimes(1));
	});
});
