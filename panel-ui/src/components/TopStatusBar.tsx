import {
	Activity,
	Bell,
	Database,
	RefreshCw,
	ShieldCheck,
	User,
	Wifi,
	X,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import React, { useEffect, useRef, useState } from "react";
import {
	ApiClient,
	authorizedFetch,
	getApiUrl,
	getRemoteUrl,
	setRemoteUrl,
} from "../api/client";
import { useAuthStore } from "../auth/AuthProvider";
import { getApiTokenSync } from "../hooks/useApiToken";
import { useNotificationStream } from "../hooks/useNotificationStream";
import { MobileMenuTrigger } from "./AppSidebar";
import type { MainTab } from "./ConfigModal";
import FounderNodeStatusCard from "./FounderNodeStatusCard";
import NodeConnectionModal from "./modals/NodeConnectionModal";
import NotificationsDropdown from "./NotificationsDropdown";
import LoadingSpinner from "./ui/LoadingSpinner";

export interface TopStatusBarProps {
	isModalOpen?: boolean;
	isLoading?: boolean;
	activeTitle?: string;
	onOpenConfig?: (tab?: MainTab) => void;
	onOpenMobileMenu?: () => void;
}

declare const __APP_VERSION__: string;

const isTauri =
	typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

function getToken(): string {
	return getApiTokenSync();
}

export default React.memo(function TopStatusBar({
	isLoading: propIsLoading,
	activeTitle = "Chat",
	onOpenConfig,
	onOpenMobileMenu,
}: TopStatusBarProps) {
	const { user } = useAuthStore();
	const [memoryCount, setMemoryCount] = useState(0);
	const { unreadCount: streamUnreadCount } = useNotificationStream();
	const [internalLoading, setInternalLoading] = useState(true);
	const isLoading =
		propIsLoading !== undefined ? propIsLoading : internalLoading;

	const [metrics, setMetrics] = useState({
		cpu_percent: 0,
		ram_used_gb: 0,
		ram_total_gb: 0,
	});
	const [showHealthPopover, setShowHealthPopover] = useState(false);
	const [showFounderCard, setShowFounderCard] = useState(false);
	const [showNotifications, setShowNotifications] = useState(false);
	const [nodeStatus, setNodeStatus] = useState<
		"connected" | "disconnected" | "retrying"
	>("connected");
	const [retryCount, setRetryCount] = useState(0);
	const [remoteUrl, setRemoteUrlState] = useState<string>(getRemoteUrl());
	const [showNodeModal, setShowNodeModal] = useState(false);
	const [liveVersion, setLiveVersion] = useState<string | null>(null);

	// Manual Memory Sync state
	const [isSyncing, setIsSyncing] = useState(false);
	const [syncLatencyMs, setSyncLatencyMs] = useState<number | null>(null);
	const [lastSyncTime, setLastSyncTime] = useState<Date | null>(null);

	const healthContainerRef = useRef<HTMLDivElement>(null);
	const notificationsContainerRef = useRef<HTMLDivElement>(null);

	useEffect(() => {
		const handleOutsideClick = (event: MouseEvent) => {
			if (
				healthContainerRef.current &&
				!healthContainerRef.current.contains(event.target as Node)
			) {
				setShowHealthPopover(false);
			}
			if (
				notificationsContainerRef.current &&
				!notificationsContainerRef.current.contains(event.target as Node)
			) {
				setShowNotifications(false);
			}
		};
		const handleKeyDown = (event: KeyboardEvent) => {
			if (event.key === "Escape") {
				setShowHealthPopover(false);
				setShowFounderCard(false);
				setShowNotifications(false);
			}
		};
		document.addEventListener("mousedown", handleOutsideClick);
		document.addEventListener("keydown", handleKeyDown);
		return () => {
			document.removeEventListener("mousedown", handleOutsideClick);
			document.removeEventListener("keydown", handleKeyDown);
		};
	}, []);

	useEffect(() => {
		const fetchMetrics = async () => {
			try {
				const res = await fetch(getApiUrl("/health"));
				if (res.ok) {
					setNodeStatus("connected");
					setRetryCount(0);
					const data = await res.json();
					if (data.version) {
						setLiveVersion(data.version);
					}
					if (data.system) {
						const cpu_percent = data.system.cpu_usage ?? 0;
						const ram_percent = data.system.ram_usage_percent ?? 0;
						const deviceMemory =
							(navigator as unknown as { deviceMemory?: number })
								.deviceMemory || 8;
						const ram_used_gb = (ram_percent / 100) * deviceMemory;
						setMetrics({
							cpu_percent,
							ram_used_gb,
							ram_total_gb: deviceMemory,
						});
					}
				} else {
					setNodeStatus("disconnected");
					setRetryCount((prev) => prev + 1);
				}
			} catch (err) {
				console.debug("Error fetching metrics from /health:", err);
				setNodeStatus("disconnected");
				setRetryCount((prev) => prev + 1);
			}

			if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
				try {
					const { invoke } = await import("@tauri-apps/api/core");
					const met = await invoke<{
						cpu_percent: number;
						ram_used_gb: number;
						ram_total_gb: number;
					}>("get_realtime_metrics");
					if (met) setMetrics(met);
				} catch (err) {
					console.debug("Error fetching realtime metrics via Tauri:", err);
				}
			}

			try {
				const res = await authorizedFetch("/v1/memories?limit=1", {
					token: getToken(),
				});
				if (res.ok) {
					const data = await res.json();
					if (data.pagination?.total !== undefined) {
						setMemoryCount(data.pagination.total);
					}
				}
			} catch (err) {
				console.debug("Error fetching memories count:", err);
			}

			setInternalLoading(false);
		};

		void fetchMetrics();
		const metricsInterval = setInterval(fetchMetrics, 3000);

		let unlisten: (() => void) | undefined;
		if (isTauri) {
			import("@tauri-apps/api/event")
				.then(({ listen }) => {
					listen("new-notification", () => {
						void fetchMetrics();
					}).then((fn) => {
						unlisten = fn;
					});
				})
				.catch((err) => console.debug("Error listening for events:", err));
		}

		return () => {
			clearInterval(metricsInterval);
			if (unlisten) unlisten();
		};
	}, []);

	const handleTriggerSync = async () => {
		if (isSyncing) return;
		setIsSyncing(true);
		const startTime = performance.now();
		try {
			const token = getToken();
			const client = new ApiClient(token);
			await client.syncPush();
			await client.syncPull();

			const elapsed = Math.round(performance.now() - startTime);
			setSyncLatencyMs(elapsed);
			setLastSyncTime(new Date());

			if (typeof window !== "undefined" && window.dispatchEvent) {
				window.dispatchEvent(
					new CustomEvent("xavier-toast", {
						detail: {
							message: `Memory sync completed successfully (${elapsed}ms)`,
							type: "success",
						},
					}),
				);
			}
		} catch (err: unknown) {
			const msg = err instanceof Error ? err.message : "Sync operation failed";
			if (typeof window !== "undefined" && window.dispatchEvent) {
				window.dispatchEvent(
					new CustomEvent("xavier-error-toast", {
						detail: { message: `Sync failed: ${msg}`, type: "error" },
					}),
				);
			}
		} finally {
			setIsSyncing(false);
		}
	};

	const handleSaveRemoteUrl = (url: string | null) => {
		setRemoteUrl(url);
		const active = getRemoteUrl();
		setRemoteUrlState(active);
		setShowNodeModal(false);
	};

	const userLabel =
		(user as unknown as { name?: string; email?: string } | null)?.name ||
		(user as unknown as { email?: string } | null)?.email ||
		"Operator";
	const userInitials = userLabel
		.split(/[\s@._-]+/)
		.filter(Boolean)
		.slice(0, 2)
		.map((part) => part[0]?.toUpperCase() ?? "")
		.join("");

	const versionLabel =
		liveVersion ||
		(typeof __APP_VERSION__ !== "undefined" ? __APP_VERSION__ : "0.2.20");

	return (
		<>
			<header
				data-testid="top-status-bar"
				className="flex items-center justify-between w-full px-3 sm:px-6 h-[52px] shrink-0 border-b border-[var(--border-subtle)] bg-[var(--background)]/95 backdrop-blur-md z-40"
			>
				{/* Left: Mobile Drawer Toggle + Active View Title */}
				<div className="flex items-center gap-2.5 min-w-0">
					{onOpenMobileMenu && <MobileMenuTrigger onClick={onOpenMobileMenu} />}
					<span
						data-testid="header-view-title"
						className="text-[15px] font-semibold tracking-tight text-[var(--foreground)] truncate"
					>
						{activeTitle}
					</span>
				</div>

				{/* Right: At most 4 persistent controls on desktop */}
				<div
					data-testid="header-controls"
					className="flex items-center gap-2 sm:gap-2.5 shrink-0"
				>
					{/* 1. Live Node Connection Badge */}
					<button
						type="button"
						data-testid="header-node-badge"
						onClick={() => setShowNodeModal(true)}
						title={`Node: ${remoteUrl || "Local"} | Status: ${nodeStatus}${retryCount > 0 ? ` (Retries: ${retryCount})` : ""}`}
						aria-label="Node Connection Settings"
						className={`flex items-center gap-2 px-2.5 py-1 rounded-full border text-xs font-medium transition-colors cursor-pointer ${
							nodeStatus === "connected"
								? "bg-[var(--surface)] border-[var(--border-subtle)] text-[var(--foreground)] hover:bg-[var(--surface-hover)]"
								: "bg-amber-500/10 border-amber-500/40 text-amber-600 dark:text-amber-300 hover:bg-amber-500/15"
						}`}
					>
						<span
							className={`w-2 h-2 rounded-full shrink-0 ${
								nodeStatus === "connected"
									? "bg-emerald-500"
									: "bg-amber-500 animate-pulse"
							}`}
							aria-hidden="true"
						/>
						<span className="hidden sm:inline whitespace-nowrap">
							{remoteUrl ? "Remote Node" : "Local Node"} ·{" "}
							{nodeStatus === "connected"
								? "Connected"
								: retryCount > 0
									? `Retry #${retryCount}`
									: "Disconnected"}
						</span>
						<span className="sm:hidden whitespace-nowrap">
							{nodeStatus === "connected" ? "Connected" : "Offline"}
						</span>
					</button>

					{/* 2. System Health Button + Live Telemetry Popover */}
					<div className="relative" ref={healthContainerRef}>
						<button
							type="button"
							data-testid="header-health-btn"
							onClick={() => {
								setShowHealthPopover((prev) => !prev);
								setShowNotifications(false);
							}}
							aria-label="System Health"
							aria-expanded={showHealthPopover}
							title="System Health & Sync"
							className={`flex items-center gap-1.5 px-2.5 py-1 rounded-lg border text-xs font-medium transition-colors cursor-pointer ${
								showHealthPopover
									? "bg-[var(--surface-hover)] border-emerald-500/40 text-[var(--foreground)]"
									: "bg-[var(--surface-card)] border-[var(--border-subtle)] text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)]"
							}`}
						>
							{isLoading ? (
								<LoadingSpinner size={12} />
							) : (
								<Activity
									className="w-3.5 h-3.5 text-emerald-500 dark:text-emerald-400 shrink-0"
									aria-hidden="true"
								/>
							)}
							<span className="hidden sm:inline whitespace-nowrap">
								System Health
							</span>
						</button>

						<AnimatePresence>
							{showHealthPopover && (
								<motion.div
									data-testid="system-health-popover"
									initial={{ opacity: 0, y: 8, scale: 0.96 }}
									animate={{ opacity: 1, y: 0, scale: 1 }}
									exit={{ opacity: 0, y: 8, scale: 0.96 }}
									transition={{ duration: 0.14 }}
									className="absolute right-0 top-full mt-2 w-72 max-w-[calc(100vw-1.5rem)] bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] rounded-xl p-3.5 shadow-2xl z-[80] space-y-3"
								>
									<div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-2">
										<div className="flex items-center gap-2">
											<Activity className="w-3.5 h-3.5 text-emerald-500 dark:text-emerald-400" />
											<span className="text-xs font-semibold tracking-wide">
												System Health
											</span>
										</div>
										<div className="flex items-center gap-2">
											<span className="text-[10px] font-mono text-[var(--foreground-muted)]">
												Xavier {versionLabel}
											</span>
											<button
												type="button"
												onClick={() => setShowHealthPopover(false)}
												aria-label="Close system health"
												className="text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
											>
												<X className="w-3.5 h-3.5" aria-hidden="true" />
											</button>
										</div>
									</div>

									{/* Live CPU & RAM Telemetry */}
									<div className="grid grid-cols-2 gap-2">
										<div
											className="p-2.5 rounded-lg bg-[var(--surface)] border border-[var(--border-subtle)]"
											title={`CPU: ${Math.round(metrics.cpu_percent)}%`}
										>
											<div className="flex items-center gap-1.5 text-[10px] uppercase tracking-wider text-[var(--foreground-muted)] mb-1">
												<Activity className="w-3 h-3 text-emerald-500 dark:text-emerald-400" />
												<span>CPU</span>
											</div>
											<div className="text-sm font-mono font-semibold text-[var(--foreground)]">
												{isLoading
													? "Loading..."
													: `${Math.round(metrics.cpu_percent)}%`}
											</div>
										</div>

										<div
											className="p-2.5 rounded-lg bg-[var(--surface)] border border-[var(--border-subtle)]"
											title={`Memory: ${metrics.ram_used_gb.toFixed(1)}GB / ${metrics.ram_total_gb.toFixed(1)}GB`}
										>
											<div className="flex items-center gap-1.5 text-[10px] uppercase tracking-wider text-[var(--foreground-muted)] mb-1">
												<Database className="w-3 h-3 text-blue-500 dark:text-blue-400" />
												<span>RAM</span>
											</div>
											<div className="text-sm font-mono font-semibold text-[var(--foreground)]">
												{isLoading
													? "Loading..."
													: `${metrics.ram_used_gb.toFixed(1)} / ${metrics.ram_total_gb.toFixed(0)} GB`}
											</div>
										</div>
									</div>

									{/* Live Memory Sync Status & Trigger */}
									<div className="p-2.5 rounded-lg bg-[var(--surface)] border border-[var(--border-subtle)] space-y-2">
										<div className="flex items-center justify-between text-xs">
											<div className="flex items-center gap-1.5 font-medium text-[var(--foreground)]">
												<Wifi
													className={`w-3.5 h-3.5 text-cyan-500 dark:text-cyan-400 ${
														isSyncing ? "animate-pulse" : ""
													}`}
												/>
												<span>Memory Sync</span>
											</div>
											<span className="font-mono text-[11px] text-[var(--foreground-muted)]">
												{isSyncing
													? "Syncing..."
													: syncLatencyMs !== null
														? `${syncLatencyMs}ms`
														: "Idle"}
											</span>
										</div>

										{lastSyncTime && (
											<div className="flex items-center justify-between text-[11px] text-[var(--foreground-muted)] font-mono">
												<span>Last synced</span>
												<span>
													{lastSyncTime.toLocaleTimeString(undefined, {
														hour: "2-digit",
														minute: "2-digit",
														second: "2-digit",
													})}
												</span>
											</div>
										)}

										<button
											type="button"
											onClick={() => void handleTriggerSync()}
											disabled={isSyncing}
											aria-label="Sync Now"
											className="w-full py-1.5 px-3 bg-emerald-500/15 hover:bg-emerald-500/25 border border-emerald-500/30 text-emerald-600 dark:text-emerald-300 rounded-lg text-xs font-medium transition-colors flex items-center justify-center gap-1.5 disabled:opacity-50 cursor-pointer"
										>
											<RefreshCw
												className={`w-3.5 h-3.5 ${isSyncing ? "animate-spin" : ""}`}
												aria-hidden="true"
											/>
											<span>{isSyncing ? "Syncing..." : "Sync Now"}</span>
										</button>
									</div>

									{/* Founder Node Telemetry */}
									<button
										type="button"
										aria-label="Founder Node Telemetry HUD Card"
										onClick={() => {
											setShowFounderCard((prev) => !prev);
											setShowHealthPopover(false);
										}}
										className="w-full py-1.5 px-3 bg-[var(--surface)] hover:bg-[var(--surface-hover)] border border-[var(--border-subtle)] text-[var(--foreground)] rounded-lg text-xs font-medium transition-colors flex items-center justify-center gap-1.5 cursor-pointer"
									>
										<ShieldCheck
											className="w-3.5 h-3.5 text-emerald-500 dark:text-emerald-400"
											aria-hidden="true"
										/>
										<span>Founder Node Telemetry</span>
									</button>
								</motion.div>
							)}
						</AnimatePresence>

						<AnimatePresence>
							{showFounderCard && (
								<motion.div
									initial={{ opacity: 0, y: 8, scale: 0.96 }}
									animate={{ opacity: 1, y: 0, scale: 1 }}
									exit={{ opacity: 0, y: 8, scale: 0.96 }}
									transition={{ duration: 0.14 }}
									className="absolute right-0 top-full mt-2 w-80 max-w-[calc(100vw-1.5rem)] z-[80]"
								>
									<FounderNodeStatusCard
										onClose={() => setShowFounderCard(false)}
									/>
								</motion.div>
							)}
						</AnimatePresence>
					</div>

					{/* 3. Notifications Bell */}
					<div className="relative" ref={notificationsContainerRef}>
						<button
							type="button"
							data-testid="header-notifications-btn"
							onClick={() => {
								setShowNotifications((prev) => !prev);
								setShowHealthPopover(false);
							}}
							aria-label="Notifications"
							aria-expanded={showNotifications}
							title={`${memoryCount} Memories | ${streamUnreadCount} Unread`}
							className="relative flex items-center justify-center w-8 h-8 rounded-lg text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
						>
							<Bell className="w-4 h-4" aria-hidden="true" />
							{streamUnreadCount > 0 && (
								<span className="absolute top-0.5 right-0.5 bg-red-500 text-white text-[9px] font-bold px-1 rounded-full min-w-[14px] leading-[14px] text-center">
									{streamUnreadCount > 9 ? "9+" : streamUnreadCount}
								</span>
							)}
						</button>

						<AnimatePresence>
							{showNotifications && (
								<NotificationsDropdown
									onClose={() => setShowNotifications(false)}
								/>
							)}
						</AnimatePresence>
					</div>

					{/* 4. User Avatar / Account Trigger */}
					{onOpenConfig && (
						<button
							type="button"
							data-testid="header-account-btn"
							onClick={() => onOpenConfig("account")}
							aria-label="Account settings"
							title={`${userLabel} — Account settings`}
							className="flex items-center justify-center w-7 h-7 rounded-full bg-[var(--surface-card)] border border-[var(--border-subtle)] hover:border-emerald-500/40 text-[var(--foreground)] text-[11px] font-semibold transition-colors cursor-pointer shrink-0"
						>
							{userInitials ? (
								<span aria-hidden="true">{userInitials}</span>
							) : (
								<User className="w-3.5 h-3.5" aria-hidden="true" />
							)}
						</button>
					)}
				</div>
			</header>

			{/* Node Connection Modal Overlay */}
			<NodeConnectionModal
				isOpen={showNodeModal}
				onClose={() => setShowNodeModal(false)}
				nodeStatus={nodeStatus}
				retryCount={retryCount}
				remoteUrl={remoteUrl}
				onSaveRemoteUrl={handleSaveRemoteUrl}
			/>
		</>
	);
});
