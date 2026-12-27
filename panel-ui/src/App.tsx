import { Brain, FlaskConical, MessageSquare, Zap } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { authorizedFetch, getApiUrl } from "./api/client";
import { useAuthStore } from "./auth/AuthProvider";
import { BackupCodesPage } from "./auth/BackupCodesPage";
import { LoginPage } from "./auth/LoginPage";
import { MasterKeyPage } from "./auth/MasterKeyPage";
import { RecoveryPage } from "./auth/RecoveryPage";
import { RegisterPage } from "./auth/RegisterPage";
import { TwoFactorSetup } from "./auth/TwoFactorSetup";
import { Brain2VramDashboard } from "./components/Brain2/Brain2VramDashboard";
import ChatHistory from "./components/ChatHistory";
import ChatThreadSwitcher from "./components/ChatThreadSwitcher";
import ConfigModal, { type MainTab } from "./components/ConfigModal";
import DraggableWidget from "./components/DraggableWidget";
import InputArea from "./components/InputArea";
import { MeshHubView } from "./components/Mesh/MeshHubView";
import { OnboardingFlow } from "./components/Onboarding/OnboardingFlow";
import { SecurityReminderBanner } from "./components/Onboarding/SecurityReminderBanner";
import ParticleBackground from "./components/ParticleBackground";
import { PureRagView } from "./components/PureRag/PureRagView";
import SystemAlertBanner from "./components/SystemAlertBanner";
import { AgentResponderSelect } from "./components/Telecom/AgentResponderSelect";
import DirectChatView from "./components/Telecom/DirectChatView";
import GroupRoomView from "./components/Telecom/GroupRoomView";
import TelecomAuditTrailView from "./components/Telecom/TelecomAuditTrailView";
import TelecomHubView from "./components/Telecom/TelecomHubView";
import TopStatusBar from "./components/TopStatusBar";
import ErrorToast from "./components/ui/ErrorToast";
import WalletView from "./components/WalletView";
import { XavierLandingView } from "./components/XavierLandingView";
import { isXavierCloudHostname } from "./config/cloud";
import { initialBookmarks } from "./data";
import { TrainingStudioView } from "./features/training-studio/TrainingStudioView";
import { loadBuildFeatures, useFeature } from "./lib/buildFeatures";
import { ThemeProvider } from "./lib/theme/theme-provider";
import { MalocaView } from "./maloca";
import type {
	BackendGraphData,
	Bookmark,
	BookmarkArtifact,
	CanvasWidget,
	GraphData,
	PanelChatResponse,
	PanelMessage,
	ThreadDetail,
	ThreadSummary,
	Widget,
} from "./types";
import { EMPTY_ROADMAP_GRAPH, normalizeGraphData } from "./utils/roadmapGraph";

type RoadmapGraphMeta = {
	id: string;
	name: string;
	created_at: string;
};

const DEFAULT_GRAPH_META: RoadmapGraphMeta = {
	id: "default",
	name: "Workspace roadmap",
	created_at: new Date(0).toISOString(),
};

const STARTER_PROMPTS = [
	"Summarize workspace architecture",
	"Check recent memory notes",
	"Review active roadmap tasks",
] as const;

/** Backend stores messages with a `content` field; the panel expects `plain_text`. */
function normalizeMessage(msg: unknown): PanelMessage {
	const m = msg as Record<string, unknown>;
	return {
		...(m as PanelMessage),
		plain_text:
			(m.plain_text as string | undefined) ??
			(m.content as string | undefined) ??
			"",
	};
}

function AppContent() {
	const { token, isAuthenticated, isVerifyingSession } = useAuthStore();
	const [hash, setHash] = useState(window.location.hash);
	const hasTraining = useFeature("experimental-training");
	const hasTelecom = useFeature("experimental-telecom");
	const [selectedThreadId, setSelectedThreadId] = useState<string | null>(null);
	const [threads, setThreads] = useState<ThreadSummary[]>([]);
	const [messages, setMessages] = useState<PanelMessage[]>([]);
	const [health, setHealth] = useState("checking");
	const [healthAlertDismissed, setHealthAlertDismissed] = useState(false);
	const [_isLoading, setIsLoading] = useState(false);
	const [toastError, setToastError] = useState<string | null>(null);

	const isTauri =
		typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

	const systemAlerts = useMemo(() => {
		if (isTauri || health !== "offline" || healthAlertDismissed) return [];
		return [
			{
				id: "health-offline",
				level: "error",
				message: "Daemon offline — Unable to reach Xavier health endpoint",
				component: "Daemon",
				created_at: new Date().toISOString(),
				retryLabel: "Retry",
			},
		];
	}, [isTauri, health, healthAlertDismissed]);

	const [streamingMessageId, setStreamingMessageId] = useState<string | null>(
		null,
	);

	const [bookmarks, setBookmarks] = useState<Bookmark[]>([]);
	const [widgets, setWidgets] = useState<CanvasWidget[]>([]);
	const [graphData, setGraphData] = useState<GraphData>(EMPTY_ROADMAP_GRAPH);
	const [graphMeta, setGraphMeta] =
		useState<RoadmapGraphMeta>(DEFAULT_GRAPH_META);
	const graphMetaRef = useRef(graphMeta);
	const graphSaveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

	const [activeTopTab, setActiveTopTab] = useState<
		"chat" | "purerag" | "brain2" | "studio"
	>(() => {
		if (typeof window !== "undefined") {
			const params = new URLSearchParams(
				window.location.search || window.location.hash.split("?")[1] || "",
			);
			const tabParam = params.get("tab");
			if (
				tabParam === "brain2" ||
				tabParam === "purerag" ||
				tabParam === "chat" ||
				tabParam === "studio"
			)
				return tabParam;
			const saved = localStorage.getItem("xavier_active_top_tab");
			if (
				saved === "chat" ||
				saved === "purerag" ||
				saved === "brain2" ||
				saved === "studio"
			)
				return saved;
		}
		return "chat";
	});

	const handleSelectTopTab = useCallback(
		(tab: "chat" | "purerag" | "brain2" | "studio") => {
			setActiveTopTab(tab);
			if (typeof window !== "undefined") {
				localStorage.setItem("xavier_active_top_tab", tab);
			}
		},
		[],
	);
	const [hasConfig, setHasConfig] = useState(true);

	const [isConfigOpen, setIsConfigOpen] = useState(false);
	const [configModalTab, setConfigModalTab] = useState<MainTab>("appearance");
	const [showOnboarding, setShowOnboarding] = useState(() => {
		if (typeof window === "undefined") return false;
		const isCloud =
			isXavierCloudHostname(window.location.hostname) ||
			window.location.hash.startsWith("#/session");
		if (isCloud) return false;
		return !localStorage.getItem("xavier_onboarding_completed");
	});
	const [isSecurityBannerDismissed, setIsSecurityBannerDismissed] = useState(
		() => {
			if (typeof window === "undefined") return true;
			return (
				localStorage.getItem("xavier_security_onboarding_completed") === "true"
			);
		},
	);

	const api = useCallback(
		async <T,>(path: string, options?: RequestInit): Promise<T> => {
			const activeWorkspace =
				typeof localStorage !== "undefined"
					? localStorage.getItem("xavier_active_workspace") || "default"
					: "default";

			const response = await authorizedFetch(path, {
				...options,
				headers: {
					"Content-Type": "application/json",
					"X-Workspace-Id": activeWorkspace,
					...(options?.headers ?? {}),
				},
				token: token ?? "",
			});

			if (!response.ok) {
				throw new Error(await response.text());
			}
			return (await response.json()) as T;
		},
		[token],
	);

	useEffect(() => {
		void loadBuildFeatures();
	}, []);

	useEffect(() => {
		graphMetaRef.current = graphMeta;
	}, [graphMeta]);

	useEffect(() => {
		return () => {
			if (graphSaveTimerRef.current) {
				clearTimeout(graphSaveTimerRef.current);
			}
		};
	}, []);

	const loadPanelData = useCallback(
		async (currentToken: string) => {
			try {
				const [bookmarksData, _widgetsData, graphDataResult] =
					await Promise.all([
						api<Bookmark[]>("/panel/api/bookmarks"),
						api<Widget[]>("/panel/api/widgets").catch(() => []),
						api<BackendGraphData>("/panel/api/graph").catch(
							() => null as unknown as BackendGraphData,
						),
					]);
				setBookmarks(bookmarksData);
				if (graphDataResult) {
					const payload = graphDataResult.data as GraphData | undefined;
					const nodes = Array.isArray(payload?.nodes) ? payload.nodes : [];
					const links = Array.isArray(payload?.links) ? payload.links : [];
					setGraphData(normalizeGraphData({ nodes, links }));
					const meta: RoadmapGraphMeta = {
						id: graphDataResult.id || DEFAULT_GRAPH_META.id,
						name: graphDataResult.name || DEFAULT_GRAPH_META.name,
						created_at: graphDataResult.created_at || new Date().toISOString(),
					};
					setGraphMeta(meta);
					graphMetaRef.current = meta;
				} else {
					setGraphData(EMPTY_ROADMAP_GRAPH);
					setGraphMeta(DEFAULT_GRAPH_META);
					graphMetaRef.current = DEFAULT_GRAPH_META;
				}
			} catch (e) {
				console.warn("Failed to load panel state:", e);
			}
		},
		[api],
	);

	const activeThread = useMemo(
		() => threads.find((item) => item.id === selectedThreadId) ?? null,
		[selectedThreadId, threads],
	);

	const checkHealth = useCallback(async () => {
		try {
			const response = await fetch(getApiUrl("/health"));
			if (!response.ok) {
				throw new Error(`Health check failed (${response.status})`);
			}
			const data = await response.json();
			const nextStatus = data.status ?? (data.ok ? "ok" : "unknown");
			setHealth(nextStatus);
			if (nextStatus !== "offline") {
				setHealthAlertDismissed(false);
			}
		} catch {
			setHealth("offline");
			setHealthAlertDismissed(false);
		}
	}, []);

	useEffect(() => {
		void checkHealth();
	}, [checkHealth]);

	useEffect(() => {
		const checkNativeConfig = async () => {
			if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
				try {
					const { invoke } = await import("@tauri-apps/api/core");
					const configState = (await invoke("get_current_config_state")) as {
						has_openai: boolean;
						has_gemini: boolean;
					};
					setHasConfig(configState.has_openai || configState.has_gemini);
				} catch (e) {
					console.warn("Could not retrieve Xavier config", e);
				}
			} else {
				try {
					const currentToken = token ?? "";
					const res = await authorizedFetch("/v1/config/providers", {
						token: currentToken,
					});
					if (res.ok) {
						const _cfg = await res.json();
						setHasConfig(true);
					} else {
						setHasConfig(false);
					}
				} catch {
					setHasConfig(false);
				}
			}
		};
		void checkNativeConfig();
	}, [token]);

	useEffect(() => {
		if (typeof window === "undefined") return;
		const handleHashChange = () => setHash(window.location.hash);
		window.addEventListener("hashchange", handleHashChange);
		return () => window.removeEventListener("hashchange", handleHashChange);
	}, []);

	const openThread = useCallback(
		async (threadId: string, currentToken = token) => {
			if (!currentToken) return;
			try {
				setToastError(null);
				const response = await authorizedFetch(
					`/panel/api/threads/${threadId}`,
					{
						token: currentToken,
					},
				);
				if (!response.ok) throw new Error("Failed to load thread");
				const detail = (await response.json()) as ThreadDetail;
				setSelectedThreadId(threadId);
				setStreamingMessageId(null);
				setMessages(detail.messages.map(normalizeMessage));
			} catch (cause) {
				setToastError(
					cause instanceof Error ? cause.message : "Failed to open thread",
				);
			}
		},
		[token],
	);

	const loadThreads = useCallback(
		async (currentToken: string) => {
			try {
				setToastError(null);
				const response = await authorizedFetch("/panel/api/threads", {
					token: currentToken,
				});
				if (!response.ok) throw new Error("Token rejected by Xavier");
				const data = (await response.json()) as ThreadSummary[];
				setThreads(data);
				if (!selectedThreadId && data[0]) {
					void openThread(data[0].id, currentToken);
				}
			} catch (cause) {
				setToastError(
					cause instanceof Error ? cause.message : "Failed to load threads",
				);
			}
		},
		[openThread, selectedThreadId],
	);

	useEffect(() => {
		if (!token) return;
		void loadThreads(token);
		void loadPanelData(token);

		const handleWorkspaceChanged = () => {
			void loadThreads(token);
			void loadPanelData(token);
		};

		window.addEventListener("xavier:workspace-changed", handleWorkspaceChanged);
		return () => {
			window.removeEventListener(
				"xavier:workspace-changed",
				handleWorkspaceChanged,
			);
		};
	}, [token, loadThreads, loadPanelData]);

	const createThread = useCallback(async () => {
		try {
			setToastError(null);
			const thread = await api<ThreadSummary>("/panel/api/threads", {
				method: "POST",
				body: JSON.stringify({ title: "New Session" }),
			});
			setThreads((current) => [thread, ...current]);
			setSelectedThreadId(thread.id);
			setStreamingMessageId(null);
			setMessages([]);
		} catch (cause) {
			setToastError(
				cause instanceof Error ? cause.message : "Failed to create thread",
			);
		}
	}, [api]);

	const sendMessage = useCallback(
		async (draft: string) => {
			if (!draft.trim()) return;

			const tempId = Date.now().toString();
			const newUserMsg: PanelMessage = {
				id: tempId,
				role: "user",
				plain_text: draft,
				created_at: new Date().toISOString(),
			};

			if (!hasConfig) {
				setMessages((prev) => [
					...prev,
					newUserMsg,
					{
						id: `${tempId}_sys`,
						role: "assistant",
						plain_text:
							"⚠️ Sistema no configurado: No se detectaron proveedores de IA. Por favor, abre los ajustes y configura tu API Key de OpenAI o Gemini.",
						created_at: new Date().toISOString(),
					},
				]);
				return;
			}

			// Optimistic UI updates
			setMessages((prev) => [...prev, newUserMsg]);

			try {
				setIsLoading(true);
				setToastError(null);

				// Create thread if none exists
				let targetThreadId = selectedThreadId;
				if (!targetThreadId) {
					const thread = await api<ThreadSummary>("/panel/api/threads", {
						method: "POST",
						body: JSON.stringify({ title: draft.slice(0, 30) }),
					});
					setThreads((current) => [thread, ...current]);
					targetThreadId = thread.id;
					setSelectedThreadId(thread.id);
				}

				const payload = await api<PanelChatResponse>("/panel/api/chat", {
					method: "POST",
					body: JSON.stringify({
						thread_id: targetThreadId,
						message: draft,
					}),
				});

				setSelectedThreadId(payload.thread.id);
				const normalized = payload.messages.map(normalizeMessage);
				setMessages(normalized);

				const lastMessage = normalized[normalized.length - 1];
				if (lastMessage?.role === "assistant") {
					setStreamingMessageId(lastMessage.id);
				}

				setThreads((current) => {
					const next = [
						payload.thread,
						...current.filter((item) => item.id !== payload.thread.id),
					];
					return next;
				});
			} catch (cause) {
				setToastError(
					cause instanceof Error ? cause.message : "Failed to send message",
				);
			} finally {
				setIsLoading(false);
			}
		},
		[api, hasConfig, selectedThreadId],
	);

	const handleStreamingComplete = useCallback((id: string) => {
		setStreamingMessageId((curr) => (curr === id ? null : curr));
	}, []);

	const handleOpenConfig = useCallback(() => {
		setConfigModalTab("appearance");
		setIsConfigOpen(true);
	}, []);

	const handleSystemMessage = useCallback((text: string) => {
		setMessages((prev) => [
			...prev,
			{
				id: `${Date.now().toString()}_sys`,
				role: "assistant",
				plain_text: text,
				created_at: new Date().toISOString(),
			},
		]);
	}, []);

	const handleCloseMaloca = useCallback(() => {
		window.location.hash = "";
	}, []);

	const handleCloseMesh = useCallback(() => {
		window.location.hash = "";
	}, []);

	const handleCompleteOnboarding = useCallback(() => {
		setShowOnboarding(false);
	}, []);

	const handleDismissSecurityBanner = useCallback(() => {
		try {
			localStorage.setItem("xavier_security_onboarding_completed", "true");
		} catch {
			// storage unavailable
		}
		setIsSecurityBannerDismissed(true);
	}, []);

	const handleSetup2FAFromBanner = useCallback(() => {
		try {
			localStorage.setItem("xavier_security_onboarding_completed", "true");
		} catch {
			// storage unavailable
		}
		setIsSecurityBannerDismissed(true);
		window.location.hash = "#/2fa/setup";
	}, []);

	const handleCloseConfig = useCallback(() => {
		setIsConfigOpen(false);
	}, []);

	const handleUpdateBookmark = useCallback((_updated: BookmarkArtifact) => {
		// For demo purposes, sync local state
	}, []);

	const handleUpdateGraphData = useCallback(
		(data: GraphData) => {
			const normalized = normalizeGraphData(data);
			setGraphData(normalized);

			if (graphSaveTimerRef.current) {
				clearTimeout(graphSaveTimerRef.current);
			}

			graphSaveTimerRef.current = setTimeout(async () => {
				const meta = graphMetaRef.current;
				try {
					await api("/panel/api/graph", {
						method: "POST",
						body: JSON.stringify({
							id: meta.id,
							name: meta.name,
							data: normalized,
							created_at: meta.created_at || new Date().toISOString(),
						}),
					});
				} catch (e) {
					console.warn("Failed to save roadmap graph:", e);
				}
			}, 400);
		},
		[api],
	);

	const handlePinArtifact = useCallback((artifact: BookmarkArtifact) => {
		setWidgets((prev) => {
			const newWidget: CanvasWidget = {
				id: `w_${Date.now()}`,
				artifact,
				position: { x: 50 + prev.length * 30, y: 50 + prev.length * 30 },
			};
			return [...prev, newWidget];
		});
		setIsConfigOpen(false);
	}, []);

	const handleRemoveWidget = useCallback((id: string) => {
		setWidgets((prev) => prev.filter((w) => w.id !== id));
	}, []);

	const handleUpdateWidgetPosition = useCallback(
		(id: string, x: number, y: number) => {
			setWidgets((prev) =>
				prev.map((w) => (w.id === id ? { ...w, position: { x, y } } : w)),
			);
		},
		[],
	);

	const isLandingDomain =
		typeof window !== "undefined" &&
		(window.location.hostname === "xavier.swal.network" ||
			window.location.hostname === "xavier.localhost" ||
			hash === "#/landing");

	if (
		isLandingDomain &&
		!isAuthenticated &&
		hash !== "#/login" &&
		hash !== "#/register"
	) {
		return <XavierLandingView />;
	}

	if (isTauri && health === "offline") {
		return (
			<div className="w-full h-screen bg-[#050505] flex items-center justify-center text-emerald-400 font-mono p-4 sm:p-6 md:p-8 relative">
				<div className="text-center max-w-md w-full glass-panel p-8 border border-white/10 rounded-2xl space-y-5 bg-black/60 backdrop-blur-xl">
					<div className="w-12 h-12 rounded-full bg-emerald-500/10 border border-emerald-500/30 flex items-center justify-center mx-auto text-emerald-400">
						<span className="text-xl">🌐</span>
					</div>
					<div>
						<h1 className="text-xl sm:text-2xl font-bold uppercase tracking-widest text-white mb-2">
							Xavier Node Connection
						</h1>
						<p className="opacity-70 text-xs sm:text-sm text-white/70 leading-relaxed">
							Connect to your local daemon (:8006), pair a remote SWAL node, or
							explore the memory console in browser mode.
						</p>
					</div>

					<div className="space-y-3 pt-2">
						<button
							type="button"
							onClick={() => setHealth("ok")}
							className="w-full py-2.5 px-4 bg-emerald-500/20 border border-emerald-500/40 text-emerald-300 hover:bg-emerald-500/30 transition-all uppercase text-xs tracking-wider rounded-lg font-bold cursor-pointer"
						>
							Enter Browser Sandbox Mode
						</button>
						<button
							type="button"
							onClick={() => window.location.reload()}
							className="w-full py-2.5 px-4 border border-white/10 text-white/70 hover:text-white hover:bg-white/5 transition-all uppercase text-xs tracking-wider rounded-lg font-mono cursor-pointer"
						>
							Retry Local Connection (:8006)
						</button>
					</div>

					<div className="text-[10px] text-white/40 pt-2 border-t border-white/5">
						Xavier Cloud Edge Runtime · SWAL Sovereign Mesh
					</div>
				</div>
			</div>
		);
	}

	if (!isAuthenticated && isVerifyingSession) {
		return (
			<div className="min-h-screen w-full flex items-center justify-center bg-background text-foreground font-mono text-xs tracking-wider">
				VERIFYING SESSION...
			</div>
		);
	}

	if (!isAuthenticated) {
		if (hash === "#/register") return <RegisterPage />;
		if (hash === "#/recovery") return <RecoveryPage />;
		return <LoginPage />;
	}

	// Auth-only routes
	if (hash === "#/2fa/setup") return <TwoFactorSetup />;
	if (hash === "#/2fa/backup") return <BackupCodesPage />;
	if (hash === "#/master-key") return <MasterKeyPage />;

	if (hash === "#/maloca" || hash.startsWith("#/maloca/")) {
		return <MalocaView onClose={handleCloseMaloca} />;
	}

	if (hash === "#/mesh" || hash.startsWith("#/mesh/")) {
		return <MeshHubView token={token || undefined} onClose={handleCloseMesh} />;
	}

	if (
		hasTelecom &&
		(hash === "#/telecom" || hash.startsWith("#/telecom/hub"))
	) {
		return (
			<TelecomHubView token={token || undefined} onClose={handleCloseMesh} />
		);
	}

	if (
		hasTelecom &&
		(hash === "#/telecom/audit-trail" ||
			hash.startsWith("#/telecom/audit-trail/"))
	) {
		// No telecom audit feed exists in the daemon yet, so start empty rather than
		// showing the component's demo events as if they were real security history.
		return (
			<div className="min-h-screen bg-slate-950 p-4 sm:p-6">
				<TelecomAuditTrailView
					token={token || undefined}
					initialEvents={[]}
					onClose={() => {
						window.location.hash = "#/telecom";
					}}
				/>
			</div>
		);
	}

	if (
		hasTelecom &&
		(hash === "#/telecom/direct" || hash.startsWith("#/telecom/direct/"))
	) {
		return <DirectChatView onBack={handleCloseMesh} />;
	}

	if (
		hasTelecom &&
		(hash === "#/telecom-group-room" ||
			hash.startsWith("#/telecom-group-room/"))
	) {
		return <GroupRoomView onClose={handleCloseMesh} />;
	}

	if (
		hasTelecom &&
		(hash === "#/telecom/agent-responder" ||
			hash.startsWith("#/telecom/agent-responder/"))
	) {
		return (
			<div className="p-8 max-w-xl mx-auto">
				<AgentResponderSelect />
			</div>
		);
	}

	if (hash === "#/wallet" || hash.startsWith("#/wallet/")) {
		return (
			<div className="fixed inset-0 z-50 bg-black/80 flex items-center justify-center p-4">
				<WalletView onClose={handleCloseMesh} />
			</div>
		);
	}

	// A saved or linked tab may point at a view this binary does not serve.
	const visibleTopTab =
		activeTopTab === "studio" && !hasTraining ? "chat" : activeTopTab;

	const isCloudSession =
		typeof window !== "undefined" &&
		(isXavierCloudHostname(window.location.hostname) ||
			hash.startsWith("#/session"));
	const onboardingCompleted =
		typeof window !== "undefined" &&
		localStorage.getItem("xavier_onboarding_completed") === "true";
	const securityOnboardingCompleted =
		typeof window !== "undefined" &&
		localStorage.getItem("xavier_security_onboarding_completed") === "true";
	const shouldShowOnboarding =
		showOnboarding && !onboardingCompleted && !isCloudSession;
	const shouldShowSecurityBanner =
		!isSecurityBannerDismissed &&
		!securityOnboardingCompleted &&
		!isCloudSession;

	return (
		<div className="relative w-full h-screen font-sans bg-[var(--background)] flex flex-col overflow-hidden text-[var(--foreground)] transition-colors duration-200">
			<ParticleBackground />
			<TopStatusBar
				isModalOpen={isConfigOpen}
				isLoading={_isLoading}
				onOpenConfig={handleOpenConfig}
			/>
			<ErrorToast message={toastError} onClose={() => setToastError(null)} />

			{/* Top Navigation Bar: Clean Cybernetic Header Flow */}
			<div className="w-full flex items-center justify-center mt-16 sm:mt-14 pb-2 px-3 sm:px-4 z-30 shrink-0">
				<div className="flex items-center gap-1 sm:gap-1.5 p-1 bg-[var(--surface-card)]/90 backdrop-blur-md rounded-xl border border-[var(--border-subtle)] shadow-md max-w-full overflow-x-auto no-scrollbar">
					<button
						type="button"
						data-testid="brain2-tab"
						onClick={() => handleSelectTopTab("brain2")}
						className={`flex items-center gap-1.5 sm:gap-2 px-3 sm:px-4 py-1.5 rounded-lg text-xs font-mono font-medium transition-all shrink-0 cursor-pointer ${
							visibleTopTab === "brain2"
								? "bg-emerald-500/20 text-emerald-600 dark:text-emerald-300 border border-emerald-500/40 shadow-xs"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
						}`}
					>
						<Brain className="w-3.5 h-3.5 text-emerald-500 dark:text-emerald-400 shrink-0" />
						<span className="truncate">Brain 2 VRAM</span>
					</button>
					<button
						type="button"
						data-testid="purerag-tab"
						onClick={() => handleSelectTopTab("purerag")}
						className={`flex items-center gap-1.5 sm:gap-2 px-3 sm:px-4 py-1.5 rounded-lg text-xs font-mono font-medium transition-all shrink-0 cursor-pointer ${
							visibleTopTab === "purerag"
								? "bg-emerald-500/20 text-emerald-600 dark:text-emerald-300 border border-emerald-500/40 shadow-xs"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
						}`}
					>
						<Zap className="w-3.5 h-3.5 text-emerald-500 dark:text-emerald-400 shrink-0" />
						<span className="truncate">PURERAG</span>
					</button>
					{hasTraining && (
						<button
							type="button"
							data-testid="studio-tab"
							onClick={() => handleSelectTopTab("studio")}
							className={`flex items-center gap-1.5 sm:gap-2 px-3 sm:px-4 py-1.5 rounded-lg text-xs font-mono font-medium transition-all shrink-0 cursor-pointer ${
								visibleTopTab === "studio"
									? "bg-orange-500/20 text-orange-600 dark:text-orange-300 border border-orange-500/40 shadow-xs"
									: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
							}`}
						>
							<FlaskConical className="w-3.5 h-3.5 text-orange-500 dark:text-orange-400 shrink-0" />
							<span className="truncate">Training Studio</span>
						</button>
					)}
					<button
						type="button"
						data-testid="chat-tab"
						onClick={() => handleSelectTopTab("chat")}
						className={`flex items-center gap-1.5 sm:gap-2 px-3 sm:px-4 py-1.5 rounded-lg text-xs font-mono font-medium transition-all shrink-0 cursor-pointer ${
							visibleTopTab === "chat"
								? "bg-[var(--surface)] dark:bg-white/15 text-[var(--foreground)] border border-[var(--border-subtle)] dark:border-white/20 shadow-xs"
								: "text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] border border-transparent"
						}`}
					>
						<MessageSquare className="w-3.5 h-3.5 text-[var(--foreground-muted)] dark:text-slate-300 shrink-0" />
						<span className="truncate">Chat</span>
					</button>
				</div>
			</div>

			{shouldShowSecurityBanner && (
				<SecurityReminderBanner
					health={health}
					onSetup2FA={handleSetup2FAFromBanner}
					onDismiss={handleDismissSecurityBanner}
				/>
			)}

			<SystemAlertBanner
				alerts={systemAlerts}
				onDismiss={() => setHealthAlertDismissed(true)}
				onOpenConfig={handleOpenConfig}
				onRetry={() => void checkHealth()}
			/>

			{/* Pinned Widgets Layer */}
			<div className="absolute inset-0 pointer-events-none z-20">
				<AnimatePresence>
					{widgets.map((widget) => (
						<DraggableWidget
							key={widget.id}
							widget={widget}
							onRemove={handleRemoveWidget}
							onUpdatePosition={handleUpdateWidgetPosition}
						/>
					))}
				</AnimatePresence>
			</div>

			{/* Modal Layer: Accessible from both Chat and PURERAG */}
			<AnimatePresence mode="wait">
				{isConfigOpen && (
					<motion.div
						initial={{ opacity: 0 }}
						animate={{ opacity: 1 }}
						exit={{ opacity: 0 }}
						className="fixed inset-0 z-[80] flex items-center justify-center bg-black/60 backdrop-blur-sm p-2 sm:p-4 md:p-6"
					>
						<ConfigModal
							key="modal"
							initialTab={configModalTab}
							onClose={handleCloseConfig}
							graphData={graphData}
							onUpdateGraphData={handleUpdateGraphData}
							bookmarks={
								bookmarks.length > 0
									? (bookmarks as unknown as BookmarkArtifact[])
									: initialBookmarks
							}
							onPinArtifact={handlePinArtifact}
							onUpdateBookmark={handleUpdateBookmark}
							token={token || undefined}
						/>
					</motion.div>
				)}
			</AnimatePresence>

			{/* Main Content Area */}
			{visibleTopTab === "brain2" ? (
				<main className="flex-1 w-full relative z-20 overflow-y-auto px-2 sm:px-4 md:px-8">
					<Brain2VramDashboard token={token || undefined} />
				</main>
			) : visibleTopTab === "purerag" ? (
				<main className="flex-1 w-full relative z-20 overflow-y-auto px-2 sm:px-4 md:px-8">
					<PureRagView
						token={token || undefined}
						onNavigateToGraph={(_nodeId, _nodeTitle) => {
							setConfigModalTab("graph");
							setIsConfigOpen(true);
						}}
					/>
				</main>
			) : visibleTopTab === "studio" ? (
				<main className="flex-1 w-full relative z-20 overflow-y-auto px-2 sm:px-4 md:px-8">
					<TrainingStudioView token={token || undefined} />
				</main>
			) : (
				<div className="flex-1 w-full relative flex flex-col min-h-0">
					<ChatThreadSwitcher
						threads={threads}
						selectedThreadId={selectedThreadId}
						activeThread={activeThread}
						onSelectThread={(threadId) => void openThread(threadId)}
						onCreateThread={() => void createThread()}
						isLoading={_isLoading}
					/>

					<div className="flex-1 w-full relative min-h-0">
						<main className="h-full w-full flex items-center justify-center relative pb-24 sm:pb-28 z-10 px-4">
							{messages.length === 0 && !_isLoading && (
								<section
									className="w-full max-w-2xl mx-auto flex flex-col items-center justify-center text-center px-4 py-8"
									data-testid="chat-empty-state"
								>
									<h1 className="text-2xl font-semibold tracking-tight text-[var(--foreground)]">
										Start a session with Xavier
									</h1>
									<p className="text-sm text-[var(--foreground-muted)] mt-2 max-w-md">
										Select a recent thread or begin a new technical reasoning
										session below.
									</p>
									<div className="flex flex-wrap items-center justify-center gap-2.5 mt-6">
										{STARTER_PROMPTS.map((prompt) => (
											<button
												key={prompt}
												type="button"
												onClick={() => void sendMessage(prompt)}
												disabled={_isLoading}
												data-testid="starter-prompt-chip"
												className="px-3.5 py-2 rounded-xl bg-[var(--surface-card)]/90 border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] hover:border-[var(--accent)]/40 text-[var(--foreground-muted)] hover:text-[var(--foreground)] text-xs sm:text-sm transition-all duration-150 cursor-pointer active:scale-95 disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
											>
												{prompt}
											</button>
										))}
									</div>
								</section>
							)}
						</main>

						<ChatHistory
							messages={messages}
							streamingMessageId={streamingMessageId}
							isLoading={_isLoading}
							onStreamingComplete={handleStreamingComplete}
						/>

						<AnimatePresence>
							{!isConfigOpen && (
								<motion.div
									initial={{ opacity: 0, y: 20 }}
									animate={{ opacity: 1, y: 0 }}
									exit={{ opacity: 0, y: 20 }}
								>
									<InputArea
										onSendMessage={sendMessage}
										onOpenConfig={handleOpenConfig}
										onSystemMessage={handleSystemMessage}
										isLoading={_isLoading}
									/>
								</motion.div>
							)}
						</AnimatePresence>
					</div>
				</div>
			)}
			{shouldShowOnboarding && (
				<OnboardingFlow onComplete={handleCompleteOnboarding} />
			)}
		</div>
	);
}

export default function App() {
	return (
		<ThemeProvider defaultTheme="studio-dark" storageKey="vite-ui-theme">
			<AppContent />
		</ThemeProvider>
	);
}
