import { ChevronDown, Plus, Trash2, X } from "lucide-react";
import React, { useEffect, useRef, useState } from "react";
import {
	type ConversationWidth,
	useChatPreferences,
} from "../hooks/useChatPreferences";
import type { ThreadSummary } from "../types";

interface ChatThreadSwitcherProps {
	threads: ThreadSummary[];
	selectedThreadId: string | null;
	activeThread: ThreadSummary | null;
	onSelectThread: (threadId: string) => void;
	onCreateThread: () => void;
	onDeleteThread?: (threadId: string) => void | Promise<void>;
	isLoading?: boolean;
}

const WIDTH_CLASSES: Record<ConversationWidth, string> = {
	narrow: "max-w-xl",
	default: "max-w-3xl",
	wide: "max-w-5xl",
};

export function formatRelativeTimestamp(isoString: string): string {
	const parsed = Date.parse(isoString);
	if (Number.isNaN(parsed)) return "";
	const diffMs = Date.now() - parsed;
	if (diffMs < 60_000) return "Just now";
	const diffMin = Math.floor(diffMs / 60_000);
	if (diffMin < 60) return `${diffMin}m ago`;
	const diffHr = Math.floor(diffMin / 60);
	if (diffHr < 24) return `${diffHr}h ago`;
	const diffDays = Math.floor(diffHr / 24);
	if (diffDays === 1) return "Yesterday";
	if (diffDays < 7) return `${diffDays}d ago`;
	return new Date(parsed).toLocaleDateString(undefined, {
		month: "short",
		day: "numeric",
	});
}

function formatMessageCount(count: number): string {
	const safeCount = Number.isFinite(count) && count >= 0 ? count : 0;
	return safeCount === 1 ? "1 msg" : `${safeCount} msgs`;
}

export default React.memo(function ChatThreadSwitcher({
	threads,
	selectedThreadId,
	activeThread,
	onSelectThread,
	onCreateThread,
	onDeleteThread,
	isLoading = false,
}: ChatThreadSwitcherProps) {
	const { conversationWidth } = useChatPreferences();
	const widthClass = WIDTH_CLASSES[conversationWidth] || WIDTH_CLASSES.default;

	const [isOpen, setIsOpen] = useState(false);
	const [confirmDeleteId, setConfirmDeleteId] = useState<string | null>(null);
	const containerRef = useRef<HTMLDivElement>(null);

	useEffect(() => {
		if (!isOpen) {
			setConfirmDeleteId(null);
			return;
		}

		const handlePointerDown = (event: MouseEvent) => {
			if (
				containerRef.current &&
				!containerRef.current.contains(event.target as Node)
			) {
				setIsOpen(false);
			}
		};

		const handleKeyDown = (event: KeyboardEvent) => {
			if (event.key === "Escape") {
				setIsOpen(false);
			}
		};

		document.addEventListener("mousedown", handlePointerDown);
		document.addEventListener("keydown", handleKeyDown);
		return () => {
			document.removeEventListener("mousedown", handlePointerDown);
			document.removeEventListener("keydown", handleKeyDown);
		};
	}, [isOpen]);

	const activeLabel = activeThread?.title?.trim() || "New Session";

	return (
		<div
			className={`w-full ${widthClass} mx-auto px-4 pt-2 pb-1 relative z-30 shrink-0`}
		>
			<div ref={containerRef} className="relative inline-block">
				<button
					type="button"
					onClick={() => setIsOpen((prev) => !prev)}
					disabled={isLoading}
					aria-expanded={isOpen}
					aria-haspopup="menu"
					data-testid="thread-switcher-btn"
					className="inline-flex items-center gap-2 px-3 py-1.5 rounded-xl bg-[var(--surface-card)]/90 border border-[var(--border-subtle)] hover:bg-[var(--surface-hover)] text-[var(--foreground)] font-mono text-xs transition-all duration-150 cursor-pointer disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
				>
					<span className="text-[var(--foreground-muted)]">Threads:</span>
					<span className="max-w-[200px] truncate font-medium">
						{activeLabel}
					</span>
					<ChevronDown
						className={`w-3.5 h-3.5 text-[var(--foreground-muted)] transition-transform duration-150 ${
							isOpen ? "rotate-180" : ""
						}`}
						aria-hidden="true"
					/>
				</button>

				{isOpen && (
					<div
						role="menu"
						aria-label="Conversation threads"
						data-testid="thread-switcher-menu"
						className="absolute left-0 mt-2 w-80 max-w-[calc(100vw-2rem)] rounded-xl bg-[var(--surface-card)] border border-[var(--border-subtle)] shadow-2xl p-1.5 flex flex-col gap-1 backdrop-blur-xl z-40"
					>
						<div className="max-h-64 overflow-y-auto flex flex-col gap-0.5">
							{threads.length === 0 ? (
								<div className="px-3 py-2 text-xs text-[var(--foreground-muted)] font-mono">
									No saved threads yet
								</div>
							) : (
								threads.map((thread) => {
									const isSelected = thread.id === selectedThreadId;
									const isConfirming = confirmDeleteId === thread.id;
									const title = thread.title?.trim() || "Untitled Session";
									const relativeTime = formatRelativeTimestamp(
										thread.updated_at,
									);
									const msgCount = formatMessageCount(thread.message_count);
									const metaLabel = relativeTime
										? `${relativeTime} · ${msgCount}`
										: msgCount;

									return (
										<div
											key={thread.id}
											data-testid={`thread-item-${thread.id}`}
											className={`group flex items-center justify-between gap-2 px-2 py-1.5 rounded-lg transition-colors ${
												isConfirming
													? "bg-[var(--surface)] border border-[var(--border-subtle)]"
													: isSelected
														? "bg-[var(--surface-active)] text-[var(--foreground)] border-l-2 border-[var(--accent)]"
														: "text-[var(--foreground-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--foreground)]"
											}`}
										>
											<button
												type="button"
												role="menuitemradio"
												aria-checked={isSelected}
												aria-label={title}
												onClick={() => {
													onSelectThread(thread.id);
													setIsOpen(false);
												}}
												className="flex-1 min-w-0 flex flex-col text-left cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)] rounded"
											>
												<span
													className={`truncate text-xs ${
														isSelected
															? "font-semibold text-[var(--foreground)]"
															: "font-medium"
													}`}
												>
													{title}
												</span>
												<span
													className="text-[11px] font-mono text-[var(--foreground-muted)] truncate"
													data-testid={`thread-meta-${thread.id}`}
												>
													{metaLabel}
												</span>
											</button>

											{onDeleteThread && (
												<div className="flex items-center gap-1 shrink-0">
													{isConfirming ? (
														<>
															<button
																type="button"
																data-testid={`confirm-delete-thread-${thread.id}`}
																onClick={(e) => {
																	e.stopPropagation();
																	setConfirmDeleteId(null);
																	void onDeleteThread(thread.id);
																}}
																className="px-2 py-0.5 rounded bg-red-500/20 border border-red-500/40 text-red-400 hover:bg-red-500/30 text-[11px] font-mono font-medium transition-colors cursor-pointer"
															>
																Delete?
															</button>
															<button
																type="button"
																aria-label="Cancel delete"
																data-testid={`cancel-delete-thread-${thread.id}`}
																onClick={(e) => {
																	e.stopPropagation();
																	setConfirmDeleteId(null);
																}}
																className="w-6 h-6 rounded flex items-center justify-center text-[var(--foreground-muted)] hover:text-[var(--foreground)] hover:bg-[var(--surface-hover)] transition-colors cursor-pointer"
															>
																<X className="w-3.5 h-3.5" aria-hidden="true" />
															</button>
														</>
													) : (
														<button
															type="button"
															aria-label={`Delete thread ${title}`}
															data-testid={`delete-thread-${thread.id}`}
															onClick={(e) => {
																e.stopPropagation();
																setConfirmDeleteId(thread.id);
															}}
															className="opacity-0 group-hover:opacity-100 focus:opacity-100 w-7 h-7 rounded flex items-center justify-center text-[var(--foreground-muted)] hover:text-red-400 hover:bg-[var(--surface-hover)] transition-all duration-150 cursor-pointer"
															title="Delete thread"
														>
															<Trash2 className="w-3.5 h-3.5" aria-hidden="true" />
														</button>
													)}
												</div>
											)}
										</div>
									);
								})
							)}
						</div>

						<div className="my-1 border-t border-[var(--border-subtle)]" />

						<button
							type="button"
							role="menuitem"
							data-testid="new-thread-btn"
							onClick={() => {
								onCreateThread();
								setIsOpen(false);
							}}
							className="w-full flex items-center gap-2 px-3 py-2 rounded-lg text-[var(--accent)] hover:bg-[var(--surface-hover)] font-mono text-xs font-medium text-left transition-colors cursor-pointer"
						>
							<Plus className="w-3.5 h-3.5 shrink-0" aria-hidden="true" />
							<span>New Session</span>
						</button>
					</div>
				)}
			</div>
		</div>
	);
});
