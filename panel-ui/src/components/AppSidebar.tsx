import {
	Activity,
	Bookmark,
	Bot,
	Cpu,
	Database,
	FlaskConical,
	GitBranch,
	Menu,
	MessageSquare,
	Network,
	PanelLeftClose,
	PanelLeftOpen,
	Radio,
	Server,
	Settings,
	Wallet,
	X,
} from "lucide-react";
import type React from "react";
import { useEscapeDismiss } from "../hooks/useEscapeDismiss";
import WorkspaceSelector from "./WorkspaceSelector";

export type CoreViewId = "chat" | "purerag" | "brain2" | "studio";
export type WorkspaceViewId = "roadmap" | "artifacts" | "agents" | "usage";
export type NetworkViewId = "maloca" | "mesh" | "wallet" | "telecom";
export type NavViewId = CoreViewId | WorkspaceViewId | NetworkViewId;

export const VIEW_TITLES: Record<NavViewId, string> = {
	chat: "Chat",
	purerag: "Knowledge",
	brain2: "VRAM & Runtime",
	studio: "Training Studio",
	roadmap: "Roadmap Graph",
	artifacts: "Saved Artifacts",
	agents: "Agents",
	usage: "Usage Metrics",
	maloca: "Operations",
	mesh: "Mesh Hub",
	wallet: "Wallet",
	telecom: "Telecom",
};

interface NavItemConfig {
	id: NavViewId;
	label: string;
	icon: React.ReactNode;
	testId: string;
	href?: string;
}

export interface AppSidebarProps {
	activeView: NavViewId;
	onSelectView: (view: NavViewId) => void;
	onOpenSettings: () => void;
	hasTraining: boolean;
	hasTelecom: boolean;
	collapsed: boolean;
	onToggleCollapse: () => void;
	mobileOpen: boolean;
	onCloseMobile: () => void;
}

export default function AppSidebar({
	activeView,
	onSelectView,
	onOpenSettings,
	hasTraining,
	hasTelecom,
	collapsed,
	onToggleCollapse,
	mobileOpen,
	onCloseMobile,
}: AppSidebarProps) {
	useEscapeDismiss(mobileOpen, onCloseMobile);
	const coreItems: NavItemConfig[] = [
		{
			id: "chat",
			label: "Chat",
			icon: <MessageSquare className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "chat-tab",
		},
		{
			id: "purerag",
			label: "Knowledge",
			icon: <Database className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "purerag-tab",
		},
		{
			id: "brain2",
			label: "VRAM & Runtime",
			icon: <Cpu className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "brain2-tab",
		},
		...(hasTraining
			? [
					{
						id: "studio" as const,
						label: "Training Studio",
						icon: (
							<FlaskConical className="w-4 h-4 shrink-0" aria-hidden="true" />
						),
						testId: "studio-tab",
					},
				]
			: []),
	];

	const workspaceItems: NavItemConfig[] = [
		{
			id: "roadmap",
			label: "Roadmap Graph",
			icon: <GitBranch className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-roadmap",
		},
		{
			id: "artifacts",
			label: "Saved Artifacts",
			icon: <Bookmark className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-artifacts",
		},
		{
			id: "agents",
			label: "Agents",
			icon: <Bot className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-agents",
		},
		{
			id: "usage",
			label: "Usage Metrics",
			icon: <Activity className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-usage",
		},
	];

	const networkItems: NavItemConfig[] = [
		{
			id: "maloca",
			label: "Operations",
			icon: <Server className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-operations",
			href: "#/maloca",
		},
		{
			id: "mesh",
			label: "Mesh Hub",
			icon: <Network className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-mesh",
			href: "#/mesh",
		},
		{
			id: "wallet",
			label: "Wallet",
			icon: <Wallet className="w-4 h-4 shrink-0" aria-hidden="true" />,
			testId: "nav-wallet",
			href: "#/wallet",
		},
		...(hasTelecom
			? [
					{
						id: "telecom" as const,
						label: "Telecom",
						icon: <Radio className="w-4 h-4 shrink-0" aria-hidden="true" />,
						testId: "nav-telecom",
						href: "#/telecom",
					},
				]
			: []),
	];

	const sections = [
		{ title: "CORE", items: coreItems },
		{ title: "WORKSPACE", items: workspaceItems },
		{ title: "NETWORK", items: networkItems },
	];

	const handleItemClick = (item: NavItemConfig) => {
		onSelectView(item.id);
		onCloseMobile();
	};

	const renderSidebarContent = (isCompact: boolean, isMobileDrawer: boolean) => (
		<div className="flex flex-col justify-between h-full w-full px-3 py-4 select-none">
			<div className="flex flex-col gap-5 overflow-y-auto no-scrollbar min-h-0">
				{/* Brand row */}
				<div
					className={`flex items-center ${isCompact ? "justify-center" : "justify-between px-1.5"}`}
				>
					<div className="flex items-center gap-2.5 min-w-0">
						<div className="flex items-center justify-center w-7 h-7 rounded-lg bg-emerald-500 text-slate-950 font-bold text-sm shrink-0 shadow-xs">
							X
						</div>
						{!isCompact && (
							<span className="text-[15px] font-semibold tracking-tight text-[var(--foreground)] truncate">
								Xavier
							</span>
						)}
					</div>
					{isMobileDrawer ? (
						<button
							type="button"
							onClick={onCloseMobile}
							aria-label="Close navigation menu"
							className="p-1.5 rounded-lg text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
						>
							<X className="w-4 h-4" aria-hidden="true" />
						</button>
					) : (
						!isCompact && (
							<button
								type="button"
								onClick={onToggleCollapse}
								aria-label="Collapse sidebar"
								title="Collapse sidebar"
								data-testid="sidebar-collapse-btn"
								className="p-1 rounded-lg text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
							>
								<PanelLeftClose className="w-4 h-4" aria-hidden="true" />
							</button>
						)
					)}
				</div>

				{isCompact && !isMobileDrawer && (
					<button
						type="button"
						onClick={onToggleCollapse}
						aria-label="Expand sidebar"
						title="Expand sidebar"
						data-testid="sidebar-expand-btn"
						className="mx-auto p-1.5 rounded-lg text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
					>
						<PanelLeftOpen className="w-4 h-4" aria-hidden="true" />
					</button>
				)}

				{/* Navigation Sections */}
				<nav
					aria-label="Main Navigation"
					data-testid={
						isMobileDrawer ? "mobile-sidebar-nav" : "desktop-sidebar-nav"
					}
					className="flex flex-col gap-5"
				>
					{sections.map((section) => (
						<div key={section.title} className="flex flex-col gap-0.5">
							{!isCompact && (
								<div className="px-2 pb-1 text-[10px] font-medium uppercase tracking-wider text-[var(--foreground-muted)]">
									{section.title}
								</div>
							)}
							{section.items.map((item) => {
								const isActive = activeView === item.id;
								return (
									<button
										key={item.id}
										type="button"
										data-testid={
											isMobileDrawer ? `mobile-${item.testId}` : item.testId
										}
										aria-current={isActive ? "page" : undefined}
										aria-label={isCompact ? item.label : undefined}
										title={isCompact ? item.label : undefined}
										onClick={() => handleItemClick(item)}
										className={`flex items-center ${
											isCompact ? "justify-center px-2" : "gap-2.5 px-2.5"
										} py-1.5 rounded-lg text-[13px] transition-colors duration-150 cursor-pointer border-l-2 ${
											isActive
												? "bg-emerald-500/12 text-emerald-600 dark:text-emerald-400 font-semibold border-emerald-500"
												: "border-transparent text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] font-medium"
										}`}
									>
										<span
											className={
												isActive
													? "text-emerald-600 dark:text-emerald-400"
													: "opacity-80"
											}
										>
											{item.icon}
										</span>
										{!isCompact && (
											<span className="truncate">{item.label}</span>
										)}
									</button>
								);
							})}
						</div>
					))}
				</nav>
			</div>

			{/* Pinned Footer: Workspace Switcher + Settings */}
			<div className="flex flex-col gap-1.5 pt-3 border-t border-[var(--border-subtle)] shrink-0">
				<WorkspaceSelector variant="sidebar" collapsed={isCompact} />
				<button
					type="button"
					onClick={() => {
						onOpenSettings();
						onCloseMobile();
					}}
					data-testid={
						isMobileDrawer
							? "mobile-sidebar-settings-btn"
							: "sidebar-settings-btn"
					}
					title="Settings"
					aria-label={isCompact ? "Settings" : undefined}
					className={`flex items-center ${
						isCompact ? "justify-center px-2" : "gap-2.5 px-2.5"
					} py-1.5 rounded-lg text-[13px] font-medium text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] transition-colors duration-150 cursor-pointer`}
				>
					<Settings className="w-4 h-4 shrink-0 opacity-80" aria-hidden="true" />
					{!isCompact && <span className="truncate">Settings</span>}
				</button>
			</div>
		</div>
	);

	return (
		<>
			{/* Desktop Sidebar (>= 768px) */}
			<aside
				data-testid="app-sidebar"
				className={`hidden md:flex flex-col h-full border-r border-[var(--border-subtle)] bg-[var(--surface)] shrink-0 transition-all duration-150 z-30 ${
					collapsed ? "w-16" : "w-60"
				}`}
			>
				{renderSidebarContent(collapsed, false)}
			</aside>

			{/* Mobile Slide-Over Drawer (< 768px) */}
			{mobileOpen && (
				<div
					className="fixed inset-0 z-[75] md:hidden flex"
					role="dialog"
					aria-modal="true"
					aria-label="Navigation menu"
					data-testid="mobile-sidebar-drawer"
				>
					<div
						className="fixed inset-0 bg-[var(--background)]/75 backdrop-blur-xs"
						onClick={onCloseMobile}
						aria-hidden="true"
					/>
					<aside className="relative z-10 w-64 max-w-[82vw] h-full bg-[var(--surface)] border-r border-[var(--border-subtle)] shadow-2xl flex flex-col">
						{renderSidebarContent(false, true)}
					</aside>
				</div>
			)}
		</>
	);
}

export function MobileMenuTrigger({ onClick }: { onClick: () => void }) {
	return (
		<button
			type="button"
			onClick={onClick}
			aria-label="Open navigation menu"
			data-testid="mobile-menu-trigger"
			className="md:hidden flex items-center justify-center w-8 h-8 rounded-lg text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] transition-colors cursor-pointer shrink-0"
		>
			<Menu className="w-4 h-4" aria-hidden="true" />
		</button>
	);
}
