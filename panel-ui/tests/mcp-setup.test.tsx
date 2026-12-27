import {
	cleanup,
	fireEvent,
	render,
	screen,
	waitFor,
} from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { McpSetupCard } from "../src/components/McpSetupCard";
import { OnboardingFlow } from "../src/components/Onboarding/OnboardingFlow";
import { setLocale } from "../src/i18n";
import { Overview } from "../src/pages/Overview";

const MOCK_SETUP_PAYLOAD = {
	mcp_url: "http://127.0.0.1:8100/mcp",
	mcp_enabled: true,
	token_status: {
		configured: true,
		source: "env",
		reference: "XAVIER_TOKEN",
	},
	clients: [
		{
			id: "claude",
			name: "Claude Code",
			format: "json",
			config_path: "~/.claude.json",
			default_transport: "http",
			http_snippet:
				'{"mcpServers":{"xavier":{"type":"http","url":"http://127.0.0.1:8100/mcp","headers":{"Authorization":"Bearer ${XAVIER_TOKEN}"}}}}',
			stdio_snippet:
				'{"mcpServers":{"xavier":{"command":"xavier","args":["mcp"]}}}',
			cli_command: "xavier mcp install --client claude --with-skill",
		},
		{
			id: "claude-desktop",
			name: "Claude Desktop",
			format: "json",
			config_path:
				"~/Library/Application Support/Claude/claude_desktop_config.json",
			default_transport: "stdio",
			http_snippet:
				'{"mcpServers":{"xavier":{"type":"http","url":"http://127.0.0.1:8100/mcp"}}}',
			stdio_snippet:
				'{"mcpServers":{"xavier":{"command":"xavier","args":["mcp"]}}}',
			cli_command: "xavier mcp install --client claude-desktop --with-skill",
		},
		{
			id: "cursor",
			name: "Cursor",
			format: "json",
			config_path: "~/.cursor/mcp.json",
			default_transport: "http",
			http_snippet:
				'{"mcpServers":{"xavier":{"type":"http","url":"http://127.0.0.1:8100/mcp","headers":{"Authorization":"Bearer ${XAVIER_TOKEN}"}}}}',
			stdio_snippet:
				'{"mcpServers":{"xavier":{"command":"xavier","args":["mcp"]}}}',
			cli_command: "xavier mcp install --client cursor --with-skill",
		},
		{
			id: "windsurf",
			name: "Windsurf",
			format: "json",
			config_path: "~/.codeium/windsurf/mcp_config.json",
			default_transport: "http",
			http_snippet:
				'{"mcpServers":{"xavier":{"type":"http","url":"http://127.0.0.1:8100/mcp"}}}',
			stdio_snippet:
				'{"mcpServers":{"xavier":{"command":"xavier","args":["mcp"]}}}',
			cli_command: "xavier mcp install --client windsurf --with-skill",
		},
		{
			id: "cline",
			name: "Cline",
			format: "json",
			config_path: "~/.config/Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json",
			default_transport: "http",
			http_snippet:
				'{"mcpServers":{"xavier":{"type":"http","url":"http://127.0.0.1:8100/mcp"}}}',
			stdio_snippet:
				'{"mcpServers":{"xavier":{"command":"xavier","args":["mcp"]}}}',
			cli_command: "xavier mcp install --client cline --with-skill",
		},
		{
			id: "codex",
			name: "Codex",
			format: "toml",
			config_path: "~/.codex/config.toml",
			default_transport: "http",
			http_snippet:
				'[mcp_servers.xavier]\nurl = "http://127.0.0.1:8100/mcp"\nbearer_token_env_var = "XAVIER_TOKEN"\n',
			stdio_snippet: '[mcp_servers.xavier]\ncommand = "xavier"\nargs = ["mcp"]\n',
			cli_command: "xavier mcp install --client codex --with-skill",
		},
		{
			id: "opencode",
			name: "OpenCode",
			format: "json",
			config_path: "~/.config/opencode/opencode.json",
			default_transport: "http",
			http_snippet:
				'{"mcp":{"xavier":{"type":"remote","url":"http://127.0.0.1:8100/mcp","headers":{"Authorization":"Bearer {env:XAVIER_TOKEN}"}}}}',
			stdio_snippet:
				'{"mcp":{"xavier":{"type":"local","command":["xavier","mcp"]}}}',
			cli_command: "xavier mcp install --client opencode --with-skill",
		},
		{
			id: "vscode",
			name: "VS Code",
			format: "json",
			config_path: "~/.config/Code/User/mcp.json",
			default_transport: "http",
			http_snippet:
				'{"servers":{"xavier":{"type":"http","url":"http://127.0.0.1:8100/mcp","headers":{"Authorization":"Bearer ${env:XAVIER_TOKEN}"}}}}',
			stdio_snippet:
				'{"servers":{"xavier":{"type":"stdio","command":"xavier","args":["mcp"]}}}',
			cli_command: "xavier mcp install --client vscode --with-skill",
		},
	],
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
				const url = String(input);
				if (url.includes("/api/mcp/setup")) {
					return new Response(JSON.stringify(MOCK_SETUP_PAYLOAD), {
						status: 200,
						headers: { "Content-Type": "application/json" },
					});
				}
				return new Response(JSON.stringify({ status: "ok" }), {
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

		await waitFor(() => {
			expect(screen.getByTestId("mcp-source-badge")).toHaveTextContent(
				"Daemon connected",
			);
		});

		expect(screen.getByTestId("mcp-endpoint-url")).toHaveTextContent(
			"http://127.0.0.1:8100/mcp",
		);
		expect(screen.getByTestId("mcp-token-status")).toHaveTextContent(
			"XAVIER_TOKEN (env)",
		);

		const tabs = screen.getAllByRole("tab");
		expect(tabs).toHaveLength(8);

		// Switch to Windsurf and copy snippet + CLI command
		fireEvent.click(screen.getByTestId("mcp-client-tab-windsurf"));
		expect(screen.getByTestId("mcp-cli-command")).toHaveTextContent(
			"xavier mcp install --client windsurf --with-skill",
		);

		fireEvent.click(screen.getByTestId("mcp-copy-cli-btn"));
		await waitFor(() => {
			expect(writeTextMock).toHaveBeenCalledWith(
				"xavier mcp install --client windsurf --with-skill",
			);
		});

		fireEvent.click(screen.getByTestId("mcp-copy-snippet-btn"));
		await waitFor(() => {
			expect(writeTextMock).toHaveBeenCalledWith(
				expect.stringContaining("http://127.0.0.1:8100/mcp"),
			);
		});

		// Ensure no raw token ever appears in rendered DOM
		expect(document.body.textContent).not.toContain(
			"super-secret-raw-token-must-not-appear",
		);
	});

	it("switches between HTTP and stdio transports", async () => {
		render(<McpSetupCard />);
		await waitFor(() => {
			expect(screen.getByTestId("mcp-source-badge")).toHaveTextContent(
				"Daemon connected",
			);
		});

		fireEvent.click(screen.getByTestId("mcp-client-tab-codex"));
		expect(screen.getByTestId("mcp-snippet-code")).toHaveTextContent(
			"bearer_token_env_var",
		);

		fireEvent.click(screen.getByTestId("mcp-transport-stdio"));
		expect(screen.getByTestId("mcp-snippet-code")).toHaveTextContent(
			'command = "xavier"',
		);
	});

	it("shows the Connect MCP Clients step in OnboardingFlow alongside HardwareStep", async () => {
		const onComplete = vi.fn();
		render(<OnboardingFlow onComplete={onComplete} />);

		// Step 1: Hardware
		expect(screen.getByTestId("quickstart-modal")).toBeInTheDocument();
		expect(screen.getByTestId("hardware-card-gpu")).toBeInTheDocument();

		// Continue to Step 2: Connect MCP Clients
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		await waitFor(() => {
			expect(screen.getByTestId("onboarding-mcp-step")).toBeInTheDocument();
		});
		expect(screen.getByTestId("mcp-client-tab-cline")).toBeInTheDocument();

		// One-click copy inside onboarding modal
		fireEvent.click(screen.getByTestId("mcp-client-tab-cline"));
		fireEvent.click(screen.getByTestId("mcp-copy-snippet-btn"));
		await waitFor(() => {
			expect(writeTextMock).toHaveBeenCalled();
		});

		// Complete onboarding
		fireEvent.click(screen.getByTestId("quickstart-primary-btn"));
		await waitFor(() => {
			expect(onComplete).toHaveBeenCalledTimes(1);
		});
	});
});
