import { AnimatePresence, motion } from "motion/react";
import {
	lazy,
	Suspense,
	useCallback,
	useEffect,
	useMemo,
	useRef,
	useState,
} from "react";
import { authorizedFetch, getApiUrl } from "./api/client";
import { useAuthStore } from "./auth/AuthProvider";
import { BackupCodesPage } from "./auth/BackupCodesPage";
import { LoginPage } from "./auth/LoginPage";
import { MasterKeyPage } from "./auth/MasterKeyPage";
import { RecoveryPage } from "./auth/RecoveryPage";
import { RegisterPage } from "./auth/RegisterPage";
import { TwoFactorSetup } from "./auth/TwoFactorSetup";
import AppSidebar, {
	type CoreViewId,
	type NavViewId,
	VIEW_TITLES,
	type WorkspaceViewId,
} from "./components/AppSidebar";
import ChatHistory from "./components/ChatHistory";
import ChatThreadSwitcher from "./components/ChatThreadSwitcher";
import type { MainTab } from "./components/ConfigModal";
import DraggableWidget from "./components/DraggableWidget";
import InputArea from "./components/InputArea";
import { SecurityReminderBanner } from "./components/Onboarding/SecurityReminderBanner";
import ParticleBackground from "./components/ParticleBackground";
import SkipLink from "./components/SkipLink";
import SystemAlertBanner from "./components/SystemAlertBanner";
import TopStatusBar from "./components/TopStatusBar";
import ErrorToast from "./components/ui/ErrorToast";
import { XavierLandingView } from "./components/XavierLandingView";
import { isXavierCloudHostname } from "./config/cloud";
import { initialBookmarks } from "./data";
import { useDocumentTitle } from "./hooks/useDocumentTitle";
import { loadBuildFeatures, useFeature } from "./lib/buildFeatures";
import { ThemeProvider } from "./lib/theme/theme-provider";

const AgentsView = lazy(() => import("./components/AgentsView"));
const BookmarksView = lazy(() => import("./components/BookmarksView"));
const Brain2VramDashboard = lazy(() =>
	import("./components/Brain2/Brain2VramDashboard").then((m) => ({
		default: m.Brain2VramDashboard,
	})),
);
const ConfigModal = lazy(() => import("./components/ConfigModal"));
const MeshHubView = lazy(() =>
	import("./components/Mesh/MeshHubView").then((m) => ({
		default: m.MeshHubView,
	})),
);
const OnboardingFlow = lazy(() =>
	import("./components/Onboarding/OnboardingFlow").then((m) => ({
		default: m.OnboardingFlow,
	})),
);
const PureRagView = lazy(() =>
	import("./components/PureRag/PureRagView").then((m) => ({
		default: m.PureRagView,
	})),
);
const RoadmapGraphView = lazy(() => import("./components/RoadmapGraphView"));
const AgentResponderSelect = lazy(() =>
	import("./components/Telecom/AgentResponderSelect").then((m) => ({
		default: m.AgentResponderSelect,
	})),
);
const DirectChatView = lazy(
	() => import("./components/Telecom/DirectChatView"),
);
const GroupRoomView = lazy(() => import("./components/Telecom/GroupRoomView"));
const TelecomAuditTrailView = lazy(
	() => import("./components/Telecom/TelecomAuditTrailView"),
);
const TelecomHubView = lazy(
	() => import("./components/Telecom/TelecomHubView"),
);
const UsageMetricsPanel = lazy(() => import("./components/UsageMetricsPanel"));
const WalletView = lazy(() => import("./components/WalletView"));
const TrainingStudioView = lazy(() =>
	import("./features/training-studio/TrainingStudioView").then((m) => ({
		default: m.TrainingStudioView,
	})),
);
const MalocaView = lazy(() =>
	import("./maloca").then((m) => ({ default: m.MalocaView })),
);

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
	const [lastSucceededDraft, setLastSucceededDraft] = useState<{
		text: string;
		seq: number;
	} | null>(null);
	const selectedThreadIdRef = useRef<string | null>(selectedThreadId);
	const activeRequestControllerRef = useRef<AbortController | null>(null);

	useEffect(() => {
		selectedThreadIdRef.current = selectedThreadId;
	}, [selectedThreadId]);

	useEffect(() => {
		return () => {
			activeRequestControllerRef.current?.abort();
		};
	}, []);

	const [bookmarks, setBookmarks] = useState<Bookmark[]>([]);
	const [widgets, setWidgets] = useState<CanvasWidget[]>([]);
	const [graphData, setGraphData] = useState<GraphData>(EMPTY_ROADMAP_GRAPH);
	const [graphMeta, setGraphMeta] =
		useState<RoadmapGraphMeta>(DEFAULT_GRAPH_META);
	const graphMetaRef = useRef(graphMeta);
	const graphSaveTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

	const [activeTopTab, setActiveTopTab] = useState<
		CoreViewId | WorkspaceViewId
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

	const [sidebarCollapsed, setSidebarCollapsed] = useState(false);
	const [mobileSidebarOpen, setMobileSidebarOpen] = useState(false);
	const mainContentRef = useRef<HTMLDivElement>(null);

	const handleSelectView = useCallback((view: NavViewId) => {
		if (
			view === "maloca" ||
			view === "mesh" ||
			view === "wallet" ||
			view === "telecom"
		) {
			const targetHash = `#/${view}`;
			if (typeof window !== "undefined") {
				window.location.hash = targetHash;
			}
			setHash(targetHash);
			return;
		}

		if (typeof window !== "undefined" && window.location.hash) {
			window.location.hash = "";
		}
		setHash("");
		setActiveTopTab(view);
		if (
			typeof window !== "undefined" &&
			(view === "chat" ||
				view === "purerag" ||
				view === "brain2" ||
				view === "studio")
		) {
			localStorage.setItem("xavier_active_top_tab", view);
		}
	}, []);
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
			if (response.status === 204) {
				return undefined as T;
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
		async (threadId: string) => {
			if (!token) return;
			try {
				setToastError(null);
				const detail = await api<ThreadDetail>(
					`/panel/api/threads/${threadId}`,
				);
				selectedThreadIdRef.current = threadId;
				setSelectedThreadId(threadId);
				setStreamingMessageId(null);
				setMessages(detail.messages.map(normalizeMessage));
			} catch (cause) {
				setToastError(
					cause instanceof Error ? cause.message : "Failed to open thread",
				);
			}
		},
		[api, token],
	);

	const loadThreads = useCallback(
		async (options?: { forceSelectFirst?: boolean }) => {
			if (!token) return;
			try {
				setToastError(null);
				const data = await api<ThreadSummary[]>("/panel/api/threads");
				setThreads(data);
				if (
					(options?.forceSelectFirst || !selectedThreadIdRef.current) &&
					data[0]
				) {
					void openThread(data[0].id);
				}
			} catch (cause) {
				setToastError(
					cause instanceof Error ? cause.message : "Failed to load threads",
				);
			}
		},
		[api, openThread, token],
	);

	useEffect(() => {
		if (!token) return;
		void loadThreads();
		void loadPanelData(token);

		const handleWorkspaceChanged = () => {
			activeRequestControllerRef.current?.abort();
			activeRequestControllerRef.current = null;
			selectedThreadIdRef.current = null;
			setSelectedThreadId(null);
			setMessages([]);
			setThreads([]);
			setStreamingMessageId(null);
			setIsLoading(false);
			void loadThreads({ forceSelectFirst: true });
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
			selectedThreadIdRef.current = thread.id;
			setSelectedThreadId(thread.id);
			setStreamingMessageId(null);
			setMessages([]);
		} catch (cause) {
			setToastError(
				cause instanceof Error ? cause.message : "Failed to create thread",
			);
		}
	}, [api]);

	const deleteThread = useCallback(
		async (threadId: string) => {
			try {
				setToastError(null);
				await api<void>(`/panel/api/threads/${threadId}`, {
					method: "DELETE",
				});
				setThreads((current) => current.filter((item) => item.id !== threadId));
				if (selectedThreadIdRef.current === threadId) {
					selectedThreadIdRef.current = null;
					setSelectedThreadId(null);
					setStreamingMessageId(null);
					setMessages([]);
				}
			} catch (cause) {
				setToastError(
					cause instanceof Error ? cause.message : "Failed to delete thread",
				);
			}
		},
		[api],
	);

	const sendMessage = useCallback(
		async (
			draft: string,
			options?: { retryMessageId?: string },
		): Promise<boolean> => {
			if (!draft.trim()) return false;

			const optimisticId = options?.retryMessageId ?? Date.now().toString();
			const newUserMsg: PanelMessage = {
				id: optimisticId,
				role: "user",
				plain_text: draft,
				created_at: new Date().toISOString(),
				status: "sending",
			};

			if (!hasConfig) {
				setMessages((prev) => [
					...prev,
					{ ...newUserMsg, status: "sent" },
					{
						id: `${optimisticId}_sys`,
						role: "assistant",
						plain_text:
							"⚠️ Sistema no configurado: No se detectaron proveedores de IA. Por favor, abre los ajustes y configura tu API Key de OpenAI o Gemini.",
						created_at: new Date().toISOString(),
					},
				]);
				return true;
			}

			// Abort any previous in-flight request before starting a new one
			activeRequestControllerRef.current?.abort();
			const controller = new AbortController();
			activeRequestControllerRef.current = controller;

			// Optimistic UI updates (in-place when retrying a failed message)
			if (options?.retryMessageId) {
				setMessages((prev) =>
					prev.map((m) =>
						m.id === options.retryMessageId
							? { ...m, status: "sending", error: undefined }
							: m,
					),
				);
			} else {
				setMessages((prev) => [...prev, newUserMsg]);
			}

			try {
				setIsLoading(true);
				setToastError(null);

				// Create thread if none exists
				let targetThreadId = selectedThreadIdRef.current;
				if (!targetThreadId) {
					const thread = await api<ThreadSummary>("/panel/api/threads", {
						method: "POST",
						body: JSON.stringify({ title: draft.slice(0, 30) }),
						signal: controller.signal,
					});
					setThreads((current) => [thread, ...current]);
					targetThreadId = thread.id;
					selectedThreadIdRef.current = thread.id;
					setSelectedThreadId(thread.id);
				}

				const payload = await api<PanelChatResponse>("/panel/api/chat", {
					method: "POST",
					body: JSON.stringify({
						thread_id: targetThreadId,
						message: draft,
					}),
					signal: controller.signal,
				});

				selectedThreadIdRef.current = payload.thread.id;
				setSelectedThreadId(payload.thread.id);
				const normalized = payload.messages.map(normalizeMessage);
				setMessages(normalized);
				setStreamingMessageId(null);
				setLastSucceededDraft((prev) => ({
					text: draft,
					seq: (prev?.seq ?? 0) + 1,
				}));

				setThreads((current) => {
					const next = [
						payload.thread,
						...current.filter((item) => item.id !== payload.thread.id),
					];
					return next;
				});
				return true;
			} catch (cause) {
				const isAbort =
					(cause instanceof DOMException && cause.name === "AbortError") ||
					(cause instanceof Error && cause.name === "AbortError");
				if (isAbort) {
					if (!options?.retryMessageId) {
						setMessages((prev) => prev.filter((m) => m.id !== optimisticId));
					} else {
						setMessages((prev) =>
							prev.map((m) =>
								m.id === optimisticId
									? { ...m, status: "failed", error: "Request cancelled" }
									: m,
							),
						);
					}
					return false;
				}

				const errorMessage =
					cause instanceof Error ? cause.message : "Failed to send message";
				setMessages((prev) =>
					prev.map((m) =>
						m.id === optimisticId
							? { ...m, status: "failed", error: errorMessage }
							: m,
					),
				);
				setToastError(errorMessage);
				return false;
			} finally {
				if (activeRequestControllerRef.current === controller) {
					activeRequestControllerRef.current = null;
					setIsLoading(false);
				}
			}
		},
		[api, hasConfig],
	);

	const handleStopRequest = useCallback(() => {
		activeRequestControllerRef.current?.abort();
		activeRequestControllerRef.current = null;
		setIsLoading(false);
	}, []);

	const handleRetryMessage = useCallback(
		(messageId: string) => {
			const failedMsg = messages.find((m) => m.id === messageId);
			if (!failedMsg) return;
			void sendMessage(failedMsg.plain_text, { retryMessageId: messageId });
		},
		[messages, sendMessage],
	);

	const handleDismissFailedMessage = useCallback((messageId: string) => {
		setMessages((prev) => prev.filter((m) => m.id !== messageId));
	}, []);

	const handleRegenerateMessage = useCallback(
		(assistantMessageId: string) => {
			const idx = messages.findIndex((m) => m.id === assistantMessageId);
			if (idx <= 0) return;
			for (let i = idx - 1; i >= 0; i -= 1) {
				if (messages[i].role === "user" && messages[i].plain_text.trim()) {
					void sendMessage(messages[i].plain_text);
					return;
				}
			}
		},
		[messages, sendMessage],
	);

	const handleStreamingComplete = useCallback((id: string) => {
		setStreamingMessageId((curr) => (curr === id ? null : curr));
	}, []);

	const handleOpenConfig = useCallback((tab: MainTab = "appearance") => {
		setConfigModalTab(tab);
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
		setHash("");
	}, []);

	const handleCloseMesh = useCallback(() => {
		window.location.hash = "";
		setHash("");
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

	const isMalocaRoute = hash === "#/maloca" || hash.startsWith("#/maloca/");
	const isMeshRoute = hash === "#/mesh" || hash.startsWith("#/mesh/");
	const isWalletRoute = hash === "#/wallet" || hash.startsWith("#/wallet/");
	const isTelecomHubRoute =
		hasTelecom && (hash === "#/telecom" || hash.startsWith("#/telecom/hub"));
	const isTelecomAuditRoute =
		hasTelecom &&
		(hash === "#/telecom/audit-trail" ||
			hash.startsWith("#/telecom/audit-trail/"));
	const isTelecomDirectRoute =
		hasTelecom &&
		(hash === "#/telecom/direct" || hash.startsWith("#/telecom/direct/"));
	const isTelecomGroupRoute =
		hasTelecom &&
		(hash === "#/telecom-group-room" ||
			hash.startsWith("#/telecom-group-room/"));
	const isTelecomResponderRoute =
		hasTelecom &&
		(hash === "#/telecom/agent-responder" ||
			hash.startsWith("#/telecom/agent-responder/"));
	const isAnyTelecomRoute =
		isTelecomHubRoute ||
		isTelecomAuditRoute ||
		isTelecomDirectRoute ||
		isTelecomGroupRoute ||
		isTelecomResponderRoute;

	// A saved or linked tab may point at a view this binary does not serve.
	const visibleTopTab: CoreViewId | WorkspaceViewId =
		activeTopTab === "studio" && !hasTraining ? "chat" : activeTopTab;

	const activeNavView: NavViewId = isMalocaRoute
		? "maloca"
		: isMeshRoute
			? "mesh"
			: isWalletRoute
				? "wallet"
				: isAnyTelecomRoute
					? "telecom"
					: visibleTopTab;

	const activeViewTitle = VIEW_TITLES[activeNavView];

	const pageTitle = (() => {
		if (
			isLandingDomain &&
			!isAuthenticated &&
			hash !== "#/login" &&
			hash !== "#/register"
		) {
			return "Welcome";
		}
		if (isTauri && health === "offline") {
			return "Node Connection";
		}
		if (!isAuthenticated && isVerifyingSession) {
			return "Verifying Session";
		}
		if (!isAuthenticated) {
			if (hash === "#/register") return "Create Account";
			if (hash === "#/recovery") return "Account Recovery";
			return "Sign In";
		}
		if (hash === "#/2fa/setup") return "Two-Factor Setup";
		if (hash === "#/2fa/backup") return "Backup Codes";
		if (hash === "#/master-key") return "Master Key";
		return activeViewTitle;
	})();

	useDocumentTitle(pageTitle);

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
		<div className="relative w-full h-screen font-sans bg-[var(--background)] flex flex-row overflow-hidden text-[var(--foreground)] transition-colors duration-200">
			<SkipLink />
			<ParticleBackground />
			<ErrorToast message={toastError} onClose={() => setToastError(null)} />

			{/* Unified Left Navigation Sidebar */}
			<AppSidebar
				activeView={activeNavView}
				onSelectView={handleSelectView}
				onOpenSettings={() => handleOpenConfig("appearance")}
				hasTraining={hasTraining}
				hasTelecom={hasTelecom}
				collapsed={sidebarCollapsed}
				onToggleCollapse={() => setSidebarCollapsed((prev) => !prev)}
				mobileOpen={mobileSidebarOpen}
				onCloseMobile={() => setMobileSidebarOpen(false)}
			/>

			{/* Right Main Column: Slim Header + Bounded Content Area */}
			<div className="flex flex-col flex-1 min-w-0 h-full overflow-hidden relative z-10 bg-[var(--background)]">
				<TopStatusBar
					activeTitle={activeViewTitle}
					isModalOpen={isConfigOpen}
					isLoading={_isLoading}
					onOpenConfig={handleOpenConfig}
					onOpenMobileMenu={() => setMobileSidebarOpen(true)}
				/>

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
					onOpenConfig={() => handleOpenConfig("appearance")}
					onRetry={() => void checkHealth()}
				/>

				{/* Main Content Area (also bounds DraggableWidget overlays) */}
				<div
					ref={mainContentRef}
					data-testid="main-content-area"
					className="flex-1 w-full relative min-h-0 flex flex-col overflow-hidden"
				>
					{/* Pinned Widgets Layer — bounded strictly inside main content area */}
					<div className="absolute inset-0 pointer-events-none z-30 overflow-hidden">
						<AnimatePresence>
							{widgets.map((widget) => (
								<DraggableWidget
									key={widget.id}
									widget={widget}
									onRemove={handleRemoveWidget}
									onUpdatePosition={handleUpdateWidgetPosition}
									dragConstraints={mainContentRef}
								/>
							))}
						</AnimatePresence>
					</div>

					{/* Active View Content */}
					<Suspense
						fallback={
							<div className="flex-1 w-full flex items-center justify-center text-xs font-mono text-[var(--foreground-muted)]">
								Loading view…
							</div>
						}
					>
					{isMalocaRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative min-h-0 overflow-hidden outline-none"
						>
							<MalocaView onClose={handleCloseMaloca} />
						</main>
					) : isMeshRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative min-h-0 overflow-hidden outline-none"
						>
							<MeshHubView
								embedded
								token={token || undefined}
								onClose={handleCloseMesh}
							/>
						</main>
					) : isTelecomHubRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative min-h-0 overflow-hidden outline-none"
						>
							<TelecomHubView
								embedded
								token={token || undefined}
								onClose={handleCloseMesh}
							/>
						</main>
					) : isTelecomAuditRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative overflow-y-auto outline-none"
						>
							<div className="min-h-full w-full bg-slate-950 p-4 sm:p-6">
								<TelecomAuditTrailView
									token={token || undefined}
									initialEvents={[]}
									onClose={() => {
										window.location.hash = "#/telecom";
									}}
								/>
							</div>
						</main>
					) : isTelecomDirectRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative min-h-0 overflow-hidden outline-none"
						>
							<DirectChatView onBack={handleCloseMesh} />
						</main>
					) : isTelecomGroupRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative min-h-0 overflow-hidden outline-none"
						>
							<GroupRoomView onClose={handleCloseMesh} />
						</main>
					) : isTelecomResponderRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative overflow-y-auto p-6 sm:p-8 max-w-xl mx-auto outline-none"
						>
							<AgentResponderSelect />
						</main>
					) : isWalletRoute ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative overflow-y-auto p-4 sm:p-6 flex items-start justify-center outline-none"
						>
							<WalletView onClose={handleCloseMesh} />
						</main>
					) : visibleTopTab === "brain2" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 overflow-y-auto px-2 sm:px-4 md:px-8 outline-none"
						>
							<Brain2VramDashboard token={token || undefined} />
						</main>
					) : visibleTopTab === "purerag" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 overflow-y-auto px-2 sm:px-4 md:px-8 outline-none"
						>
							<PureRagView
								token={token || undefined}
								onNavigateToGraph={(_nodeId, _nodeTitle) => {
									handleSelectView("roadmap");
								}}
							/>
						</main>
					) : visibleTopTab === "studio" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 overflow-y-auto px-2 sm:px-4 md:px-8 outline-none"
						>
							<TrainingStudioView token={token || undefined} />
						</main>
					) : visibleTopTab === "roadmap" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 min-h-0 overflow-hidden outline-none"
						>
							<RoadmapGraphView
								graphData={graphData}
								onUpdateGraphData={handleUpdateGraphData}
								token={token || undefined}
							/>
						</main>
					) : visibleTopTab === "artifacts" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 min-h-0 overflow-hidden outline-none"
						>
							<BookmarksView
								bookmarks={
									bookmarks.length > 0
										? (bookmarks as unknown as BookmarkArtifact[])
										: initialBookmarks
								}
								onPinArtifact={handlePinArtifact}
								onUpdateBookmark={handleUpdateBookmark}
							/>
						</main>
					) : visibleTopTab === "agents" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 overflow-y-auto p-4 sm:p-6 md:p-8 outline-none"
						>
							<AgentsView token={token || ""} />
						</main>
					) : visibleTopTab === "usage" ? (
						<main
							id="main-content"
							tabIndex={-1}
							className="flex-1 w-full relative z-20 min-h-0 overflow-hidden outline-none"
						>
							<UsageMetricsPanel token={token || ""} />
						</main>
					) : (
						<div className="flex-1 w-full relative flex flex-col min-h-0">
							<ChatThreadSwitcher
								threads={threads}
								selectedThreadId={selectedThreadId}
								activeThread={activeThread}
								onSelectThread={(threadId) => void openThread(threadId)}
								onCreateThread={() => void createThread()}
								onDeleteThread={(threadId) => void deleteThread(threadId)}
								isLoading={_isLoading}
							/>

							<div className="flex-1 w-full relative min-h-0">
								<main
									id="main-content"
									tabIndex={-1}
									className="h-full w-full flex items-center justify-center relative pb-24 sm:pb-28 z-10 px-4 outline-none"
								>
									{messages.length === 0 && !_isLoading && (
										<section
											className="w-full max-w-2xl mx-auto flex flex-col items-center justify-center text-center px-4 py-8"
											data-testid="chat-empty-state"
										>
											<h1 className="text-2xl font-semibold tracking-tight text-[var(--foreground)]">
												Start a session with Xavier
											</h1>
											<p className="text-sm text-[var(--foreground-muted)] mt-2 max-w-md">
												Select a recent thread or begin a new technical
												reasoning session below.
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
									onRegenerate={handleRegenerateMessage}
									onRetryMessage={handleRetryMessage}
									onDismissFailedMessage={handleDismissFailedMessage}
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
												onOpenConfig={() => handleOpenConfig("appearance")}
												onSystemMessage={handleSystemMessage}
												onStop={handleStopRequest}
												isLoading={_isLoading}
												lastSucceededDraft={lastSucceededDraft}
											/>
										</motion.div>
									)}
								</AnimatePresence>
							</div>
						</div>
					)}
					</Suspense>
				</div>
			</div>

			{/* Modal Layer: Focused 8-tab Settings Modal */}
			<Suspense fallback={null}>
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
							token={token || undefined}
						/>
					</motion.div>
				)}
			</AnimatePresence>
			{shouldShowOnboarding && (
				<OnboardingFlow onComplete={handleCompleteOnboarding} />
			)}
			</Suspense>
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
