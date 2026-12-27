import { Check, Download, MessageSquare, Send, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import type React from "react";
import { useEffect, useId, useState } from "react";

export interface FeedbackModalProps {
  isOpen: boolean;
  onClose: () => void;
}

export function FeedbackModal({ isOpen, onClose }: FeedbackModalProps) {
  const titleId = useId();
  const textareaId = useId();
  const [feedbackText, setFeedbackText] = useState("");
  const [category, setCategory] = useState<"bug" | "feature" | "general">("general");
  const [submitted, setSubmitted] = useState(false);

  useEffect(() => {
    if (!isOpen) return;
    const handleKeyDown = (e: KeyboardEvent) => {
      if (e.key === "Escape") {
        onClose();
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [isOpen, onClose]);

  if (!isOpen) return null;

  const handleSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    if (!feedbackText.trim()) return;

    // Persist locally in browser storage only (no remote telemetry endpoint)
    const existing = JSON.parse(localStorage.getItem("xavier_feedbacks") || "[]");
    existing.push({
      id: Date.now(),
      category,
      text: feedbackText.trim(),
      timestamp: new Date().toISOString(),
    });
    localStorage.setItem("xavier_feedbacks", JSON.stringify(existing));

    setFeedbackText("");
    setSubmitted(true);
  };

  const handleExportDiagnostics = () => {
    const diagnostics = {
      timestamp: new Date().toISOString(),
      userAgent: typeof navigator !== "undefined" ? navigator.userAgent : "N/A",
      activeWorkspace: localStorage.getItem("xavier_active_workspace") || "default",
      theme: localStorage.getItem("vite-ui-theme") || "studio-dark",
      settings: localStorage.getItem("vite-ui-theme-settings"),
      chatPreferences: localStorage.getItem("xavier_chat_preferences"),
      workspaces: localStorage.getItem("xavier_workspaces"),
      localFeedbacks: JSON.parse(localStorage.getItem("xavier_feedbacks") || "[]"),
    };

    const blob = new Blob([JSON.stringify(diagnostics, null, 2)], {
      type: "application/json",
    });
    const url = URL.createObjectURL(blob);
    const a = document.createElement("a");
    a.href = url;
    a.download = `xavier-diagnostics-${Date.now()}.json`;
    a.click();
    URL.revokeObjectURL(url);
  };

  return (
    <AnimatePresence>
      <div className="fixed inset-0 z-50 flex items-center justify-center p-4 bg-gray-900/50 dark:bg-black/70 backdrop-blur-sm">
        <motion.section
          role="dialog"
          aria-modal="true"
          aria-labelledby={titleId}
          initial={{ opacity: 0, scale: 0.95, y: 10 }}
          animate={{ opacity: 1, scale: 1, y: 0 }}
          exit={{ opacity: 0, scale: 0.95, y: 10 }}
          transition={{ duration: 0.2 }}
          className="relative w-full max-w-lg bg-white dark:bg-[#141518] border border-gray-200 dark:border-white/10 rounded-2xl shadow-2xl p-6 text-foreground overflow-hidden"
        >
          {/* Header */}
          <div className="flex items-center justify-between pb-4 border-b border-gray-200 dark:border-white/[0.08]">
            <div className="flex items-center gap-2.5">
              <div className="p-2 rounded-lg bg-blue-500/10 border border-blue-500/20 text-blue-600 dark:text-blue-400">
                <MessageSquare className="w-4 h-4" aria-hidden="true" />
              </div>
              <div>
                <h3 id={titleId} className="text-sm font-semibold text-gray-900 dark:text-white/95">
                  Provide Feedback
                </h3>
                <p className="text-xs text-gray-500 dark:text-foreground-muted">
                  Help us improve the Antigravity experience
                </p>
              </div>
            </div>
            <button
              type="button"
              onClick={onClose}
              className="p-1 rounded-lg text-gray-500 hover:text-gray-900 dark:text-white/50 dark:hover:text-white hover:bg-gray-100 dark:hover:bg-white/10 transition-colors"
              aria-label="Close Feedback Dialog"
            >
              <X className="w-4 h-4" aria-hidden="true" />
            </button>
          </div>

          {/* Form Content */}
          {submitted ? (
            <div className="py-10 flex flex-col items-center justify-center space-y-3 text-center">
              <div className="w-10 h-10 rounded-full bg-emerald-500/20 text-emerald-700 dark:text-emerald-400 flex items-center justify-center">
                <Check className="w-5 h-5" aria-hidden="true" />
              </div>
              <h3 className="text-sm font-semibold text-gray-900 dark:text-white">
                Feedback saved locally
              </h3>
              <p className="text-xs text-gray-600 dark:text-white/60 max-w-sm">
                Your note is stored in local browser storage. Export Diagnostics JSON to attach it to an issue.
              </p>
              <div className="flex items-center gap-2 pt-2">
                <button
                  type="button"
                  onClick={handleExportDiagnostics}
                  className="inline-flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-gray-200 dark:border-white/15 text-xs font-medium text-gray-700 dark:text-white/80 hover:bg-gray-100 dark:hover:bg-white/10 transition-colors"
                >
                  <Download className="w-3.5 h-3.5" aria-hidden="true" />
                  Export Diagnostics JSON
                </button>
                <button
                  type="button"
                  onClick={() => {
                    setSubmitted(false);
                    onClose();
                  }}
                  className="px-3 py-1.5 rounded-lg bg-blue-600 hover:bg-blue-500 text-xs font-medium text-white transition-colors"
                >
                  Done
                </button>
              </div>
            </div>
          ) : (
            <form onSubmit={handleSubmit} className="py-4 space-y-4">
              {/* Category selector */}
              {/* biome-ignore lint/a11y/useSemanticElements: pre-existing lint in migrated file */}
              <div className="flex gap-2" role="group" aria-label="Feedback category">
                {(["general", "bug", "feature"] as const).map((cat) => (
                  <button
                    key={cat}
                    type="button"
                    aria-pressed={category === cat}
                    onClick={() => setCategory(cat)}
                    className={`px-3 py-1 rounded-lg text-xs font-medium capitalize border transition-all ${
                      category === cat
                        ? "bg-blue-100 border-blue-200 text-blue-700 dark:bg-blue-600/20 dark:border-blue-500/40 dark:text-blue-300"
                        : "bg-gray-50 border-gray-200 text-gray-600 hover:text-gray-900 dark:bg-white/[0.03] dark:border-white/10 dark:text-white/60 dark:hover:text-white"
                    }`}
                  >
                    {cat === "bug" ? "Bug Report" : cat === "feature" ? "Feature Request" : "General"}
                  </button>
                ))}
              </div>

              {/* Text Area */}
              <div>
                <label htmlFor={textareaId} className="sr-only">
                  Feedback comments
                </label>
                <textarea
                  id={textareaId}
                  value={feedbackText}
                  onChange={(e) => setFeedbackText(e.target.value)}
                  placeholder="Share details, observed anomalies, or ideas..."
                  rows={4}
                  required
                  className="w-full bg-gray-50 dark:bg-[#181a1f] border border-gray-200 dark:border-white/10 rounded-xl p-3 text-xs text-gray-900 dark:text-white/90 placeholder-gray-400 dark:placeholder-white/30 focus:outline-none focus:border-blue-500/50 resize-none"
                />
              </div>

              {/* Actions & Diagnostics */}
              <div className="flex items-center justify-between pt-2">
                <button
                  type="button"
                  onClick={handleExportDiagnostics}
                  className="inline-flex items-center gap-1.5 text-xs text-gray-600 hover:text-gray-900 dark:text-white/55 dark:hover:text-white/85 transition-colors"
                >
                  <Download className="w-3.5 h-3.5" aria-hidden="true" />
                  Export Diagnostics JSON
                </button>

                <div className="flex items-center gap-2">
                  <button
                    type="button"
                    onClick={onClose}
                    className="px-3 py-1.5 rounded-lg text-xs text-gray-600 hover:text-gray-900 hover:bg-gray-100 dark:text-white/60 dark:hover:text-white dark:hover:bg-white/5 transition-colors"
                  >
                    Cancel
                  </button>
                  <button
                    type="submit"
                    disabled={!feedbackText.trim()}
                    className="inline-flex items-center gap-1.5 px-3.5 py-1.5 rounded-lg bg-blue-600 hover:bg-blue-500 disabled:opacity-40 disabled:cursor-not-allowed text-xs font-medium text-white transition-colors"
                  >
                    <Send className="w-3.5 h-3.5" aria-hidden="true" />
                    Submit
                  </button>
                </div>
              </div>
            </form>
          )}
        </motion.section>
      </div>
    </AnimatePresence>
  );
}
export default FeedbackModal;
