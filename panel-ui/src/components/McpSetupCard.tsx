import { Check, Copy, KeyRound, Plug, RefreshCw, Terminal } from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { authorizedFetch } from "../api/client";

export interface McpTokenStatus { configured: boolean; source: string; reference: string | null; }
export interface McpClientSetupEntry {
	id: string;
	name: string;
	format: string;
	config_path: string;
	default_transport: string;
	http_snippet: string;
	stdio_snippet: string;
	cli_command: string;
}
export interface McpSetupPayload { mcp_url: string | null; mcp_enabled: boolean; token_status: McpTokenStatus; clients: McpClientSetupEntry[]; }
export interface McpSetupCardProps { token?: string; compact?: boolean; className?: string; }

const DEFAULT_MCP_URL = "http://127.0.0.1:8100/mcp";
const ENV_TOKEN_REF = "$" + "{XAVIER_TOKEN}";
const VSCODE_TOKEN_REF = "$" + "{env:XAVIER_TOKEN}";
const SURFACE_BOX = "bg-[var(--surface)] border border-[var(--border-subtle)]";
const INTERACTIVE = "transition-colors cursor-pointer";

const STD_CLIENTS: Array<[string, string, string, "http" | "stdio"]> = [
	["claude", "Claude Code", "~/.claude.json", "http"],
	["claude-desktop", "Claude Desktop", "~/Library/Application Support/Claude/claude_desktop_config.json", "stdio"],
	["cursor", "Cursor", "~/.cursor/mcp.json", "http"],
	["windsurf", "Windsurf", "~/.codeium/windsurf/mcp_config.json", "http"],
	["cline", "Cline", "~/.config/Code/User/globalStorage/saoudrizwan.claude-dev/settings/cline_mcp_settings.json", "http"],
];

const jsonStr = (value: unknown) => JSON.stringify(value, null, 2);
const httpJson = (key: string) => jsonStr({ [key]: { xavier: { type: "http", url: DEFAULT_MCP_URL } } });
const stdioJson = (key: string, envExpr: string, withType = false) =>
	jsonStr({ [key]: { xavier: { ...(withType ? { type: "stdio" } : {}), command: "xavier", args: ["mcp"], env: { XAVIER_TOKEN: envExpr, XAVIER_WORKSPACE_DIR: "." } } } });

const makeEntry = (
	id: string,
	name: string,
	config_path: string,
	http_snippet: string,
	stdio_snippet: string,
	format = "json",
	default_transport: "http" | "stdio" = "http",
): McpClientSetupEntry => ({
	id, name, format, config_path, default_transport, http_snippet, stdio_snippet,
	cli_command: `xavier mcp install --client ${id} --with-skill`,
});

export function buildFallbackPayload(): McpSetupPayload {
	const stdHttp = httpJson("mcpServers");
	const stdStdio = stdioJson("mcpServers", ENV_TOKEN_REF);
	return {
		mcp_url: DEFAULT_MCP_URL,
		mcp_enabled: true,
		token_status: { configured: false, source: "unset", reference: null },
		clients: [
			...STD_CLIENTS.map(([id, name, path, transport]) => makeEntry(id, name, path, stdHttp, stdStdio, "json", transport)),
			makeEntry(
				"codex", "Codex", "~/.codex/config.toml",
				`[mcp_servers.xavier]\nurl = "${DEFAULT_MCP_URL}"\nbearer_token_env_var = "XAVIER_TOKEN"\n`,
				`[mcp_servers.xavier]\ncommand = "xavier"\nargs = ["mcp"]\n`, "toml",
			),
			makeEntry(
				"opencode", "OpenCode", "~/.config/opencode/opencode.json",
				jsonStr({ mcp: { xavier: { type: "remote", url: DEFAULT_MCP_URL, enabled: true, oauth: false } } }),
				jsonStr({ mcp: { xavier: { type: "local", command: ["xavier", "mcp"], enabled: true, environment: { XAVIER_TOKEN: "{env:XAVIER_TOKEN}", XAVIER_WORKSPACE_DIR: "." } } } }),
			),
			makeEntry("vscode", "VS Code", "~/.config/Code/User/mcp.json", httpJson("servers"), stdioJson("servers", VSCODE_TOKEN_REF, true)),
		],
	};
}

async function copyToClipboard(text: string): Promise<boolean> {
	try {
		if (navigator.clipboard?.writeText) { await navigator.clipboard.writeText(text); return true; }
	} catch { /* fall back to execCommand */ }
	try {
		const el = Object.assign(document.createElement("textarea"), { value: text });
		el.style.cssText = "position:fixed;opacity:0";
		document.body.appendChild(el);
		el.select();
		const ok = document.execCommand("copy");
		document.body.removeChild(el);
		return ok;
	} catch { return false; }
}

function CopyActionButton(props: { testId: string; copied: boolean; label: string; surface: string; onClick: () => void }) {
	const Icon = props.copied ? Check : Copy;
	return (
		<button
			type="button"
			data-testid={props.testId}
			onClick={props.onClick}
			className={`inline-flex items-center gap-1 px-2.5 py-1 rounded-md border border-[var(--border-subtle)] ${props.surface} text-[11px] text-[var(--foreground)] hover:bg-[var(--surface-hover)] ${INTERACTIVE} shrink-0`}
		>
			<Icon className={`w-3.5 h-3.5 ${props.copied ? "text-emerald-500" : ""}`} aria-hidden="true" />
			{props.copied ? "Copied" : props.label}
		</button>
	);
}

export function McpSetupCard({ token, compact = false, className = "" }: McpSetupCardProps) {
	const [data, setData] = useState<McpSetupPayload>(buildFallbackPayload);
	const [sourceState, setSourceState] = useState<"loading" | "live" | "offline">("loading");
	const [selectedClientId, setSelectedClientId] = useState("cursor");
	const [transport, setTransport] = useState<"http" | "stdio">("http");
	const [copiedTarget, setCopiedTarget] = useState<"cli" | "snippet" | null>(null);

	const loadSetup = useCallback(async () => {
		setSourceState("loading");
		try {
			const res = await authorizedFetch("/api/mcp/setup", { token: token ?? "" });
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

	useEffect(() => { void loadSetup(); }, [loadSetup]);

	const activeClient = data.clients.find((c) => c.id === selectedClientId) ?? data.clients[0];
	const activeSnippet = transport === "stdio" ? activeClient.stdio_snippet : activeClient.http_snippet;

	const handleCopy = async (kind: "cli" | "snippet", value: string) => {
		if (await copyToClipboard(value)) {
			setCopiedTarget(kind);
			window.setTimeout(() => setCopiedTarget((prev) => (prev === kind ? null : prev)), 1800);
		}
	};

	const tokenBadgeLabel = data.token_status.configured
		? `${data.token_status.reference ?? "XAVIER_TOKEN"} (${data.token_status.source})`
		: "XAVIER_TOKEN unset";
	const sourceLabel = sourceState === "live" ? "Daemon connected" : sourceState === "loading" ? "Checking..." : "Offline template";

	return (
		<section
			data-testid="mcp-setup-card"
			className={`rounded-xl bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] ${
				compact ? "p-4 space-y-3" : "p-5 sm:p-6 space-y-4 shadow-sm"
			} ${className}`}
		>
			<div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
				<div className="space-y-1">
					<div className="flex items-center gap-2">
						<Plug className="w-4 h-4 text-emerald-500 shrink-0" aria-hidden="true" />
						<h3 className={`${compact ? "text-sm" : "text-base"} font-semibold tracking-tight text-[var(--foreground)]`}>
							Connect MCP Clients
						</h3>
						<span
							data-testid="mcp-source-badge"
							className={`text-[10px] font-mono px-2 py-0.5 rounded-full border ${
								sourceState === "live"
									? "bg-emerald-500/10 border-emerald-500/30 text-emerald-500"
									: `${SURFACE_BOX} text-[var(--foreground-muted)]`
							}`}
						>
							{sourceLabel}
						</span>
					</div>
					{!compact && (
						<p className="text-xs text-[var(--foreground-muted)]">
							Copy a one-command CLI installer or paste the config snippet into your editor. Secrets stay in environment variables.
						</p>
					)}
				</div>

				<div className="flex items-center gap-2 self-start sm:self-center">
					<fieldset aria-label="MCP transport" className={`inline-flex rounded-lg ${SURFACE_BOX} p-0.5 text-xs font-mono`}>
						{(["http", "stdio"] as const).map((mode) => (
							<button
								key={mode}
								type="button"
								data-testid={`mcp-transport-${mode}`}
								onClick={() => setTransport(mode)}
								className={`px-2.5 py-1 rounded-md ${INTERACTIVE} ${
									transport === mode ? "bg-emerald-500 text-emerald-950 font-semibold" : "text-[var(--foreground-muted)] hover:text-[var(--foreground)]"
								}`}
							>
								{mode === "http" ? "HTTP" : "stdio"}
							</button>
						))}
					</fieldset>
					{!compact && (
						<button
							type="button"
							aria-label="Refresh MCP setup status"
							onClick={() => void loadSetup()}
							className={`p-1.5 rounded-lg ${SURFACE_BOX} text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] ${INTERACTIVE}`}
						>
							<RefreshCw className="w-3.5 h-3.5" aria-hidden="true" />
						</button>
					)}
				</div>
			</div>

			<div className="flex flex-wrap items-center gap-2 text-xs font-mono">
				<div className={`inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg ${SURFACE_BOX}`}>
					<span className="text-[var(--foreground-muted)]">MCP URL:</span>
					<span data-testid="mcp-endpoint-url" className="text-[var(--foreground)] select-all">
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

			<div role="tablist" aria-label="MCP coding editors" className="flex flex-wrap gap-1.5 border-b border-[var(--border-subtle)] pb-2">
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
							className={`px-2.5 py-1.5 rounded-lg text-xs font-mono ${INTERACTIVE} focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)] ${
								active
									? "bg-emerald-500/15 border border-emerald-500/40 text-emerald-500 font-semibold"
									: `${SURFACE_BOX} text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]`
							}`}
						>
							{client.name}
						</button>
					);
				})}
			</div>

			<div role="tabpanel" data-testid="mcp-client-panel" className="space-y-3">
				<div className="space-y-1">
					<div className="flex items-center justify-between text-[11px] font-mono text-[var(--foreground-muted)]">
						<span className="inline-flex items-center gap-1.5">
							<Terminal className="w-3.5 h-3.5" aria-hidden="true" />
							CLI Auto-Install (config + skill)
						</span>
						<span className="truncate max-w-[260px]" title={activeClient.config_path}>{activeClient.config_path}</span>
					</div>
					<div className={`flex items-center justify-between gap-2 px-3 py-2 rounded-lg ${SURFACE_BOX} font-mono text-xs`}>
						<code data-testid="mcp-cli-command" className="text-[var(--foreground)] overflow-x-auto whitespace-nowrap">{activeClient.cli_command}</code>
						<CopyActionButton testId="mcp-copy-cli-btn" copied={copiedTarget === "cli"} label="Copy CLI" surface="bg-[var(--surface-card)]" onClick={() => void handleCopy("cli", activeClient.cli_command)} />
					</div>
				</div>

				<div className="space-y-1">
					<div className="flex items-center justify-between text-[11px] font-mono text-[var(--foreground-muted)]">
						<span>{activeClient.name} ({activeClient.format.toUpperCase()} · {transport})</span>
						<CopyActionButton testId="mcp-copy-snippet-btn" copied={copiedTarget === "snippet"} label="Copy Snippet" surface="bg-[var(--surface)]" onClick={() => void handleCopy("snippet", activeSnippet)} />
					</div>
					<pre
						data-testid="mcp-snippet-code"
						className={`p-3 rounded-lg ${SURFACE_BOX} font-mono text-xs text-[var(--foreground)] overflow-x-auto overflow-y-auto ${compact ? "max-h-40" : "max-h-64"}`}
					>
						<code>{activeSnippet}</code>
					</pre>
				</div>
			</div>
		</section>
	);
}

export default McpSetupCard;
