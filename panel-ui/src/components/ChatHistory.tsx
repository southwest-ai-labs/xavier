import {
	AlertCircle,
	ArrowDown,
	Check,
	Copy,
	RefreshCw,
} from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import {
	type ConversationWidth,
	useChatPreferences,
} from "../hooks/useChatPreferences";
import type { PanelMessage } from "../types";
import { parseOpenUi } from "../utils/openuiParser";
import { ErrorBoundary } from "./ErrorBoundary";
import { MarkdownContent } from "./MarkdownContent";
import { RenderSurface } from "./OpenUi/RenderSurface";
import LoadingSpinner from "./ui/LoadingSpinner";

interface ChatHistoryProps {
	messages: PanelMessage[];
	streamingMessageId: string | null;
	isLoading?: boolean;
	onStreamingComplete?: (messageId: string) => void;
	onRegenerate?: (messageId: string) => void;
	onRetryMessage?: (messageId: string) => void;
	onDismissFailedMessage?: (messageId: string) => void;
}

const WIDTH_CLASSES: Record<ConversationWidth, string> = {
	narrow: "max-w-xl",
	default: "max-w-3xl",
	wide: "max-w-5xl",
};

export function parseThinkingContent(
	text: string,
	metadata?: any,
): { thinkingText: string | null; mainText: string } {
	let thinkingText: string | null = null;
	let mainText = text || "";

	const thinkRegex = /<(think|thought|thinking)>([\s\S]*?)<\/\1>/i;
	const match = thinkRegex.exec(mainText);

	if (match) {
		thinkingText = match[2].trim();
		mainText = mainText.replace(match[0], "").trim();
	} else if (metadata && typeof metadata === "object") {
		if (typeof metadata.thinking === "string" && metadata.thinking.trim()) {
			thinkingText = metadata.thinking.trim();
		} else if (
			typeof metadata.reasoning === "string" &&
			metadata.reasoning.trim()
		) {
			thinkingText = metadata.reasoning.trim();
		} else if (
			typeof metadata.thought === "string" &&
			metadata.thought.trim()
		) {
			thinkingText = metadata.thought.trim();
		}
	}

	return { thinkingText, mainText };
}

function CollapsibleThoughtProcess({
	thinkingText,
	verboseChat,
}: {
	thinkingText: string;
	verboseChat: boolean;
}) {
	const [isOpen, setIsOpen] = useState(verboseChat);

	useEffect(() => {
		setIsOpen(verboseChat);
	}, [verboseChat]);

	return (
		<div className="mb-2.5 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] overflow-hidden text-xs">
			<button
				type="button"
				onClick={() => setIsOpen(!isOpen)}
				aria-expanded={isOpen}
				aria-label="Toggle agent thinking process"
				className="flex items-center justify-between w-full px-3 py-1.5 text-left font-mono text-[11px] text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer"
			>
				<span className="flex items-center gap-1.5 font-semibold">
					<span>{isOpen ? "▼" : "▶"}</span>
					<span>Proceso de Pensamiento</span>
				</span>
				<span className="text-[10px] text-[var(--foreground-muted)] uppercase font-mono">
					{isOpen ? "Ocultar" : "Mostrar"}
				</span>
			</button>
			{isOpen && (
				<div
					className="px-3 py-2 border-t border-[var(--border-subtle)] font-mono text-[11px] leading-relaxed text-[var(--foreground-muted)] whitespace-pre-wrap bg-[var(--surface-card)]/60"
					data-testid="agent-thought-process"
				>
					{thinkingText}
				</div>
			)}
		</div>
	);
}

function formatConfidence(value?: number) {
	if (typeof value !== "number") {
		return "n/a";
	}
	return `${Math.round(value * 100)}%`;
}

function StreamingMessageRenderer({
	message,
	isStreamingActive,
	onStreamingComplete,
	onStreamProgress,
}: {
	message: PanelMessage;
	isStreamingActive: boolean;
	onStreamingComplete?: (messageId: string) => void;
	onStreamProgress?: () => void;
}) {
	useEffect(() => {
		if (!isStreamingActive) return;
		onStreamProgress?.();
		onStreamingComplete?.(message.id);
	}, [message.id, isStreamingActive, onStreamingComplete, onStreamProgress]);

	return (
		<div className="flex flex-col gap-3 w-full">
			<MarkdownContent content={message.plain_text || ""} />
			{isStreamingActive && (
				<span className="inline-flex items-center gap-1.5">
					<LoadingSpinner size={12} className="text-[var(--accent)]" />
				</span>
			)}
		</div>
	);
}

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted message row into ChatMessageItem and wrapped in React.memo()
 * 🎯 Why: When appending new messages to the chat (or streaming text), ChatHistory
 *         was re-rendering the entire list. This caused O(N) string parsing because
 *         JSON.parse(msg.metadata) ran for every message on every render.
 * 📊 Impact: Eliminates O(N) JSON.parse overhead and DOM reconciliation for old messages
 *         when new messages stream in. Appending/streaming is now O(1) in the list context.
 */
const ChatMessageItem = memo(function ChatMessageItem({
	msg,
	isStreamingActive,
	verboseChat,
	isLoading,
	onStreamingComplete,
	onStreamProgress,
	onRegenerate,
	onRetryMessage,
	onDismissFailedMessage,
}: {
	msg: PanelMessage;
	isStreamingActive: boolean;
	verboseChat: boolean;
	isLoading?: boolean;
	onStreamingComplete?: (messageId: string) => void;
	onStreamProgress?: () => void;
	onRegenerate?: (messageId: string) => void;
	onRetryMessage?: (messageId: string) => void;
	onDismissFailedMessage?: (messageId: string) => void;
}) {
	const [copiedMessage, setCopiedMessage] = useState(false);
	const copyTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);

	useEffect(() => {
		return () => {
			if (copyTimerRef.current) {
				clearTimeout(copyTimerRef.current);
			}
		};
	}, []);

	const parsedMetadata = useMemo(() => {
		if (!msg.metadata) return null;
		if (typeof msg.metadata === "string") {
			try {
				return JSON.parse(msg.metadata);
			} catch {
				return null;
			}
		}
		return msg.metadata;
	}, [msg.metadata]);

	const { thinkingText, mainText } = useMemo(
		() => parseThinkingContent(msg.plain_text, parsedMetadata),
		[msg.plain_text, parsedMetadata],
	);

	const msgForStreaming = useMemo(
		() => ({ ...msg, plain_text: mainText }),
		[msg, mainText],
	);

	const openUiNodes = useMemo(() => {
		if (msg.role !== "assistant" || !msg.openui_lang) return null;
		return parseOpenUi(msg.openui_lang);
	}, [msg.role, msg.openui_lang]);

	const handleCopyMessage = useCallback(async () => {
		try {
			await navigator.clipboard?.writeText(mainText || msg.plain_text || "");
			setCopiedMessage(true);
			if (copyTimerRef.current) {
				clearTimeout(copyTimerRef.current);
			}
			copyTimerRef.current = setTimeout(() => {
				setCopiedMessage(false);
			}, 1500);
		} catch {
			// Clipboard API unavailable
		}
	}, [mainText, msg.plain_text]);

	const isFailedUserMessage = msg.role === "user" && msg.status === "failed";

	return (
		<motion.div
			initial={{ opacity: 0, y: 12, filter: "blur(4px)" }}
			animate={{ opacity: 1, y: 0, filter: "blur(0px)" }}
			transition={{ duration: 0.35, ease: [0.22, 1, 0.36, 1] }}
			className={`message-card flex w-full gap-3 ${msg.role === "assistant" ? "assistant-card" : "user-card"} ${msg.role === "user" ? "flex-row-reverse" : "flex-row"}`}
			data-testid={msg.role === "assistant" ? "assistant-card" : "user-card"}
		>
			{/* Avatar */}
			{msg.role === "assistant" ? (
				<div className="flex-shrink-0 w-7 h-7 rounded-full bg-[var(--accent)] border border-[var(--accent)]/30 flex items-center justify-center mt-1">
					<div className="w-1.5 h-1.5 rounded-full bg-[var(--accent-foreground)] msg-active-dot" />
				</div>
			) : (
				<div className="flex-shrink-0 w-7 h-7 rounded-full bg-[var(--surface)] border border-[var(--border-subtle)] flex items-center justify-center mt-1 text-[9px] font-bold text-[var(--foreground-muted)] uppercase">
					U
				</div>
			)}

			{/* Bubble */}
			<div
				className={`flex flex-col max-w-[85%] ${msg.role === "user" ? "items-end" : "items-start flex-1 min-w-0"}`}
			>
				<div
					className={`px-4 py-3 rounded-2xl backdrop-blur-md ${
						msg.role === "user"
							? isFailedUserMessage
								? "bg-[var(--surface)]/70 border border-red-500/40 text-[var(--foreground)]/85 shadow-sm rounded-tr-sm"
								: "bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] shadow-sm rounded-tr-sm"
							: "bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] neon-glow-subtle w-full rounded-tl-sm"
					}`}
				>
					{msg.role === "assistant" && (
						<div className="flex items-center justify-between mb-2.5 border-b border-[var(--border-subtle)] pb-2">
							<div className="flex items-center gap-2 text-[var(--foreground-muted)]">
								<span className="text-[9px] uppercase tracking-[0.15em] font-bold">
									Xavier Agent
								</span>
								<span className="text-[9px]">
									{new Date(msg.created_at).toLocaleTimeString()}
								</span>
							</div>
							{parsedMetadata && (
								<div className="flex gap-3 text-[9px] uppercase tracking-widest font-mono text-[var(--foreground-muted)]">
									<span>
										Conf: {formatConfidence(parsedMetadata.confidence)}
									</span>
									<span>Docs: {parsedMetadata.documents ?? 0}</span>
									<span>Lat: {parsedMetadata.timings?.total_ms ?? 0}ms</span>
								</div>
							)}
						</div>
					)}

					{msg.role === "assistant" &&
						parsedMetadata?.provider === "memory-fallback" && (
							<div
								role="note"
								aria-label="Respondiendo desde memoria (LLM no disponible)"
								className="flex items-center gap-2 px-3 py-1.5 mb-3 text-xs rounded-lg bg-amber-500/10 border border-amber-500/20 text-amber-700 dark:text-amber-400 select-none"
							>
								<span aria-hidden="true">💾</span>
								<span className="font-medium">
									Respondiendo desde memoria (LLM no disponible)
								</span>
							</div>
						)}

					{msg.role === "assistant" && thinkingText && (
						<CollapsibleThoughtProcess
							thinkingText={thinkingText}
							verboseChat={verboseChat}
						/>
					)}

					{msg.role === "assistant" ? (
						openUiNodes && !isStreamingActive ? (
							<ErrorBoundary
								fallback={
									<div
										className="plain-text w-full"
										data-testid="plain-text-fallback"
									>
										<StreamingMessageRenderer
											message={msgForStreaming}
											isStreamingActive={isStreamingActive}
											onStreamingComplete={onStreamingComplete}
											onStreamProgress={onStreamProgress}
										/>
									</div>
								}
							>
								<div className="flex flex-col gap-2 w-full">
									<RenderSurface nodes={openUiNodes} />
									{mainText && (
										<div
											className="plain-text text-xs text-[var(--foreground-muted)] border-t border-[var(--border-subtle)] pt-2"
											data-testid="assistant-plain-text"
										>
											<MarkdownContent content={mainText} compact />
										</div>
									)}
								</div>
							</ErrorBoundary>
						) : (
							<div
								className="plain-text w-full"
								data-testid="plain-text-fallback"
							>
								<StreamingMessageRenderer
									message={msgForStreaming}
									isStreamingActive={isStreamingActive}
									onStreamingComplete={onStreamingComplete}
									onStreamProgress={onStreamProgress}
								/>
							</div>
						)
					) : (
						<p
							className="plain-text text-sm leading-relaxed font-sans whitespace-pre-wrap break-words"
							data-testid="user-plain-text"
						>
							{msg.plain_text}
						</p>
					)}

					{/* Quiet footer action row on assistant cards */}
					{msg.role === "assistant" && (
						<div className="flex items-center gap-1.5 mt-3 pt-2 border-t border-[var(--border-subtle)]/60">
							<button
								type="button"
								onClick={() => void handleCopyMessage()}
								aria-label={copiedMessage ? "Copied response" : "Copy response"}
								data-testid="copy-message-btn"
								className="inline-flex items-center gap-1 px-2 py-1 rounded text-[11px] font-mono text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
							>
								{copiedMessage ? (
									<>
										<Check
											className="w-3.5 h-3.5 text-[var(--accent)]"
											aria-hidden="true"
										/>
										<span>Copied</span>
									</>
								) : (
									<>
										<Copy className="w-3.5 h-3.5" aria-hidden="true" />
										<span>Copy</span>
									</>
								)}
							</button>

							{onRegenerate && (
								<button
									type="button"
									onClick={() => onRegenerate(msg.id)}
									disabled={isLoading}
									aria-label="Regenerate response"
									data-testid="regenerate-message-btn"
									className="inline-flex items-center gap-1 px-2 py-1 rounded text-[11px] font-mono text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
								>
									<RefreshCw className="w-3.5 h-3.5" aria-hidden="true" />
									<span>Regenerate</span>
								</button>
							)}
						</div>
					)}
				</div>

				{/* Inline recovery bar for failed user messages */}
				{isFailedUserMessage && (
					<div
						className="mt-1.5 inline-flex items-center gap-2 px-2.5 py-1 rounded-lg bg-red-500/10 border border-red-500/30 text-red-400 text-[11px] font-mono"
						data-testid="failed-message-bar"
						role="alert"
					>
						<AlertCircle className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
						<span className="truncate max-w-[240px]">
							{msg.error ? `Failed to send — ${msg.error}` : "Failed to send"}
						</span>
						<div className="flex items-center gap-1 ml-1">
							{onRetryMessage && (
								<button
									type="button"
									onClick={() => onRetryMessage(msg.id)}
									data-testid="retry-message-btn"
									className="px-2 py-0.5 rounded bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer"
								>
									Retry
								</button>
							)}
							{onDismissFailedMessage && (
								<button
									type="button"
									onClick={() => onDismissFailedMessage(msg.id)}
									data-testid="dismiss-message-btn"
									className="px-2 py-0.5 rounded text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors cursor-pointer"
								>
									Dismiss
								</button>
							)}
						</div>
					</div>
				)}

				{/* Timestamp below bubble for user messages */}
				{msg.role === "user" && !isFailedUserMessage && (
					<span className="text-[9px] text-[var(--foreground-muted)] mt-1 mr-1">
						{new Date(msg.created_at).toLocaleTimeString()}
					</span>
				)}
			</div>
		</motion.div>
	);
});

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Wrapped ChatHistory in React.memo()
 * 🎯 Why: ChatHistory is a large complex component re-rendering dynamic lists of ChatMessageItem. When the parent App.tsx updates due to typing inputs or hash changes, ChatHistory needlessly re-rendered.
 * 📊 Impact: O(1) rendering for the ChatHistory container when un-related parent state updates, preventing expensive DOM reconciliation of the message list.
 */
const AUTO_SCROLL_THRESHOLD_PX = 48;

export default memo(function ChatHistory({
	messages,
	streamingMessageId,
	isLoading = false,
	onStreamingComplete,
	onRegenerate,
	onRetryMessage,
	onDismissFailedMessage,
}: ChatHistoryProps) {
	const { conversationWidth, verboseChat } = useChatPreferences();
	const widthClass = WIDTH_CLASSES[conversationWidth] || WIDTH_CLASSES.default;
	const scrollRef = useRef<HTMLDivElement>(null);
	const isPinnedToBottomRef = useRef(true);
	const [showJumpToLatest, setShowJumpToLatest] = useState(false);

	const scrollToBottomIfPinned = useCallback(() => {
		const el = scrollRef.current;
		if (!el || !isPinnedToBottomRef.current) return;
		el.scrollTop = el.scrollHeight;
	}, []);

	const handleScroll = useCallback(() => {
		const el = scrollRef.current;
		if (!el) return;
		const distanceFromBottom = el.scrollHeight - el.scrollTop - el.clientHeight;
		const nearBottom = distanceFromBottom <= AUTO_SCROLL_THRESHOLD_PX;
		isPinnedToBottomRef.current = nearBottom;
		setShowJumpToLatest(!nearBottom);
	}, []);

	const handleJumpToLatest = useCallback(() => {
		isPinnedToBottomRef.current = true;
		setShowJumpToLatest(false);
		const el = scrollRef.current;
		if (el) {
			el.scrollTop = el.scrollHeight;
		}
	}, []);

	useEffect(() => {
		if (messages.length === 0 && !isLoading) {
			isPinnedToBottomRef.current = true;
			setShowJumpToLatest(false);
			return;
		}

		if (!isPinnedToBottomRef.current) return;
		if (!streamingMessageId && !isLoading && messages.length === 0) return;

		scrollToBottomIfPinned();
		const frameId =
			typeof requestAnimationFrame === "function"
				? requestAnimationFrame(scrollToBottomIfPinned)
				: null;

		return () => {
			if (frameId !== null && typeof cancelAnimationFrame === "function") {
				cancelAnimationFrame(frameId);
			}
		};
	}, [messages.length, streamingMessageId, isLoading, scrollToBottomIfPinned]);

	if (messages.length === 0 && !isLoading) {
		return null;
	}

	return (
		<div
			className={`absolute top-0 bottom-[132px] left-1/2 -translate-x-1/2 w-full ${widthClass} px-4 pt-2 pb-4 flex flex-col justify-end pointer-events-none z-10`}
		>
			<div
				ref={scrollRef}
				onScroll={handleScroll}
				data-testid="chat-scroll-container"
				className="w-full overflow-y-auto flex flex-col gap-5 pointer-events-auto pb-4 scroll-smooth"
				style={{
					maskImage:
						"linear-gradient(to bottom, transparent, black 12%, black 100%)",
					WebkitMaskImage:
						"-webkit-linear-gradient(top, transparent, black 12%, black 100%)",
					scrollbarWidth: "none",
					msOverflowStyle: "none",
				}}
			>
				{messages.map((msg) => (
					<ChatMessageItem
						key={msg.id}
						msg={msg}
						isStreamingActive={msg.id === streamingMessageId}
						verboseChat={verboseChat}
						isLoading={isLoading}
						onStreamingComplete={onStreamingComplete}
						onStreamProgress={scrollToBottomIfPinned}
						onRegenerate={onRegenerate}
						onRetryMessage={onRetryMessage}
						onDismissFailedMessage={onDismissFailedMessage}
					/>
				))}
				<AnimatePresence>
					{isLoading && !streamingMessageId && (
						<motion.div
							initial={{ opacity: 0, y: 12 }}
							animate={{ opacity: 1, y: 0 }}
							exit={{ opacity: 0, y: -12 }}
							className="flex items-center gap-3 p-3 rounded-xl bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] text-xs font-mono"
							data-testid="chat-loading-indicator"
						>
							<LoadingSpinner size={16} className="text-[var(--accent)]" />
							<span>Xavier is thinking...</span>
						</motion.div>
					)}
				</AnimatePresence>
			</div>
			{showJumpToLatest && messages.length > 0 && (
				<div className="absolute bottom-2 left-1/2 -translate-x-1/2 pointer-events-auto z-20">
					<button
						type="button"
						onClick={handleJumpToLatest}
						data-testid="jump-to-latest-btn"
						className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-full bg-[var(--surface-card)]/95 border border-[var(--border-control)] text-xs font-mono text-[var(--foreground)] shadow-lg backdrop-blur-md hover:bg-[var(--surface-hover)] transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
					>
						<ArrowDown className="w-3.5 h-3.5" aria-hidden="true" />
						<span>Jump to latest</span>
					</button>
				</div>
			)}
			<style>{`
        .scroll-smooth::-webkit-scrollbar {
          display: none;
        }
      `}</style>
		</div>
	);
});
