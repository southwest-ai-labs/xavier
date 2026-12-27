import {
	Check,
	Copy,
	KeyRound,
	Plug,
	RefreshCw,
	Terminal,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { authorizedFetch } from "../api/client";

export interface McpTokenStatus {
	configured: boolean;
	source: "env" | "vault" | "unset" | string;
	reference: string | null;
}

export interface McpClientSetupEntry {
	id: string;
	name: string;
	format: "json" | "toml" | string;
	config_path: string;
	default_transport: "http" | "stdio" | string;
	http_snippet: string;
	stdio_snippet: string;
	cli_command: string;
}

export interface McpSetupPayload {
	mcp_url: string | null;
	mcp_enabled: boolean;
	token_status: McpTokenStatus;
	clients: McpClientSetupEntry[];
}

const DEFAULT_MCP_URL = "http://127.0.0.1:8100/mcp";
const ENV_TOKEN_REF = "$" + "{XAVIER_TOKEN}";
const VSCODE_TOKEN_REF = "$" + "{env:XAVIER_TOKEN}";

function buildFallbackPayload(): McpSetupPayload {
	const httpJson = (topKey: string, authExpr: string) =>
		JSON.stringify(
			{
				[topKey]: {
					xavier: {
						type: "http",
						url: DEFAULT_MCP_URL,
						headers: { Authorization: `Bearer ${authExpr}` },
					},
				},
			},
			null,
			2,
		);

	const stdioJson = (topKey: string, envExpr: string, includeType = false) =>
		JSON.stringify(
			{
				[topKey]: {
					xavier: {
						...(includeType ? { type: "stdio" } : {}),
						command: "xavier",
						args: ["mcp"],
						env: {
							XAVIER_TOKEN: envExpr,
							XAVIER_WORKSPACE_DIR: ".",
						},
					},
				},
			},
			null,
			2,
		);

	return {
		mcp_url: DEFAULT_MCP_URL,
		mcp_enabled: true,
		token_status: {
			configured: false,
			source: "unset",
			reference: null,
		},
		clients: [
			{
				id: "claude",
				name: "Claude Code",
				format: "json",
				config_path: "~/.claude.json",
				default_transport: "http",
				http_snippet: httpJson("mcpServers", ENV_TOKEN_REF),
				stdio_snippet: stdioJson("mcpServers", ENV_TOKEN_REF),
				cli_command: "xavier mcp install --client claude --with-skill",
			},
			{
				id: "claude-desktop",
				name: "Claude Desktop",
				format: "json",
				config_path:
					"~/Library/Application Support/Claude/claude_desktop_config.json",
				default_transport: "stdio",
				http_snippet: httpJson("mcpServers", ENV_TOKEN_REF),
				stdio_snippet: stdioJson("mcpServers", ENV_TOKEN_REF),
				cli_command: "xavier mcp install --client claude-desktop --with-skill",
			},
			{
				id: "cursor",
				name: "Cursor",
				format: "json",
				config_path: "~/.cursor/mcp.json",
				default_transport: "http",
				http_snippet: httpJson("mcpServers", ENV_TOKEN_REF),
				stdio_snippet: stdioJson("mcpServers", ENV_TOKEN_REF),
				cli_command: "xavier mcp install --client cursor --with-skill",
			},
			{
				id: "windsurf",
				name: "Windsurf",
				format: "json",
				config_path: "~/.codeium/windsurf/mcp_config.json",
				default_transport: "http",
				http_snippet: httpJson("mcpServers", ENV_TOKEN_REF),
				stdio_snippet: stdioJson("mcpServers", ENV_TOKEN_REF),
				cli_command: "xavier mcp install --client windsurf --with-skill",
			},
			{
				id: "cline",
				name: "Cline",
				format: "json",
				config_path:
					"~/.config/Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json",
				default_transport: "http",
				http_snippet: httpJson("mcpServers", ENV_TOKEN_REF),
				stdio_snippet: stdioJson("mcpServers", ENV_TOKEN_REF),
				cli_command: "xavier mcp install --client cline --with-skill",
			},
			{
				id: "codex",
				name: "Codex",
				format: "toml",
				config_path: "~/.codex/config.toml",
				default_transport: "http",
				http_snippet: `[mcp_servers.xavier]\nurl = "${DEFAULT_MCP_URL}"\nbearer_token_env_var = "XAVIER_TOKEN"\n`,
				stdio_snippet: `[mcp_servers.xavier]\ncommand = "xavier"\nargs = ["mcp"]\n`,
				cli_command: "xavier mcp install --client codex --with-skill",
			},
			{
				id: "opencode",
				name: "OpenCode",
				format: "json",
				config_path: "~/.config/opencode/opencode.json",
				default_transport: "http",
				http_snippet: JSON.stringify(
					{
						mcp: {
							xavier: {
								type: "remote",
								url: DEFAULT_MCP_URL,
								enabled: true,
								oauth: false,
								headers: { Authorization: "Bearer {env:XAVIER_TOKEN}" },
							},
						},
					},
					null,
					2,
				),
				stdio_snippet: JSON.stringify(
					{
						mcp: {
							xavier: {
								type: "local",
								command: ["xavier", "mcp"],
								enabled: true,
								environment: {
									XAVIER_TOKEN: "{env:XAVIER_TOKEN}",
									XAVIER_WORKSPACE_DIR: ".",
								},
							},
						},
					},
					null,
					2,
				),
				cli_command: "xavier mcp install --client opencode --with-skill",
			},
			{
				id: "vscode",
				name: "VS Code",
				format: "json",
				config_path: "~/.config/Code/User/mcp.json",
				default_transport: "http",
				http_snippet: httpJson("servers", VSCODE_TOKEN_REF),
				stdio_snippet: stdioJson("servers", VSCODE_TOKEN_REF, true),
				cli_command: "xavier mcp install --client vscode --with-skill",
			},
		],
	};
}

async function copyToClipboard(text: string): Promise<boolean> {
	try {
		if (navigator.clipboard?.writeText) {
			await navigator.clipboard.writeText(text);
			return true;
		}
	} catch {
		// Fall through to legacy execCommand fallback.
	}
	try {
		const textarea = document.createElement("textarea");
		textarea.value = text;
		textarea.style.position = "fixed";
		textarea.style.opacity = "0";
		document.body.appendChild(textarea);
		textarea.select();
		const ok = document.execCommand("copy");
		document.body.removeChild(textarea);
		return ok;
	} catch {
		return false;
	}
}

export interface McpSetupCardProps {
	token?: string;
	compact?: boolean;
	className?: string;
}

export function McpSetupCard({
	token,
	compact = false,
	className = "",
}: McpSetupCardProps) {
	const [data, setData] = useState<McpSetupPayload>(() =>
		buildFallbackPayload(),
	);
	const [sourceState, setSourceState] = useState<"loading" | "live" | "offline">(
		"loading",
	);
	const [selectedClientId, setSelectedClientId] = useState<string>("cursor");
	const [transport, setTransport] = useState<"http" | "stdio">("http");
	const [copiedTarget, setCopiedTarget] = useState<"cli" | "snippet" | null>(
		null,
	);

	const loadSetup = useCallback(async () => {
		setSourceState("loading");
		try {
			const res = await authorizedFetch("/api/mcp/setup", {
				token: token ?? "",
			});
			if (res.ok) {
				const payload = (await res.json()) as McpSetupPayload;
				if (Array.isArray(payload.clients) && payload.clients.length > 0) {
					setData(payload);
					setSourceState("live");
					return;
				}
			}
			setSourceState("offline");
		} catch {
			setSourceState("offline");
		}
	}, [token]);

	useEffect(() => {
		void loadSetup();
	}, [loadSetup]);

	const activeClient =
		data.clients.find((c) => c.id === selectedClientId) ?? data.clients[0];

	const activeSnippet =
		transport === "stdio"
			? activeClient.stdio_snippet
			: activeClient.http_snippet;

	const handleCopy = async (kind: "cli" | "snippet", value: string) => {
		const ok = await copyToClipboard(value);
		if (ok) {
			setCopiedTarget(kind);
			window.setTimeout(() => {
				setCopiedTarget((prev) => (prev === kind ? null : prev));
			}, 1800);
		}
	};

	const tokenBadgeLabel = data.token_status.configured
		? `${data.token_status.reference ?? "XAVIER_TOKEN"} (${data.token_status.source})`
		: "XAVIER_TOKEN unset";

	return (
		<section
			data-testid="mcp-setup-card"
			className={`rounded-xl bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] ${
				compact ? "p-4 space-y-3" : "p-5 sm:p-6 space-y-4 shadow-sm"
			} ${className}`}
		>
			{/* Header & Endpoint/Token Status */}
			<div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
				<div className="space-y-1">
					<div className="flex items-center gap-2">
						<Plug
							className="w-4 h-4 text-emerald-500 shrink-0"
							aria-hidden="true"
						/>
						<h3
							className={`${
								compact ? "text-sm" : "text-base"
							} font-semibold tracking-tight text-[var(--foreground)]`}
						>
							Connect MCP Clients
						</h3>
						<span
							data-testid="mcp-source-badge"
							className={`text-[10px] font-mono px-2 py-0.5 rounded-full border ${
								sourceState === "live"
									? "bg-emerald-500/10 border-emerald-500/30 text-emerald-500"
									: "bg-[var(--surface)] border-[var(--border-subtle)] text-[var(--foreground-muted)]"
							}`}
						>
							{sourceState === "live"
								? "Daemon connected"
								: sourceState === "loading"
									? "Checking..."
									: "Offline template"}
						</span>
					</div>
					{!compact && (
						<p className="text-xs text-[var(--foreground-muted)]">
							Copy a one-command CLI installer or paste the config snippet into
							your editor. Secrets stay in environment variables.
						</p>
					)}
				</div>

				<div className="flex items-center gap-2 self-start sm:self-center">
					<fieldset
						aria-label="MCP transport"
						className="inline-flex rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] p-0.5 text-xs font-mono"
					>
						<button
							type="button"
							data-testid="mcp-transport-http"
							onClick={() => setTransport("http")}
							className={`px-2.5 py-1 rounded-md transition-colors cursor-pointer ${
								transport === "http"
									? "bg-emerald-500 text-emerald-950 font-semibold"
									: "text-[var(--foreground-muted)] hover:text-[var(--foreground)]"
							}`}
						>
							HTTP
						</button>
						<button
							type="button"
							data-testid="mcp-transport-stdio"
							onClick={() => setTransport("stdio")}
							className={`px-2.5 py-1 rounded-md transition-colors cursor-pointer ${
								transport === "stdio"
									? "bg-emerald-500 text-emerald-950 font-semibold"
									: "text-[var(--foreground-muted)] hover:text-[var(--foreground)]"
							}`}
						>
							stdio
						</button>
					</fieldset>
					{!compact && (
						<button
							type="button"
							aria-label="Refresh MCP setup status"
							onClick={() => void loadSetup()}
							className="p-1.5 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer"
						>
							<RefreshCw className="w-3.5 h-3.5" aria-hidden="true" />
						</button>
					)}
				</div>
			</div>

			{/* Endpoint URL + Token Status Bar */}
			<div className="flex flex-wrap items-center gap-2 text-xs font-mono">
				<div className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg bg-[var(--surface)] border border-[var(--border-subtle)]">
					<span className="text-[var(--foreground-muted)]">MCP URL:</span>
					<span
						data-testid="mcp-endpoint-url"
						className="text-[var(--foreground)] select-all"
					>
						{data.mcp_url ?? "disabled (XAVIER_MCP_PORT=0)"}
					</span>
				</div>
				<div
					data-testid="mcp-token-status"
					className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border ${
						data.token_status.configured
							? "bg-emerald-500/10 border-emerald-500/30 text-emerald-500"
							: "bg-amber-500/10 border-amber-500/30 text-amber-500"
					}`}
				>
					<KeyRound className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
					<span>{tokenBadgeLabel}</span>
				</div>
			</div>

			{/* 8 Client Tabs */}
			<div
				role="tablist"
				aria-label="MCP coding editors"
				className="flex flex-wrap gap-1.5 border-b border-[var(--border-subtle)] pb-2"
			>
				{data.clients.map((client) => {
					const active = client.id === activeClient.id;
					return (
						<button
							key={client.id}
							type="button"
							role="tab"
							aria-selected={active}
							data-testid={`mcp-client-tab-${client.id}`}
							onClick={() => setSelectedClientId(client.id)}
							className={`px-2.5 py-1.5 rounded-lg text-xs font-mono transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)] ${
								active
									? "bg-emerald-500/15 border border-emerald-500/40 text-emerald-500 font-semibold"
									: "bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
							}`}
						>
							{client.name}
						</button>
					);
				})}
			</div>

			{/* Active Client Panel */}
			<div
				role="tabpanel"
				data-testid="mcp-client-panel"
				className="space-y-3"
			>
				{/* CLI One-Command Installer */}
				<div className="space-y-1">
					<div className="flex items-center justify-between text-[11px] font-mono text-[var(--foreground-muted)]">
						<span className="inline-flex items-center gap-1.5">
							<Terminal className="w-3.5 h-3.5" aria-hidden="true" />
							CLI Auto-Install (config + skill)
						</span>
						<span className="truncate max-w-[260px]" title={activeClient.config_path}>
							{activeClient.config_path}
						</span>
					</div>
					<div className="flex items-center justify-between gap-2 px-3 py-2 rounded-lg bg-[var(--surface)] border border-[var(--border-subtle)] font-mono text-xs">
						<code
							data-testid="mcp-cli-command"
							className="text-[var(--foreground)] overflow-x-auto whitespace-nowrap"
						>
							{activeClient.cli_command}
						</code>
						<button
							type="button"
							data-testid="mcp-copy-cli-btn"
							onClick={() => void handleCopy("cli", activeClient.cli_command)}
							className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[var(--border-subtle)] bg-[var(--surface-card)] text-[11px] text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer shrink-0"
						>
							{copiedTarget === "cli" ? (
								<>
									<Check
										className="w-3.5 h-3.5 text-emerald-500"
										aria-hidden="true"
									/>
									Copied
								</>
							) : (
								<>
									<Copy className="w-3.5 h-3.5" aria-hidden="true" />
									Copy CLI
								</>
							)}
						</button>
					</div>
				</div>

				{/* Config Snippet */}
				<div className="space-y-1">
					<div className="flex items-center justify-between text-[11px] font-mono text-[var(--foreground-muted)]">
						<span>
							{activeClient.name} ({activeClient.format.toUpperCase()} ·{" "}
							{transport})
						</span>
						<button
							type="button"
							data-testid="mcp-copy-snippet-btn"
							onClick={() => void handleCopy("snippet", activeSnippet)}
							className="inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[var(--border-subtle)] bg-[var(--surface)] text-[11px] text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer"
						>
							{copiedTarget === "snippet" ? (
								<>
									<Check
										className="w-3.5 h-3.5 text-emerald-500"
										aria-hidden="true"
									/>
									Copied
								</>
							) : (
								<>
									<Copy className="w-3.5 h-3.5" aria-hidden="true" />
									Copy Snippet
								</>
							)}
						</button>
					</div>
					<pre
						data-testid="mcp-snippet-code"
						className={`p-3 rounded-lg bg-[var(--surface)] border border-[var(--border-subtle)] font-mono text-xs text-[var(--foreground)] overflow-x-auto ${
							compact ? "max-h-40 overflow-y-auto" : "max-h-64 overflow-y-auto"
						}`}
					>
						<code>{activeSnippet}</code>
					</pre>
				</div>
			</div>
		</section>
	);
}

export default McpSetupCard;
