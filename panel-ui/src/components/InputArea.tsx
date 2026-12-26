import { BrainCircuit, FolderPlus, Mic, Send } from "lucide-react";
import React, { useState, useCallback, useRef } from "react";
import { useChatPreferences, type ConversationWidth } from "../hooks/useChatPreferences";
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
  const [isRecording, setIsRecording] = useState(false);
  const [isTranscribing, setIsTranscribing] = useState(false);
  const fileInputRef = useRef<HTMLInputElement>(null);

  const handleMicClick = useCallback(() => {
    if (isRecording) {
      setIsRecording(false);
      setIsTranscribing(true);
      // Simulate transcription delay
      setTimeout(() => {
        setIsTranscribing(false);
        setInputText(
          (prev) => prev + (prev ? " " : "") + "Audio transcript processed.",
        );
      }, 2000);
    } else {
      setIsRecording(true);
      setIsTranscribing(false);
    }
  }, [isRecording]);

  const handleFileChange = useCallback(
    (e: React.ChangeEvent<HTMLInputElement>) => {
      const files = e.target.files;
      if (files && files.length > 0) {
        const firstFile = files[0] as File & { webkitRelativePath?: string };
        const folder = firstFile.webkitRelativePath
          ? firstFile.webkitRelativePath.split("/")[0]
          : "directorio";
        onSystemMessage?.(
          `Carpeta seleccionada: ${folder} (${files.length} archivos)`,
        );
      }
      e.target.value = "";
    },
    [onSystemMessage],
  );

  const handleFolderClick = useCallback(async () => {
    const isTauri =
      typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;

    if (isTauri) {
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
    } else {
      fileInputRef.current?.click();
    }
  }, [onSystemMessage]);

  const handleSend = useCallback(() => {
    if (!inputText.trim()) return;
    onSendMessage(inputText);
    setInputText("");
  }, [inputText, onSendMessage]);

  return (
    <div className={`absolute bottom-8 left-1/2 -translate-x-1/2 w-full ${widthClass} px-4 pointer-events-auto z-10`}>
      <input
        type="file"
        ref={fileInputRef}
        webkitdirectory=""
        style={{ display: "none" }}
        onChange={handleFileChange}
        aria-hidden="true"
      />
      <div className="glass rounded-[24px] p-2 flex items-center gap-2 relative overflow-hidden transition-all duration-300 focus-within:border-[var(--border-focus)] focus-within:shadow-md">
        {/* Animated background when recording */}
        {isRecording && (
          <div className="absolute inset-0 bg-[var(--accent)]/10 animate-pulse" />
        )}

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

        <button
          type="button"
          onClick={handleMicClick}
          disabled={isLoading}
          aria-label={isRecording ? "Stop recording" : "Record audio"}
          aria-pressed={isRecording}
          className={`relative z-10 w-12 h-12 flex items-center justify-center rounded-full transition-all duration-300 hover:bg-[var(--surface-hover)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 disabled:opacity-50 disabled:cursor-not-allowed disabled:hover:bg-transparent disabled:hover:text-[var(--foreground-muted)] ${
            isRecording
              ? "text-[var(--accent)]"
              : "text-[var(--foreground-muted)] hover:text-[var(--accent)]"
          }`}
          title={isRecording ? "Stop recording" : "Record audio"}
        >
          {isRecording ? (
            <div
              className="flex gap-[3px] items-center justify-center h-full"
              aria-hidden="true"
            >
              <div
                className="w-[3px] bg-[var(--accent)] rounded-full animate-[audioBar_1s_ease-in-out_infinite_0ms]"
                style={{ height: "12px" }}
              />
              <div
                className="w-[3px] bg-[var(--accent)] rounded-full animate-[audioBar_1s_ease-in-out_infinite_100ms]"
                style={{ height: "24px" }}
              />
              <div
                className="w-[3px] bg-[var(--accent)] rounded-full animate-[audioBar_1s_ease-in-out_infinite_200ms]"
                style={{ height: "16px" }}
              />
              <div
                className="w-[3px] bg-[var(--accent)] rounded-full animate-[audioBar_1s_ease-in-out_infinite_300ms]"
                style={{ height: "20px" }}
              />
            </div>
          ) : (
            <Mic className="w-5 h-5" aria-hidden="true" />
          )}
        </button>

        <div className="flex-1 relative z-10 flex flex-col justify-center min-h-[48px]">
          {isTranscribing ? (
            <div
              className="flex items-center gap-2 px-2 text-[var(--accent)] text-sm italic font-medium w-full animate-pulse"
              role="status"
              aria-live="polite"
              aria-busy="true"
            >
              Transcribing
              <span className="flex gap-1" aria-hidden="true">
                <span
                  className="w-1 h-1 bg-[var(--accent)] rounded-full animate-bounce"
                  style={{ animationDelay: "-0.3s" }}
                ></span>
                <span
                  className="w-1 h-1 bg-[var(--accent)] rounded-full animate-bounce"
                  style={{ animationDelay: "-0.15s" }}
                ></span>
                <span className="w-1 h-1 bg-[var(--accent)] rounded-full animate-bounce"></span>
              </span>
            </div>
          ) : (
            <input
              type="text"
              value={inputText}
              onChange={(e) => setInputText(e.target.value)}
              onKeyDown={(e) => e.key === "Enter" && handleSend()}
              placeholder={
                isRecording
                  ? "Listening..."
                  : isLoading
                    ? "Processing..."
                    : "Ask anything, @ to mention, / for actions"
              }
              aria-label="Command input"
              data-testid="command-input"
              className="w-full bg-transparent border-none outline-none text-[var(--foreground)] px-2 placeholder:text-[var(--foreground-muted)] text-sm font-mono focus-visible:ring-0"
              disabled={isRecording || isLoading}
            />
          )}
        </div>

        <button
          type="button"
          onClick={handleSend}
          disabled={(!inputText.trim() && !isTranscribing) || isLoading}
          aria-label={isLoading ? "Sending command" : "Send command"}
          className={`relative z-10 w-12 h-12 flex items-center justify-center rounded-full transition-all duration-300 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 ${
            inputText.trim() && !isLoading
              ? "bg-[var(--accent)] text-[var(--accent-foreground)] hover:brightness-110 shadow-sm"
              : "bg-[var(--surface)] text-[var(--foreground-muted)] cursor-not-allowed"
          }`}
          title={isLoading ? "Sending command" : "Send command"}
        >
          {isLoading ? (
            <LoadingSpinner size={20} className="text-[var(--foreground-muted)]" />
          ) : (
            <Send className="w-5 h-5 ml-1" aria-hidden="true" />
          )}
        </button>
      </div>
    </div>
  );
});
