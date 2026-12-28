import { BrainCircuit, FolderPlus, Send, Square } from "lucide-react";
import React, { useCallback, useEffect, useRef, useState } from "react";
import {
	type ConversationWidth,
	useChatPreferences,
} from "../hooks/useChatPreferences";
import LoadingSpinner from "./ui/LoadingSpinner";

interface InputAreaProps {
	onSendMessage: (text: string) => void | Promise<boolean | undefined>;
	onOpenConfig: () => void;
	onSystemMessage?: (text: string) => void;
	onStop?: () => void;
	isLoading?: boolean;
	lastSucceededDraft?: { text: string; seq: number } | null;
}

const WIDTH_CLASSES: Record<ConversationWidth, string> = {
	narrow: "max-w-xl",
	default: "max-w-3xl",
	wide: "max-w-5xl",
};

const MAX_TEXTAREA_HEIGHT_PX = 180;

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Wrapped InputArea in React.memo() and memoized handlers.
 * 🎯 Why: InputArea is a static UI component at the bottom of the screen. Updates to chat messages or other parent state in App.tsx shouldn't re-render the input unnecessarily.
 * 📊 Impact: Prevents unnecessary renders and layout thrashing during fast typing or receiving streaming chat tokens.
 */
export default React.memo(function InputArea({
	onSendMessage,
	onOpenConfig,
	onSystemMessage,
	onStop,
	isLoading = false,
	lastSucceededDraft = null,
}: InputAreaProps) {
	const { conversationWidth } = useChatPreferences();
	const widthClass = WIDTH_CLASSES[conversationWidth] || WIDTH_CLASSES.default;

	const [inputText, setInputText] = useState("");
	const textareaRef = useRef<HTMLTextAreaElement>(null);
	const isTauri =
		typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

	const resizeTextarea = useCallback((el?: HTMLTextAreaElement | null) => {
		const target = el ?? textareaRef.current;
		if (!target) return;
		target.style.height = "auto";
		const nextHeight = Math.min(target.scrollHeight, MAX_TEXTAREA_HEIGHT_PX);
		target.style.height = `${Math.max(nextHeight, 28)}px`;
	}, []);

	useEffect(() => {
		if (!lastSucceededDraft) return;
		setInputText((current) =>
			current === lastSucceededDraft.text ? "" : current,
		);
		resizeTextarea();
	}, [lastSucceededDraft, resizeTextarea]);

	const handleFolderClick = useCallback(async () => {
		if (typeof window === "undefined" || !("__TAURI_INTERNALS__" in window)) {
			return;
		}

		try {
			const { open } = await import("@tauri-apps/plugin-dialog");
			const { invoke } = await import("@tauri-apps/api/core");

			const selected = await open({
				directory: true,
				multiple: false,
			});

			if (selected && typeof selected === "string") {
				onSystemMessage?.(`Iniciando escaneo del proyecto en: ${selected}...`);
				const result = await invoke<string>("scan_project_folder", {
					path: selected,
				});
				onSystemMessage?.(`✅ ${result}`);
			}
		} catch (err) {
			onSystemMessage?.(`❌ Error al escanear: ${err}`);
		}
	}, [onSystemMessage]);

	const handleSend = useCallback(() => {
		if (isLoading || !inputText.trim()) return;
		const textToSend = inputText;
		const result = onSendMessage(textToSend);
		if (result && typeof (result as Promise<unknown>).then === "function") {
			void (result as Promise<boolean | undefined>)
				.then((ok) => {
					if (ok !== false) {
						setInputText((curr) => (curr === textToSend ? "" : curr));
						resizeTextarea();
					}
				})
				.catch(() => {
					// Preserve draft on failure so user can edit or retry
				});
		} else {
			setInputText("");
			resizeTextarea();
		}
	}, [inputText, isLoading, onSendMessage, resizeTextarea]);

	const handleChange = useCallback(
		(e: React.ChangeEvent<HTMLTextAreaElement>) => {
			setInputText(e.target.value);
			resizeTextarea(e.target);
		},
		[resizeTextarea],
	);

	const handleKeyDown = useCallback(
		(e: React.KeyboardEvent<HTMLTextAreaElement>) => {
			if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
				e.preventDefault();
				handleSend();
			}
		},
		[handleSend],
	);

	return (
		<div
			className={`absolute bottom-6 left-1/2 -translate-x-1/2 w-full ${widthClass} px-4 pointer-events-auto z-20`}
		>
			<div className="glass rounded-2xl p-2.5 flex flex-col gap-1.5 relative overflow-hidden transition-all duration-300 focus-within:border-[var(--border-focus)] focus-within:shadow-md">
				<div className="w-full relative z-10 flex items-center">
					<textarea
						ref={textareaRef}
						rows={1}
						value={inputText}
						onChange={handleChange}
						onKeyDown={handleKeyDown}
						placeholder={isLoading ? "Processing..." : "Ask Xavier anything"}
						aria-label="Command input"
						data-testid="command-input"
						className="w-full bg-transparent border-none outline-none resize-none text-[var(--foreground)] px-2 py-1 placeholder:text-[var(--foreground-muted)] text-sm font-mono leading-relaxed focus-visible:ring-0 overflow-y-auto"
						style={{ maxHeight: `${MAX_TEXTAREA_HEIGHT_PX}px` }}
						disabled={isLoading}
					/>
				</div>

				<div className="flex items-center justify-between gap-2 pt-1 border-t border-[var(--border-subtle)]/60">
					<div className="flex items-center gap-1.5">
						<button
							type="button"
							onClick={onOpenConfig}
							disabled={isLoading}
							aria-label="Open Control Node"
							className="relative z-10 w-8 h-8 flex items-center justify-center rounded-lg transition-all duration-200 hover:bg-[var(--surface-hover)] text-[var(--accent)] group focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer"
							title="Open Control Node"
						>
							<BrainCircuit
								className="w-4 h-4 transition-all duration-200"
								strokeWidth={1.75}
								aria-hidden="true"
							/>
						</button>

						{isTauri && (
							<>
								<button
									type="button"
									onClick={handleFolderClick}
									disabled={isLoading}
									aria-label="Add project codebase"
									className="relative z-10 w-8 h-8 flex items-center justify-center rounded-lg transition-all duration-200 hover:bg-[var(--surface-hover)] text-[var(--foreground-muted)] hover:text-[var(--accent)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer"
									title="Agregar Codebase (Proyecto Git)"
								>
									<FolderPlus className="w-4 h-4" aria-hidden="true" />
								</button>

								<div
									className="w-px h-4 bg-[var(--border-subtle)] relative z-10 mx-0.5"
									aria-hidden="true"
								/>
							</>
						)}

						<span className="text-[11px] font-mono text-[var(--foreground-muted)]/80 select-none hidden sm:inline">
							Shift+Enter for new line
						</span>
					</div>

					{isLoading && onStop ? (
						<button
							type="button"
							onClick={onStop}
							aria-label="Stop generating"
							data-testid="stop-request-btn"
							className="relative z-10 inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-red-500/15 border border-red-500/40 text-red-400 hover:bg-red-500/25 text-xs font-mono font-medium transition-colors cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]"
							title="Stop generating"
						>
							<Square className="w-3.5 h-3.5 fill-current" aria-hidden="true" />
							<span>Stop</span>
						</button>
					) : (
						<button
							type="button"
							onClick={handleSend}
							disabled={!inputText.trim() || isLoading}
							aria-label={isLoading ? "Sending command" : "Send command"}
							className={`relative z-10 inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg text-xs font-mono font-semibold transition-all duration-200 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 ${
								inputText.trim() && !isLoading
									? "bg-[var(--accent)] text-[var(--accent-foreground)] hover:brightness-110 shadow-sm cursor-pointer"
									: "bg-[var(--surface)] text-[var(--foreground-muted)] cursor-not-allowed"
							}`}
							title={isLoading ? "Sending command" : "Send command"}
						>
							{isLoading ? (
								<LoadingSpinner
									size={16}
									className="text-[var(--foreground-muted)]"
								/>
							) : (
								<>
									<span>Send</span>
									<Send className="w-3.5 h-3.5" aria-hidden="true" />
								</>
							)}
						</button>
					)}
				</div>
			</div>
		</div>
	);
});
