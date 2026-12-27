import {
	AlertTriangle,
	Check,
	Copy,
	History,
	Info,
	Key,
	KeyRound,
	Loader2,
	Plus,
	RefreshCw,
	Shield,
	Trash2,
	X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useCallback, useEffect, useMemo, useState } from "react";
import { ApiClient } from "../../api/client";
import type { ApiTokenMetadata } from "../../types";
import LeaseHistoryPage from "./LeaseHistoryPage";
import LeasesPage from "./LeasesPage";

// ── Helpers ────────────────────────────────────────────────────────────────

function formatRelative(iso: string | null): string {
	if (!iso) return "Never";
	const date = new Date(iso);
	if (Number.isNaN(date.getTime())) return "Unknown";
	const diffSec = (Date.now() - date.getTime()) / 1000;
	if (diffSec < 0) {
		const ahead = Math.abs(diffSec);
		if (ahead < 3600) return `in ${Math.max(1, Math.floor(ahead / 60))}m`;
		if (ahead < 86400) return `in ${Math.floor(ahead / 3600)}h`;
		return `in ${Math.floor(ahead / 86400)}d`;
	}
	if (diffSec < 60) return "just now";
	if (diffSec < 3600) return `${Math.floor(diffSec / 60)}m ago`;
	if (diffSec < 86400) return `${Math.floor(diffSec / 3600)}h ago`;
	return `${Math.floor(diffSec / 86400)}d ago`;
}

function isExpired(iso: string | null): boolean {
	if (!iso) return false;
	const ms = Date.parse(iso);
	return !Number.isNaN(ms) && ms < Date.now();
}

function ScopeChip({ scope }: { scope: string }) {
	const colors: Record<string, string> = {
		read: "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border-emerald-500/30",
		write: "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border-emerald-500/30",
		admin: "bg-red-500/10 text-red-500 dark:text-red-400 border-red-500/25",
	};
	return (
		<span
			className={`inline-flex items-center px-2 py-0.5 rounded-md text-[10px] font-mono font-medium border uppercase tracking-wider ${
				colors[scope.toLowerCase()] ||
				"bg-[var(--surface-hover)] text-[var(--foreground-muted)] border-[var(--border-subtle)]"
			}`}
		>
			{scope}
		</span>
	);
}

// ── API Tokens Section ─────────────────────────────────────────────────────

interface RevealedSecret {
	name: string;
	plaintext: string;
	action: "created" | "rotated";
}

const AVAILABLE_SCOPES = ["read", "write", "admin"] as const;

function TokensSection({ token }: { token: string }) {
	const client = useMemo(() => new ApiClient(token), [token]);
	const [tokens, setTokens] = useState<ApiTokenMetadata[]>([]);
	const [loading, setLoading] = useState(true);
	const [error, setError] = useState<string | null>(null);
	const [creating, setCreating] = useState(false);
	const [submitting, setSubmitting] = useState(false);
	const [busyTokenId, setBusyTokenId] = useState<string | null>(null);
	const [copiedId, setCopiedId] = useState<string | null>(null);
	const [revealedSecret, setRevealedSecret] = useState<RevealedSecret | null>(
		null,
	);

	// Form fields
	const [newName, setNewName] = useState("");
	const [newScopes, setNewScopes] = useState<string[]>(["read"]);
	const [newExpiresDate, setNewExpiresDate] = useState("");

	const loadTokens = useCallback(async () => {
		setLoading(true);
		setError(null);
		try {
			const res = await client.listApiTokens();
			setTokens(Array.isArray(res?.tokens) ? res.tokens : []);
		} catch (err) {
			setError(
				err instanceof Error ? err.message : "Failed to load API tokens",
			);
		} finally {
			setLoading(false);
		}
	}, [client]);

	useEffect(() => {
		void loadTokens();
	}, [loadTokens]);

	const toggleScope = (scope: string) => {
		setNewScopes((prev) =>
			prev.includes(scope) ? prev.filter((s) => s !== scope) : [...prev, scope],
		);
	};

	const handleCreate = async (e: React.FormEvent) => {
		e.preventDefault();
		const trimmed = newName.trim();
		if (!trimmed || newScopes.length === 0) return;

		setSubmitting(true);
		setError(null);
		try {
			const expiresAt = newExpiresDate
				? new Date(`${newExpiresDate}T23:59:59Z`).toISOString()
				: null;
			const res = await client.createApiToken({
				name: trimmed,
				scopes: newScopes,
				expires_at: expiresAt,
			});
			setRevealedSecret({
				name: res.metadata.name,
				plaintext: res.token,
				action: "created",
			});
			setTokens((prev) => [res.metadata, ...prev]);
			setNewName("");
			setNewScopes(["read"]);
			setNewExpiresDate("");
			setCreating(false);
		} catch (err) {
			setError(
				err instanceof Error ? err.message : "Failed to create API token",
			);
		} finally {
			setSubmitting(false);
		}
	};

	const handleRotate = async (entry: ApiTokenMetadata) => {
		setBusyTokenId(entry.id);
		setError(null);
		try {
			const res = await client.rotateApiToken(entry.id);
			setRevealedSecret({
				name: res.metadata.name,
				plaintext: res.token,
				action: "rotated",
			});
			setTokens((prev) => [
				res.metadata,
				...prev.filter((t) => t.id !== entry.id),
			]);
		} catch (err) {
			setError(
				err instanceof Error ? err.message : "Failed to rotate API token",
			);
		} finally {
			setBusyTokenId(null);
		}
	};

	const handleRevoke = async (entry: ApiTokenMetadata) => {
		setBusyTokenId(entry.id);
		setError(null);
		try {
			await client.revokeApiToken(entry.id);
			setTokens((prev) => prev.filter((t) => t.id !== entry.id));
		} catch (err) {
			setError(
				err instanceof Error ? err.message : "Failed to revoke API token",
			);
		} finally {
			setBusyTokenId(null);
		}
	};

	const handleCopy = (id: string, value: string) => {
		if (navigator.clipboard && value) {
			void navigator.clipboard.writeText(value).catch(() => {});
		}
		setCopiedId(id);
		window.setTimeout(() => {
			setCopiedId((current) => (current === id ? null : current));
		}, 1200);
	};

	return (
		<motion.section
			initial={{ opacity: 0 }}
			animate={{ opacity: 1 }}
			className="space-y-4"
			aria-label="API Tokens"
		>
			<div className="flex items-center justify-between gap-4">
				<div>
					<h3 className="text-base font-semibold text-[var(--foreground)]">
						API Tokens
					</h3>
				</div>
				<button
					type="button"
					onClick={() => setCreating((prev) => !prev)}
					data-testid="new-token-button"
					className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-emerald-500/15 border border-emerald-500/40 text-emerald-600 dark:text-emerald-400 text-xs font-medium hover:bg-emerald-500/25 transition-colors cursor-pointer"
				>
					<Plus className="w-3.5 h-3.5" aria-hidden="true" />
					<span>New Token</span>
				</button>
			</div>

			{/* One-time revealed plaintext token banner */}
			<AnimatePresence>
				{revealedSecret && (
					<motion.div
						initial={{ opacity: 0, y: -6 }}
						animate={{ opacity: 1, y: 0 }}
						exit={{ opacity: 0, y: -6 }}
						data-testid="revealed-token-banner"
						className="p-4 rounded-xl bg-emerald-500/10 border border-emerald-500/30 space-y-2.5"
					>
						<div className="flex items-center justify-between gap-2">
							<p className="text-xs font-semibold text-emerald-600 dark:text-emerald-300">
								Token &ldquo;{revealedSecret.name}&rdquo;{" "}
								{revealedSecret.action} — copy it now, it will not be shown
								again.
							</p>
							<button
								type="button"
								onClick={() => setRevealedSecret(null)}
								aria-label="Dismiss token secret"
								className="p-1 rounded-md text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
							>
								<X className="w-3.5 h-3.5" />
							</button>
						</div>
						<div className="flex items-center gap-2">
							<code
								data-testid="revealed-token-value"
								className="flex-1 px-3 py-2 rounded-lg bg-[var(--background)] border border-[var(--border-subtle)] font-mono text-xs text-[var(--foreground)] break-all"
							>
								{revealedSecret.plaintext}
							</code>
							<button
								type="button"
								onClick={() =>
									handleCopy("revealed-secret", revealedSecret.plaintext)
								}
								className="inline-flex items-center gap-1.5 px-3 py-2 rounded-lg bg-emerald-500/20 border border-emerald-500/40 text-emerald-600 dark:text-emerald-300 text-xs font-medium hover:bg-emerald-500/30 transition-colors cursor-pointer shrink-0"
							>
								{copiedId === "revealed-secret" ? (
									<Check className="w-3.5 h-3.5" />
								) : (
									<Copy className="w-3.5 h-3.5" />
								)}
								<span>
									{copiedId === "revealed-secret" ? "Copied" : "Copy"}
								</span>
							</button>
						</div>
					</motion.div>
				)}
			</AnimatePresence>

			{/* Error alert */}
			{error && (
				<div
					role="alert"
					className="flex items-center justify-between gap-3 p-3 rounded-xl bg-red-500/10 border border-red-500/25 text-red-500 dark:text-red-400 text-xs"
				>
					<div className="flex items-center gap-2 min-w-0">
						<AlertTriangle className="w-4 h-4 shrink-0" aria-hidden="true" />
						<span className="truncate">{error}</span>
					</div>
					<button
						type="button"
						onClick={() => void loadTokens()}
						className="px-2.5 py-1 rounded-md border border-red-500/30 hover:bg-red-500/15 text-xs shrink-0 cursor-pointer"
					>
						Retry
					</button>
				</div>
			)}

			{/* Create Token form */}
			<AnimatePresence>
				{creating && (
					<motion.div
						initial={{ opacity: 0, height: 0 }}
						animate={{ opacity: 1, height: "auto" }}
						exit={{ opacity: 0, height: 0 }}
						className="overflow-hidden"
					>
						<form
							onSubmit={handleCreate}
							data-testid="create-token-form"
							className="p-4 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] space-y-3"
						>
							<h4 className="text-[11px] font-mono uppercase tracking-wider text-emerald-600 dark:text-emerald-400">
								Create New Token
							</h4>
							<div>
								<label
									htmlFor="token-label"
									className="text-xs text-[var(--foreground-muted)] mb-1 block"
								>
									Label
								</label>
								<input
									id="token-label"
									type="text"
									required
									value={newName}
									onChange={(e) => setNewName(e.target.value)}
									placeholder="e.g. Desktop Operator"
									className="w-full bg-[var(--background)] border border-[var(--border-subtle)] text-[var(--foreground)] text-xs px-3 py-2 rounded-lg outline-none focus:border-emerald-500"
								/>
							</div>
							<div>
								<span
									id="scopes-label"
									className="text-xs text-[var(--foreground-muted)] mb-1.5 block"
								>
									Scopes
								</span>
								<fieldset
									id="token-scopes"
									className="flex flex-wrap gap-3"
									aria-labelledby="scopes-label"
								>
									{AVAILABLE_SCOPES.map((s) => (
										<label
											key={s}
											className="flex items-center gap-1.5 cursor-pointer"
										>
											<input
												type="checkbox"
												checked={newScopes.includes(s)}
												onChange={() => toggleScope(s)}
												className="accent-emerald-500"
											/>
											<ScopeChip scope={s} />
										</label>
									))}
								</fieldset>
							</div>
							<div>
								<label
									htmlFor="expiration-date"
									className="text-xs text-[var(--foreground-muted)] mb-1 block"
								>
									Expiration (optional)
								</label>
								<input
									id="expiration-date"
									type="date"
									value={newExpiresDate}
									onChange={(e) => setNewExpiresDate(e.target.value)}
									className="bg-[var(--background)] border border-[var(--border-subtle)] text-[var(--foreground)] text-xs px-3 py-2 rounded-lg outline-none focus:border-emerald-500"
								/>
							</div>
							<div className="flex gap-2 pt-1">
								<button
									type="submit"
									disabled={
										submitting || !newName.trim() || newScopes.length === 0
									}
									data-testid="submit-create-token"
									className="flex-1 inline-flex items-center justify-center gap-1.5 py-2 bg-emerald-500/15 border border-emerald-500/40 text-emerald-600 dark:text-emerald-400 text-xs font-medium rounded-lg hover:bg-emerald-500/25 transition-colors disabled:opacity-50 cursor-pointer"
								>
									{submitting && (
										<Loader2 className="w-3.5 h-3.5 animate-spin" />
									)}
									<span>{submitting ? "Creating..." : "Create Token"}</span>
								</button>
								<button
									type="button"
									onClick={() => setCreating(false)}
									aria-label="Cancel Token Creation"
									className="px-3 py-2 text-[var(--foreground-muted)] hover:text-[var(--foreground)] text-xs border border-[var(--border-subtle)] rounded-lg transition-colors cursor-pointer"
								>
									Cancel
								</button>
							</div>
						</form>
					</motion.div>
				)}
			</AnimatePresence>

			{/* Live API Tokens List */}
			{loading ? (
				<div className="flex items-center justify-center py-12 text-[var(--foreground-muted)] gap-2 text-xs">
					<Loader2 className="w-4 h-4 animate-spin" aria-hidden="true" />
					<span>Loading API tokens...</span>
				</div>
			) : tokens.length === 0 ? (
				<div
					data-testid="tokens-empty-state"
					className="p-8 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] text-center space-y-1.5"
				>
					<p className="text-sm font-medium text-[var(--foreground)]">
						No API tokens configured
					</p>
					<p className="text-xs text-[var(--foreground-muted)]">
						Create an API token to authenticate desktop clients, scripts, or CI
						runners with the Xavier daemon.
					</p>
				</div>
			) : (
				<div className="space-y-3" data-testid="tokens-list">
					{tokens.map((entry) => {
						const expired = isExpired(entry.expires_at);
						const isBusy = busyTokenId === entry.id;
						return (
							<div
								key={entry.id}
								data-testid={`token-card-${entry.id}`}
								className="p-4 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] flex flex-col sm:flex-row sm:items-center justify-between gap-4 hover:bg-[var(--surface-hover)]/40 transition-colors"
							>
								<div className="space-y-2 min-w-0">
									<div className="flex items-center gap-2 flex-wrap">
										<span className="text-sm font-semibold text-[var(--foreground)] truncate">
											{entry.name}
										</span>
										{entry.scopes.map((s) => (
											<ScopeChip key={s} scope={s} />
										))}
									</div>
									<div className="flex items-center gap-3 flex-wrap">
										<div className="inline-flex items-center gap-1.5 px-2 py-0.5 rounded-md bg-[var(--background)] border border-[var(--border-subtle)]">
											<code className="font-mono text-xs text-[var(--foreground)]">
												{entry.partial_hash}
											</code>
											<button
												type="button"
												onClick={() => handleCopy(entry.id, entry.partial_hash)}
												aria-label={`Copy ${entry.name} token prefix`}
												title="Copy token prefix"
												className="text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
											>
												{copiedId === entry.id ? (
													<Check className="w-3.5 h-3.5 text-emerald-500" />
												) : (
													<Copy className="w-3.5 h-3.5" />
												)}
											</button>
										</div>
										<span className="text-xs text-[var(--foreground-muted)]">
											{entry.last_used_at
												? `Last used ${formatRelative(entry.last_used_at)}`
												: `Created ${formatRelative(entry.created_at)}`}
										</span>
										{entry.expires_at && (
											<span
												className={`text-xs ${
													expired
														? "text-red-500 dark:text-red-400"
														: "text-[var(--foreground-muted)]"
												}`}
											>
												{expired
													? "Expired"
													: `Expires ${formatRelative(entry.expires_at)}`}
											</span>
										)}
									</div>
								</div>

								<div className="flex items-center gap-2 shrink-0">
									<button
										type="button"
										disabled={isBusy}
										onClick={() => void handleRotate(entry)}
										aria-label={`Rotate ${entry.name}`}
										className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-[var(--background)] border border-[var(--border-subtle)] text-[var(--foreground)] text-xs font-medium hover:bg-[var(--surface-hover)] transition-colors disabled:opacity-50 cursor-pointer"
									>
										<RefreshCw
											className={`w-3.5 h-3.5 ${isBusy ? "animate-spin" : ""}`}
											aria-hidden="true"
										/>
										<span>Rotate</span>
									</button>
									<button
										type="button"
										disabled={isBusy}
										onClick={() => void handleRevoke(entry)}
										aria-label={`Revoke ${entry.name}`}
										className="inline-flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-red-500/10 border border-red-500/30 text-red-500 dark:text-red-400 text-xs font-medium hover:bg-red-500/20 transition-colors disabled:opacity-50 cursor-pointer"
									>
										<Trash2 className="w-3.5 h-3.5" aria-hidden="true" />
										<span>Revoke</span>
									</button>
								</div>
							</div>
						);
					})}
				</div>
			)}
		</motion.section>
	);
}

// ── Main Component ─────────────────────────────────────────────────────────

type SecuritySection = "tokens" | "leases" | "lease-history";

interface SecurityConfigPanelProps {
	embedded?: boolean;
	token?: string;
	onNavigateProviders?: () => void;
	onOpenBackupCodes?: () => void;
}

export default function SecurityConfigPanel({
	embedded = false,
	token = "",
	onNavigateProviders,
	onOpenBackupCodes,
}: SecurityConfigPanelProps) {
	const [activeSection, setActiveSection] = useState<SecuritySection>("tokens");

	const sections: {
		id: SecuritySection;
		label: string;
		icon: React.ReactNode;
	}[] = [
		{
			id: "tokens",
			label: "API Tokens",
			icon: <Key className="w-3.5 h-3.5" aria-hidden="true" />,
		},
		{
			id: "leases",
			label: "Active Leases",
			icon: <KeyRound className="w-3.5 h-3.5" aria-hidden="true" />,
		},
		{
			id: "lease-history",
			label: "Lease History",
			icon: <History className="w-3.5 h-3.5" aria-hidden="true" />,
		},
	];

	const handleOpenBackupCodes = () => {
		if (onOpenBackupCodes) {
			onOpenBackupCodes();
		} else {
			window.location.hash = "#/2fa/backup";
		}
	};

	return (
		<div className={`flex ${embedded ? "h-full" : "h-screen"}`}>
			{/* Standalone mini sidebar */}
			{!embedded && (
				<div className="w-48 border-r border-[var(--border-subtle)] p-4 bg-[var(--surface)] flex flex-col gap-1">
					<div className="flex items-center gap-2 mb-4 px-2">
						<Shield className="w-4 h-4 text-emerald-500" aria-hidden="true" />
						<span className="text-xs font-semibold text-[var(--foreground)] tracking-wide">
							Security
						</span>
					</div>
					{sections.map((s) => (
						<button
							type="button"
							key={s.id}
							onClick={() => setActiveSection(s.id)}
							className={`flex items-center gap-2.5 px-3 py-2 rounded-lg text-xs transition-colors cursor-pointer ${
								activeSection === s.id
									? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-semibold"
									: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
							}`}
						>
							{s.icon}
							{s.label}
						</button>
					))}
				</div>
			)}

			{/* Content */}
			<div className="flex-1 overflow-y-auto px-6 py-5 flex flex-col justify-between gap-6">
				<div className="space-y-6">
					{/* Embedded mode: segmented tab bar (3 daemon-backed tabs only) */}
					{embedded && (
						<div
							role="tablist"
							aria-label="Security & Keys sections"
							className="inline-flex p-1 rounded-lg bg-[var(--background)] border border-[var(--border-subtle)]"
						>
							{sections.map((s) => {
								const selected = activeSection === s.id;
								return (
									<button
										type="button"
										role="tab"
										aria-selected={selected}
										key={s.id}
										onClick={() => setActiveSection(s.id)}
										className={`px-3.5 py-1.5 rounded-md text-xs font-medium transition-colors cursor-pointer ${
											selected
												? "bg-[var(--surface-hover)] text-[var(--foreground)] border border-[var(--border-subtle)]"
												: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] border border-transparent"
										}`}
									>
										{s.label}
									</button>
								);
							})}
						</div>
					)}

					<AnimatePresence mode="wait">
						{activeSection === "tokens" && (
							<TokensSection key="tokens" token={token} />
						)}
						{activeSection === "leases" && (
							<LeasesPage key="leases" token={token} />
						)}
						{activeSection === "lease-history" && (
							<LeaseHistoryPage key="lease-history" token={token} />
						)}
					</AnimatePresence>
				</div>

				{/* Subtle Neutral Info Banner */}
				<div
					data-testid="security-capability-notice"
					className="p-3.5 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] flex items-start gap-3"
				>
					<Info
						className="w-4 h-4 text-[var(--foreground-muted)] shrink-0 mt-0.5"
						aria-hidden="true"
					/>
					<p className="text-xs text-[var(--foreground-muted)] leading-relaxed">
						Provider API keys are managed in{" "}
						{onNavigateProviders ? (
							<button
								type="button"
								onClick={onNavigateProviders}
								className="font-medium text-emerald-600 dark:text-emerald-400 hover:underline cursor-pointer"
							>
								Models &amp; Providers
							</button>
						) : (
							<span className="font-medium text-[var(--foreground)]">
								Models &amp; Providers
							</span>
						)}
						. Master Key backup is unavailable on this daemon version — use 2FA
						Backup Codes in Account settings.{" "}
						<button
							type="button"
							onClick={handleOpenBackupCodes}
							className="inline-flex items-center font-medium text-emerald-600 dark:text-emerald-400 hover:underline cursor-pointer"
						>
							Open Backup Codes
						</button>
					</p>
				</div>
			</div>
		</div>
	);
}
