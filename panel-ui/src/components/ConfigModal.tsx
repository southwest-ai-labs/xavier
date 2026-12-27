import {
	Cpu,
	Globe,
	KeyRound,
	Network,
	Palette,
	Plug,
	Puzzle,
	Server,
	Shield,
	Sliders,
	User,
	X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import type React from "react";
import { useEffect, useMemo, useState } from "react";
import {
	Bar,
	BarChart,
	CartesianGrid,
	Tooltip as RechartsTooltip,
	ResponsiveContainer,
	XAxis,
	YAxis,
} from "recharts";
import { getEffectiveApiOrigin, getRemoteUrl } from "../api/client";
import { useAuthStore } from "../auth/AuthProvider";
import {
	type ConversationWidth,
	useChatPreferences,
} from "../hooks/useChatPreferences";
import { useInternalTranslation } from "../i18n";
import AppearancePage from "../pages/Settings/Appearance";
import ProvidersPage from "../pages/Settings/Providers";
import SecurityConfigPanel from "../pages/Settings/Security";
import type { BookmarkArtifact, GraphData } from "../types";
import { CloudRelayConfig } from "./CloudRelayConfig";
import { CloudSyncCard } from "./CloudSyncCard";
import DataCommonsConfigUI from "./DataCommonsConfigUI";
import MeshConfig from "./MeshConfig";
import { MessagingConfigInner } from "./MessagingConfigModal";
import FeedbackModal from "./modals/FeedbackModal";
import ShortcutsModal from "./modals/ShortcutsModal";

export type MainTab =
	| "config"
	| "appearance"
	| "account"
	| "browser"
	| "providers"
	| "security"
	| "customizations"
	| "integrations";

export interface SettingsTabDefinition {
	id: MainTab;
	label: string;
	title: string;
	icon: React.ReactNode;
}

export const SETTINGS_TABS: readonly SettingsTabDefinition[] = [
	{
		id: "config",
		label: "General",
		title: "General Configuration",
		icon: <Sliders className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "appearance",
		label: "Appearance",
		title: "Appearance & Themes",
		icon: <Palette className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "account",
		label: "Account",
		title: "Account Settings",
		icon: <User className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "browser",
		label: "Browser",
		title: "Browser & Connection",
		icon: <Globe className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "providers",
		label: "Models & Providers",
		title: "AI Models & Providers",
		icon: <Cpu className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "security",
		label: "Security & Keys",
		title: "Security & Keys",
		icon: <Shield className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "customizations",
		label: "Customizations",
		title: "Customizations",
		icon: <Puzzle className="w-3.5 h-3.5" aria-hidden="true" />,
	},
	{
		id: "integrations",
		label: "Integrations",
		title: "Integrations",
		icon: <Plug className="w-3.5 h-3.5" aria-hidden="true" />,
	},
] as const;

export interface ConfigModalProps {
	key?: React.Key;
	onClose: () => void;
	graphData?: GraphData;
	onUpdateGraphData?: (data: GraphData) => void;
	bookmarks?: BookmarkArtifact[];
	onPinArtifact?: (artifact: BookmarkArtifact) => void;
	onUpdateBookmark?: (updated: BookmarkArtifact) => void;
	token?: string;
	initialTab?: MainTab;
}

const EMPTY_GRAPH: GraphData = { nodes: [], links: [] };

export default function ConfigModal({
	onClose,
	graphData = EMPTY_GRAPH,
	token,
	initialTab = "appearance",
}: ConfigModalProps) {
	const [mainTab, setMainTab] = useState<MainTab>(initialTab);
	const [showShortcuts, setShowShortcuts] = useState(false);
	const [showFeedback, setShowFeedback] = useState(false);

	useEffect(() => {
		if (initialTab) {
			setMainTab(initialTab);
		}
	}, [initialTab]);

	useEffect(() => {
		const handleKeyDown = (e: KeyboardEvent) => {
			if (e.key === "Escape") {
				onClose();
			}
		};
		window.addEventListener("keydown", handleKeyDown);
		return () => {
			window.removeEventListener("keydown", handleKeyDown);
		};
	}, [onClose]);

	const activeTabMeta =
		SETTINGS_TABS.find((t) => t.id === mainTab) ?? SETTINGS_TABS[0];

	return (
		<motion.div
			initial={{ opacity: 0, scale: 0.96, y: 8 }}
			animate={{ opacity: 1, scale: 1, y: 0 }}
			exit={{ opacity: 0, scale: 0.96, y: 8 }}
			transition={{ duration: 0.25, ease: [0.22, 1, 0.36, 1] }}
			role="dialog"
			aria-modal="true"
			aria-label="Settings"
			data-testid="config-modal"
			className="relative z-20 w-full max-w-[1000px] h-[90vh] md:h-[680px] max-h-[94vh] rounded-2xl flex flex-col md:flex-row overflow-hidden shadow-2xl bg-[var(--surface)] border border-[var(--border-subtle)] backdrop-blur-2xl text-[var(--foreground)]"
		>
			{/* Left Sidebar (Desktop, >= 768px) */}
			<div
				data-testid="desktop-settings-sidebar"
				className="hidden md:flex w-60 shrink-0 bg-[var(--background)] border-r border-[var(--border-subtle)] flex-col justify-between p-3.5 select-none"
			>
				<div className="space-y-1 overflow-y-auto pr-1">
					<div className="px-2 pb-2 text-[10px] font-mono uppercase tracking-wider text-[var(--foreground-muted)] font-semibold">
						Settings
					</div>
					{SETTINGS_TABS.map((item) => {
						const isSelected = mainTab === item.id;
						return (
							<button
								key={item.id}
								type="button"
								data-testid={`settings-tab-${item.id}`}
								onClick={() => setMainTab(item.id)}
								className={`w-full flex items-center gap-2.5 px-2.5 py-2 rounded-lg text-xs font-medium transition-all duration-150 border-l-2 cursor-pointer ${
									isSelected
										? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 font-semibold border-emerald-500 shadow-xs"
										: "border-transparent text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
								}`}
							>
								<span
									className={
										isSelected
											? "text-emerald-500 dark:text-emerald-400"
											: "opacity-70"
									}
								>
									{item.icon}
								</span>
								<span className="truncate">{item.label}</span>
							</button>
						);
					})}
				</div>

				{/* Footer Items */}
				<div className="pt-2 border-t border-[var(--border-subtle)] space-y-0.5">
					<button
						type="button"
						onClick={() => setShowShortcuts(true)}
						className="w-full text-left px-2.5 py-1.5 rounded-lg text-xs font-medium text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-all duration-150 cursor-pointer"
					>
						Shortcuts
					</button>
					<button
						type="button"
						onClick={() => setShowFeedback(true)}
						className="w-full text-left px-2.5 py-1.5 rounded-lg text-xs font-medium text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-all duration-150 cursor-pointer"
					>
						Provide Feedback
					</button>
				</div>
			</div>

			{/* Right Content Area */}
			<div className="flex-1 flex flex-col min-w-0 overflow-hidden relative bg-[var(--surface-card)]">
				{/* Top Header with Section Title & Close Button */}
				<div className="flex items-center justify-between px-4 sm:px-6 py-3 border-b border-[var(--border-subtle)] bg-[var(--surface)] shrink-0">
					<div className="flex items-center gap-2.5">
						<span className="w-2 h-2 rounded-full bg-emerald-500 shadow-sm shadow-emerald-500/50" />
						<h2 className="text-sm font-semibold tracking-wide text-[var(--foreground)]">
							{activeTabMeta.title}
						</h2>
					</div>

					<button
						type="button"
						onClick={onClose}
						className="p-1.5 hover:bg-[var(--surface-hover)] rounded-full transition-colors text-[var(--foreground-muted)] hover:text-[var(--foreground)] group shrink-0 cursor-pointer"
						title="Cerrar ventana de configuración"
						aria-label="Cerrar ventana de configuración"
					>
						<X className="w-4 h-4 group-hover:scale-110 transition-transform" />
					</button>
				</div>

				{/* Mobile Top Category Bar (Exact same 8 tabs as desktop) */}
				<div
					data-testid="mobile-settings-nav"
					className="md:hidden flex items-center gap-1.5 px-3 py-2 bg-[var(--background)] border-b border-[var(--border-subtle)] overflow-x-auto no-scrollbar scroll-smooth shrink-0"
				>
					{SETTINGS_TABS.map((item) => {
						const isSelected = mainTab === item.id;
						return (
							<button
								key={item.id}
								type="button"
								data-testid={`mobile-settings-tab-${item.id}`}
								onClick={() => setMainTab(item.id)}
								className={`px-3 py-1.5 rounded-lg text-xs font-mono font-medium whitespace-nowrap transition-all duration-150 shrink-0 cursor-pointer ${
									isSelected
										? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 border border-emerald-500/40 font-semibold shadow-xs"
										: "border border-transparent text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
								}`}
							>
								{item.label}
							</button>
						);
					})}
				</div>

				{/* Content Body */}
				<div className="flex-1 overflow-hidden relative">
					<AnimatePresence mode="wait">
						{mainTab === "config" && (
							<ConfigView
								key="config"
								graphData={graphData}
								token={token || ""}
							/>
						)}

						{mainTab === "appearance" && (
							<motion.div
								key="appearance"
								initial={{ opacity: 0 }}
								animate={{ opacity: 1 }}
								exit={{ opacity: 0 }}
								className="w-full h-full overflow-hidden"
							>
								<AppearancePage onClose={onClose} />
							</motion.div>
						)}

						{mainTab === "account" && (
							<AccountSettingsPanel key="account" onClose={onClose} />
						)}

						{mainTab === "browser" && <BrowserSettingsPanel key="browser" />}

						{mainTab === "providers" && (
							<div
								key="providers"
								className="p-6 sm:p-8 overflow-y-auto h-full"
							>
								<ProvidersPage token={token || ""} />
							</div>
						)}

						{mainTab === "security" && (
							<motion.div
								key="security"
								initial={{ opacity: 0 }}
								animate={{ opacity: 1 }}
								exit={{ opacity: 0 }}
								className="w-full h-full flex flex-col overflow-hidden"
							>
								<SecurityConfigPanel
									embedded
									token={token || ""}
									onNavigateProviders={() => setMainTab("providers")}
									onOpenBackupCodes={() => {
										onClose();
										window.location.hash = "#/2fa/backup";
									}}
								/>
							</motion.div>
						)}

						{mainTab === "customizations" && (
							<CustomizationsPanel
								key="customizations"
								onOpenShortcuts={() => setShowShortcuts(true)}
								onOpenFeedback={() => setShowFeedback(true)}
							/>
						)}

						{mainTab === "integrations" && (
							<IntegrationsPanel key="integrations" token={token || ""} />
						)}
					</AnimatePresence>
				</div>
			</div>

			{/* Shortcuts & Feedback Modals */}
			<ShortcutsModal
				isOpen={showShortcuts}
				onClose={() => setShowShortcuts(false)}
			/>
			<FeedbackModal
				isOpen={showFeedback}
				onClose={() => setShowFeedback(false)}
			/>
		</motion.div>
	);
}

function AccountSettingsPanel({ onClose }: { onClose: () => void }) {
	const { user } = useAuthStore();
	const email =
		(user as unknown as { email?: string } | null)?.email ||
		"Local Operator";
	const role = (user as unknown as { role?: string } | null)?.role || "operator";
	const nodeId =
		(user as unknown as { node_id?: string; id?: string } | null)?.node_id ||
		(user as unknown as { id?: string } | null)?.id ||
		"local-node";

	const navigateAuthRoute = (hash: string) => {
		onClose();
		window.location.hash = hash;
	};

	return (
		<motion.div
			initial={{ opacity: 0 }}
			animate={{ opacity: 1 }}
			exit={{ opacity: 0 }}
			className="p-6 sm:p-8 overflow-y-auto h-full space-y-6"
		>
			<div>
				<h3 className="text-xl font-semibold text-[var(--foreground)] tracking-tight">
					Operator Identity
				</h3>
				<p className="text-xs text-[var(--foreground-muted)] mt-1">
					Manage your authenticated node session and recovery credentials.
				</p>
			</div>

			<div className="p-4 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] space-y-3 text-xs">
				<div className="flex items-center justify-between">
					<span className="text-[var(--foreground-muted)]">Account</span>
					<span className="font-mono text-[var(--foreground)]">{email}</span>
				</div>
				<div className="flex items-center justify-between">
					<span className="text-[var(--foreground-muted)]">Role</span>
					<span className="font-mono uppercase text-emerald-600 dark:text-emerald-400">
						{role}
					</span>
				</div>
				<div className="flex items-center justify-between">
					<span className="text-[var(--foreground-muted)]">Node ID</span>
					<span className="font-mono text-[var(--foreground)]">{nodeId}</span>
				</div>
			</div>

			<div className="space-y-2">
				<div className="text-[11px] font-mono uppercase tracking-wider text-[var(--foreground-muted)]">
					Authentication &amp; Recovery
				</div>
				<div className="grid grid-cols-1 sm:grid-cols-3 gap-2.5">
					<button
						type="button"
						onClick={() => navigateAuthRoute("#/2fa/setup")}
						className="flex items-center gap-2 px-3 py-2.5 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-xs font-medium text-[var(--foreground)] transition-colors cursor-pointer"
					>
						<Shield className="w-3.5 h-3.5 text-emerald-500" />
						<span>2FA Setup</span>
					</button>
					<button
						type="button"
						onClick={() => navigateAuthRoute("#/2fa/backup")}
						className="flex items-center gap-2 px-3 py-2.5 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-xs font-medium text-[var(--foreground)] transition-colors cursor-pointer"
					>
						<KeyRound className="w-3.5 h-3.5 text-emerald-500" />
						<span>Backup Codes</span>
					</button>
					<button
						type="button"
						onClick={() => navigateAuthRoute("#/master-key")}
						className="flex items-center gap-2 px-3 py-2.5 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-xs font-medium text-[var(--foreground)] transition-colors cursor-pointer"
					>
						<Server className="w-3.5 h-3.5 text-emerald-500" />
						<span>Master Key</span>
					</button>
				</div>
			</div>
		</motion.div>
	);
}

function BrowserSettingsPanel() {
	const { currentLocale, setInternalLocale } = useInternalTranslation();
	const apiOrigin = getEffectiveApiOrigin();
	const remoteUrl = getRemoteUrl();

	return (
		<motion.div
			initial={{ opacity: 0 }}
			animate={{ opacity: 1 }}
			exit={{ opacity: 0 }}
			className="p-6 sm:p-8 overflow-y-auto h-full space-y-6"
		>
			<div>
				<h3 className="text-xl font-semibold text-[var(--foreground)] tracking-tight">
					Browser &amp; Connection
				</h3>
				<p className="text-xs text-[var(--foreground-muted)] mt-1">
					Inspect active API origin and interface language for this browser.
				</p>
			</div>

			<div className="p-4 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] space-y-3 text-xs">
				<div className="flex items-center justify-between gap-4">
					<span className="text-[var(--foreground-muted)]">
						Effective API Origin
					</span>
					<span className="font-mono text-[var(--foreground)] truncate">
						{apiOrigin || "Same-origin"}
					</span>
				</div>
				<div className="flex items-center justify-between gap-4">
					<span className="text-[var(--foreground-muted)]">
						Remote Node URL
					</span>
					<span className="font-mono text-[var(--foreground)] truncate">
						{remoteUrl || "Local daemon"}
					</span>
				</div>
			</div>

			<div className="p-4 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] flex items-center justify-between">
				<div>
					<div className="text-sm font-medium text-[var(--foreground)]">
						Interface Language
					</div>
					<div className="text-xs text-[var(--foreground-muted)]">
						Switch internal panel copy between English and Español.
					</div>
				</div>
				<div className="flex items-center gap-1 p-1 rounded-lg bg-[var(--background)] border border-[var(--border-subtle)] font-mono text-xs">
					<button
						type="button"
						onClick={() => setInternalLocale("en")}
						className={`px-2.5 py-1 rounded-md transition-colors cursor-pointer ${
							currentLocale === "en"
								? "bg-emerald-500 text-slate-950 font-semibold"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)]"
						}`}
					>
						EN
					</button>
					<button
						type="button"
						onClick={() => setInternalLocale("es")}
						className={`px-2.5 py-1 rounded-md transition-colors cursor-pointer ${
							currentLocale === "es"
								? "bg-emerald-500 text-slate-950 font-semibold"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)]"
						}`}
					>
						ES
					</button>
				</div>
			</div>
		</motion.div>
	);
}

function CustomizationsPanel({
	onOpenShortcuts,
	onOpenFeedback,
}: {
	onOpenShortcuts: () => void;
	onOpenFeedback: () => void;
}) {
	const { conversationWidth, setConversationWidth } = useChatPreferences();
	const widths: { id: ConversationWidth; label: string }[] = [
		{ id: "narrow", label: "Narrow" },
		{ id: "default", label: "Balanced" },
		{ id: "wide", label: "Wide" },
	];

	return (
		<motion.div
			initial={{ opacity: 0 }}
			animate={{ opacity: 1 }}
			exit={{ opacity: 0 }}
			className="p-6 sm:p-8 overflow-y-auto h-full space-y-6"
		>
			<div>
				<h3 className="text-xl font-semibold text-[var(--foreground)] tracking-tight">
					Customizations
				</h3>
				<p className="text-xs text-[var(--foreground-muted)] mt-1">
					Personalize reading width, keyboard shortcuts, and workspace workflow.
				</p>
			</div>

			<div className="p-4 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] space-y-3">
				<div>
					<div className="text-sm font-medium text-[var(--foreground)]">
						Conversation Width
					</div>
					<div className="text-xs text-[var(--foreground-muted)]">
						Choose the maximum column width for chat threads and composer.
					</div>
				</div>
				<div className="flex items-center gap-2">
					{widths.map((option) => {
						const selected = conversationWidth === option.id;
						return (
							<button
								key={option.id}
								type="button"
								onClick={() => setConversationWidth(option.id)}
								className={`px-3 py-1.5 rounded-lg text-xs font-medium border transition-colors cursor-pointer ${
									selected
										? "bg-emerald-500/15 border-emerald-500/40 text-emerald-600 dark:text-emerald-300 font-semibold"
										: "bg-[var(--background)] border-[var(--border-subtle)] text-[var(--foreground-muted)] hover:text-[var(--foreground)]"
								}`}
							>
								{option.label}
							</button>
						);
					})}
				</div>
			</div>

			<div className="flex flex-wrap gap-2.5">
				<button
					type="button"
					onClick={onOpenShortcuts}
					className="px-3.5 py-2 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-xs font-medium text-[var(--foreground)] transition-colors cursor-pointer"
				>
					View Keyboard Shortcuts
				</button>
				<button
					type="button"
					onClick={onOpenFeedback}
					className="px-3.5 py-2 rounded-xl bg-[var(--surface)] border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-xs font-medium text-[var(--foreground)] transition-colors cursor-pointer"
				>
					Send Feedback
				</button>
			</div>
		</motion.div>
	);
}

function IntegrationsPanel({ token }: { token: string }) {
	const [section, setSection] = useState<"messaging" | "mesh">("messaging");

	return (
		<motion.div
			initial={{ opacity: 0 }}
			animate={{ opacity: 1 }}
			exit={{ opacity: 0 }}
			className="flex flex-col h-full w-full"
		>
			<div className="flex items-center gap-2 px-6 py-3 border-b border-[var(--border-subtle)] bg-[var(--surface)] shrink-0">
				<button
					type="button"
					onClick={() => setSection("messaging")}
					className={`px-3 py-1.5 rounded-lg text-xs font-medium transition-colors cursor-pointer ${
						section === "messaging"
							? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 border border-emerald-500/30 font-semibold"
							: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
					}`}
				>
					Messaging Channels
				</button>
				<button
					type="button"
					onClick={() => setSection("mesh")}
					className={`px-3 py-1.5 rounded-lg text-xs font-medium transition-colors cursor-pointer ${
						section === "mesh"
							? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 border border-emerald-500/30 font-semibold"
							: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
					}`}
				>
					Mesh &amp; Relays
				</button>
			</div>

			<div className="flex-1 overflow-y-auto">
				{section === "messaging" ? (
					<div className="p-6 h-full flex flex-col">
						<div className="mb-4">
							<h3 className="text-xl font-semibold text-[var(--foreground)] tracking-tight">
								Messaging Integrations
							</h3>
							<p className="text-xs text-[var(--foreground-muted)] mt-1">
								Configure external communication channels for Xavier.
							</p>
						</div>
						<div className="flex-1 bg-[var(--surface)] border border-[var(--border-subtle)] rounded-2xl overflow-hidden">
							<MessagingConfigInner initialTab="telegram" />
						</div>
					</div>
				) : (
					<div className="w-full h-full">
						<MeshConfig token={token} />
					</div>
				)}
			</div>
		</motion.div>
	);
}

function ConfigView({
	graphData,
	token,
}: {
	graphData: GraphData;
	token: string;
}) {
	const [activeTab, setActiveTab] = useState<"server" | "topology">("server");

	const tabs: { id: "server" | "topology"; label: string; icon: React.ReactNode }[] = [
		{
			id: "server",
			label: "Server & Network",
			icon: <Server className="w-4 h-4" />,
		},
		{
			id: "topology",
			label: "Topology Stats",
			icon: <Network className="w-4 h-4" />,
		},
	];

	const topologyData = useMemo(() => {
		if (!graphData) return [];
		const childrenMap: Record<string, string[]> = {};
		const incomingCount: Record<string, number> = {};

		for (const n of graphData.nodes) {
			incomingCount[n.id] = 0;
		}

		for (const l of graphData.links) {
			const source =
				typeof l.source === "object"
					? (l.source as { id: string }).id
					: l.source;
			const target =
				typeof l.target === "object"
					? (l.target as { id: string }).id
					: l.target;
			if (!childrenMap[source]) childrenMap[source] = [];
			childrenMap[source].push(target);
			incomingCount[target] = (incomingCount[target] || 0) + 1;
		}

		const depthCount: Record<number, number> = {};
		const roots = graphData.nodes.filter((n) => incomingCount[n.id] === 0);

		const queue: { id: string; depth: number }[] = roots.map((r) => ({
			id: r.id,
			depth: 1,
		}));
		const visited = new Set<string>();

		while (queue.length > 0) {
			const next = queue.shift();
			if (!next || visited.has(next.id)) continue;
			visited.add(next.id);
			depthCount[next.depth] = (depthCount[next.depth] || 0) + 1;

			const children = childrenMap[next.id] || [];
			for (const child of children) {
				queue.push({ id: child, depth: next.depth + 1 });
			}
		}

		for (const n of graphData.nodes) {
			if (!visited.has(n.id)) {
				depthCount[0] = (depthCount[0] || 0) + 1;
			}
		}

		return Object.entries(depthCount).map(([depth, count]) => ({
			depth: depth === "0" ? "Cyclic/Isolated" : `Level ${depth}`,
			count,
		}));
	}, [graphData]);

	return (
		<motion.div
			initial={{ opacity: 0 }}
			animate={{ opacity: 1 }}
			exit={{ opacity: 0 }}
			className="flex flex-col h-full w-full"
		>
			{/* Horizontal Sub-Tabs Navigation */}
			<div className="flex items-center gap-1.5 px-4 sm:px-6 py-2.5 border-b border-[var(--border-subtle)] bg-[var(--surface)] overflow-x-auto no-scrollbar shrink-0">
				{tabs.map((tab) => {
					const isSelected = activeTab === tab.id;
					return (
						<button
							key={tab.id}
							type="button"
							onClick={() => setActiveTab(tab.id)}
							className={`flex items-center gap-2 px-3 py-1.5 rounded-lg text-xs font-medium whitespace-nowrap transition-all duration-150 cursor-pointer ${
								isSelected
									? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-400 border border-emerald-500/30 font-semibold shadow-xs"
									: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
							}`}
						>
							{tab.icon}
							<span>{tab.label}</span>
						</button>
					);
				})}
			</div>

			{/* Content Area */}
			<div className="flex-1 p-4 sm:p-6 md:p-8 overflow-y-auto">
				<AnimatePresence mode="wait">
					{activeTab === "topology" && (
						<motion.div
							key="topology"
							initial={{ opacity: 0, x: 10 }}
							animate={{ opacity: 1, x: 0 }}
							exit={{ opacity: 0, x: -10 }}
							className="flex flex-col gap-6 max-w-2xl h-full"
						>
							<div>
								<h2 className="text-2xl font-light text-[var(--foreground)] tracking-tight">
									Topology Stats
								</h2>
								<p className="text-sm text-[var(--foreground-muted)] mt-1">
									Distribution of nodes across different depth levels.
								</p>
							</div>

							<div className="flex-1 min-h-[280px] w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-xl p-6">
								{topologyData.length > 0 ? (
									<ResponsiveContainer width="100%" height="100%">
										<BarChart
											data={topologyData}
											margin={{ top: 20, right: 30, left: 0, bottom: 20 }}
										>
											<CartesianGrid
												strokeDasharray="3 3"
												stroke="var(--border-subtle)"
												vertical={false}
											/>
											<XAxis
												dataKey="depth"
												stroke="var(--foreground-muted)"
												fontSize={12}
												tickLine={false}
												axisLine={false}
												dy={10}
											/>
											<YAxis
												stroke="var(--foreground-muted)"
												fontSize={12}
												tickLine={false}
												axisLine={false}
												dx={-10}
											/>
											<RechartsTooltip
												cursor={{ fill: "#10b981", opacity: 0.08 }}
												contentStyle={{
													backgroundColor: "var(--surface-card)",
													border: "1px solid var(--border-subtle)",
													borderRadius: "8px",
													color: "var(--foreground)",
												}}
											/>
											<Bar
												dataKey="count"
												fill="#10b981"
												radius={[4, 4, 0, 0]}
												barSize={40}
											/>
										</BarChart>
									</ResponsiveContainer>
								) : (
									<div className="w-full h-full flex items-center justify-center text-[var(--foreground-muted)] text-sm">
										No graph data available.
									</div>
								)}
							</div>
						</motion.div>
					)}

					{activeTab === "server" && (
						<motion.div
							key="server"
							initial={{ opacity: 0, x: 10 }}
							animate={{ opacity: 1, x: 0 }}
							exit={{ opacity: 0, x: -10 }}
							className="flex flex-col gap-6 max-w-2xl h-full"
						>
							<div>
								<h2 className="text-2xl font-light text-[var(--foreground)] tracking-tight">
									Server &amp; Network
								</h2>
								<p className="text-sm text-[var(--foreground-muted)] mt-1">
									Configure Xavier&apos;s connectivity, P2P Cloud Relays, and
									Data Commons.
								</p>
							</div>
							<div className="space-y-6">
								<CloudSyncCard token={token || ""} />
								<CloudRelayConfig token={token || ""} />
								<DataCommonsConfigUI token={token || ""} />
							</div>
						</motion.div>
					)}
				</AnimatePresence>
			</div>
		</motion.div>
	);
}
