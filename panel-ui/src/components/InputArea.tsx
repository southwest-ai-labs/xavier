import { BrainCircuit, FolderPlus, Send } from "lucide-react";
import React, { useCallback, useState } from "react";
import {
	type ConversationWidth,
	useChatPreferences,
} from "../hooks/useChatPreferences";
import LoadingSpinner from "./ui/LoadingSpinner";

interface InputAreaProps {
	onSendMessage: (text: string) => void;
	onOpenConfig: () => void;
	onSystemMessage?: (text: string) => void;
	isLoading?: boolean;
}

const WIDTH_CLASSES: Record<ConversationWidth, string> = {
	narrow: "max-w-xl",
	default: "max-w-3xl",
	wide: "max-w-5xl",
};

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
	isLoading = false,
}: InputAreaProps) {
	const { conversationWidth } = useChatPreferences();
	const widthClass = WIDTH_CLASSES[conversationWidth] || WIDTH_CLASSES.default;

	const [inputText, setInputText] = useState("");
	const isTauri =
		typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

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
		if (!inputText.trim()) return;
		onSendMessage(inputText);
		setInputText("");
	}, [inputText, onSendMessage]);

	return (
		<div
			className={`absolute bottom-8 left-1/2 -translate-x-1/2 w-full ${widthClass} px-4 pointer-events-auto z-10`}
		>
			<div className="glass rounded-[24px] p-2 flex items-center gap-2 relative overflow-hidden transition-all duration-300 focus-within:border-[var(--border-focus)] focus-within:shadow-md">
				<button
					type="button"
					onClick={onOpenConfig}
					disabled={isLoading}
					aria-label="Open Control Node"
					className="relative z-10 w-12 h-12 flex items-center justify-center rounded-full transition-all duration-300 hover:bg-[var(--surface-hover)] text-[var(--accent)] hover:scale-105 active:scale-95 group focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 disabled:opacity-50 disabled:cursor-not-allowed disabled:hover:bg-transparent disabled:hover:scale-100 disabled:active:scale-100"
					title="Open Control Node"
				>
					<div className="absolute inset-1 rounded-full border border-transparent group-hover:border-[var(--accent)]/40 transition-all duration-300" />
					<BrainCircuit
						className="w-6 h-6 transition-all duration-300"
						strokeWidth={1.5}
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
							className="relative z-10 w-12 h-12 flex items-center justify-center rounded-full transition-all duration-300 hover:bg-[var(--surface-hover)] text-[var(--foreground-muted)] hover:text-[var(--accent)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 disabled:opacity-50 disabled:cursor-not-allowed disabled:hover:bg-transparent disabled:hover:text-[var(--foreground-muted)]"
							title="Agregar Codebase (Proyecto Git)"
						>
							<FolderPlus className="w-5 h-5" aria-hidden="true" />
						</button>

						<div
							className="w-px h-8 bg-[var(--border-subtle)] relative z-10 mx-1"
							aria-hidden="true"
						/>
					</>
				)}

				<div className="flex-1 relative z-10 flex flex-col justify-center min-h-[48px]">
					<input
						type="text"
						value={inputText}
						onChange={(e) => setInputText(e.target.value)}
						onKeyDown={(e) => e.key === "Enter" && handleSend()}
						placeholder={isLoading ? "Processing..." : "Ask Xavier anything"}
						aria-label="Command input"
						data-testid="command-input"
						className="w-full bg-transparent border-none outline-none text-[var(--foreground)] px-2 placeholder:text-[var(--foreground-muted)] text-sm font-mono focus-visible:ring-0"
						disabled={isLoading}
					/>
				</div>

				<button
					type="button"
					onClick={handleSend}
					disabled={!inputText.trim() || isLoading}
					aria-label={isLoading ? "Sending command" : "Send command"}
					className={`relative z-10 w-12 h-12 flex items-center justify-center rounded-full transition-all duration-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 ${
						inputText.trim() && !isLoading
							? "bg-[var(--accent)] text-[var(--accent-foreground)] hover:brightness-110 shadow-sm"
							: "bg-[var(--surface)] text-[var(--foreground-muted)] cursor-not-allowed"
					}`}
					title={isLoading ? "Sending command" : "Send command"}
				>
					{isLoading ? (
						<LoadingSpinner
							size={20}
							className="text-[var(--foreground-muted)]"
						/>
					) : (
						<Send className="w-5 h-5 ml-1" aria-hidden="true" />
					)}
				</button>
			</div>
		</div>
	);
});
