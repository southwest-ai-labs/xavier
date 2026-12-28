import {
  Clock,
  Edit3,
  ExternalLink,
  History,
  RotateCcw,
  Save,
  Tag,
  Trash2,
  X,
} from "lucide-react";
import { useCallback, useEffect, useState } from "react";
import { useEscapeDismiss } from "../hooks/useEscapeDismiss";
import type {
  MemoryEntry,
  MemoryLifecycleState,
  MemoryRestoreResponse,
  MemoryRevisionEntry,
  MemoryRevisionsResponse,
} from "../types";

interface MemoryDetailModalProps {
  memory: MemoryEntry;
  onClose: () => void;
  onSave?: (updatedContent: string) => Promise<void>;
  onDelete?: (id: string) => Promise<void>;
  onLoadRevisions?: (id: string) => Promise<MemoryRevisionsResponse>;
  onRestoreRevision?: (
    id: string,
    revision: number,
  ) => Promise<MemoryRestoreResponse>;
  onNavigateWikilink?: (target: string) => void;
}

const LIFECYCLE_BADGE_STYLES: Record<MemoryLifecycleState, string> = {
  active:
    "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border-emerald-500/20",
  archived:
    "bg-slate-500/10 text-slate-600 dark:text-slate-300 border-slate-500/20",
  paused:
    "bg-amber-500/10 text-amber-700 dark:text-amber-300 border-amber-500/20",
};

export default function MemoryDetailModal({
  memory,
  onClose,
  onSave,
  onDelete,
  onLoadRevisions,
  onRestoreRevision,
  onNavigateWikilink,
}: MemoryDetailModalProps) {
  const [activeTab, setActiveTab] = useState<"content" | "history">("content");
  const [isEditing, setIsEditing] = useState(false);
  const [content, setContent] = useState(memory.content);
  const [saving, setSaving] = useState(false);
  const [confirmingDelete, setConfirmingDelete] = useState(false);
  const [deleting, setDeleting] = useState(false);

  const [revisions, setRevisions] = useState<MemoryRevisionEntry[]>([]);
  const [currentRevision, setCurrentRevision] = useState<number>(
    memory.revision ?? 1,
  );
  const [loadingRevisions, setLoadingRevisions] = useState(false);
  const [revisionsError, setRevisionsError] = useState<string | null>(null);
  const [restoringRevision, setRestoringRevision] = useState<number | null>(
    null,
  );
  const [actionError, setActionError] = useState<string | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);

  const lifecycleState: MemoryLifecycleState =
    memory.lifecycle_state ?? "active";

  const fetchRevisions = useCallback(async () => {
    if (!onLoadRevisions) return;
    setLoadingRevisions(true);
    setRevisionsError(null);
    try {
      const res = await onLoadRevisions(memory.id);
      const sorted = [...(res.revisions ?? [])].sort(
        (a, b) => b.revision - a.revision,
      );
      setRevisions(sorted);
      setCurrentRevision(res.current_revision ?? sorted[0]?.revision ?? 1);
    } catch (err) {
      setRevisionsError(
        err instanceof Error ? err.message : "Failed to load revision history",
      );
    } finally {
      setLoadingRevisions(false);
    }
  }, [memory.id, onLoadRevisions]);

  useEffect(() => {
    if (activeTab === "history") {
      void fetchRevisions();
    }
  }, [activeTab, fetchRevisions]);

  useEscapeDismiss(true, onClose);

  // Parse inline wikilinks: [[Target]] or [[Target|Display]]
  const renderFormattedMarkdown = (raw: string) => {
    const parts = raw.split(/(\[\[[^\]]+\]\])/g);
    let offset = 0;
    return parts.map((part) => {
      const startOffset = offset;
      offset += part.length;
      const match = part.match(/^\[\[([^\]|]+)(?:\|([^\]]+))?\]\]$/);
      if (match) {
        const target = match[1].trim();
        const display = (match[2] || target).trim();
        return (
          <button
            key={`wikilink-${startOffset}`}
            type="button"
            onClick={() => onNavigateWikilink?.(target)}
            className="inline-flex items-center gap-1 text-emerald-600 dark:text-[#39ff14] hover:underline font-mono bg-emerald-500/10 dark:bg-[#39ff14]/10 px-1.5 py-0.5 rounded border border-emerald-500/20 dark:border-[#39ff14]/30 cursor-pointer text-xs align-baseline mx-0.5"
            title={`Go to [[${target}]]`}
          >
            <ExternalLink size={10} aria-hidden="true" />
            <span>{display}</span>
          </button>
        );
      }
      return <span key={`text-${startOffset}`}>{part}</span>;
    });
  };

  const handleSave = async () => {
    if (!onSave) return;
    setSaving(true);
    setActionError(null);
    setStatusMessage(null);
    try {
      await onSave(content);
      setIsEditing(false);
      setStatusMessage("Saved new revision.");
      if (onLoadRevisions) {
        await fetchRevisions();
      }
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : "Failed to save memory edits",
      );
    } finally {
      setSaving(false);
    }
  };

  const handleConfirmDelete = async () => {
    if (!onDelete) return;
    setDeleting(true);
    setActionError(null);
    try {
      await onDelete(memory.id);
      onClose();
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : "Failed to delete memory",
      );
      setDeleting(false);
    }
  };

  const handleRestore = async (revisionNumber: number) => {
    if (!onRestoreRevision) return;
    setRestoringRevision(revisionNumber);
    setActionError(null);
    setStatusMessage(null);
    try {
      const res = await onRestoreRevision(memory.id, revisionNumber);
      setContent(res.content);
      setCurrentRevision(res.revision);
      setIsEditing(false);
      setStatusMessage(
        `Restored revision v${revisionNumber} as v${res.revision}.`,
      );
      await fetchRevisions();
    } catch (err) {
      setActionError(
        err instanceof Error ? err.message : "Failed to restore revision",
      );
    } finally {
      setRestoringRevision(null);
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Memory details"
      className="fixed inset-0 z-[120] flex items-center justify-center p-4 pointer-events-auto font-sans"
    >
      <div
        aria-hidden="true"
        data-testid="memory-detail-backdrop"
        className="fixed inset-0 bg-black/70 backdrop-blur-md"
        onClick={onClose}
      />
      <div className="relative z-10 bg-white dark:bg-[#0a0a0a] border border-slate-200 dark:border-white/10 rounded-2xl w-full max-w-2xl max-h-[85vh] flex flex-col shadow-2xl overflow-hidden">
        {/* Header */}
        <div className="flex items-center justify-between px-6 py-4 border-b border-slate-200 dark:border-white/10 bg-slate-50/50 dark:bg-white/[0.02] gap-3 flex-wrap">
          <div className="flex items-center gap-2 flex-wrap">
            <span className="px-2.5 py-1 rounded-full text-xs font-bold uppercase tracking-wider bg-emerald-500/10 text-emerald-600 dark:text-[#39ff14] border border-emerald-500/20">
              {memory.kind}
            </span>
            <span
              data-testid="memory-detail-lifecycle-badge"
              className={`px-2.5 py-1 rounded-full text-xs font-semibold uppercase tracking-wider border ${LIFECYCLE_BADGE_STYLES[lifecycleState]}`}
            >
              {lifecycleState}
            </span>
            <span className="text-xs font-mono text-slate-500 dark:text-white/40">
              ID: {memory.id.slice(0, 8)}...
            </span>
          </div>
          <div className="flex items-center gap-2 flex-wrap">
            {activeTab === "content" &&
              (!isEditing ? (
                <button
                  type="button"
                  onClick={() => setIsEditing(true)}
                  className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-slate-200 dark:border-white/10 text-xs font-mono text-slate-700 dark:text-white/70 hover:bg-slate-100 dark:hover:bg-white/5 transition-colors cursor-pointer"
                >
                  <Edit3 size={13} aria-hidden="true" />
                  Edit Note
                </button>
              ) : (
                <button
                  type="button"
                  disabled={saving}
                  onClick={handleSave}
                  className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg bg-emerald-500 dark:bg-[#39ff14] text-white dark:text-black font-bold text-xs font-mono hover:opacity-90 transition-opacity cursor-pointer disabled:opacity-50"
                >
                  <Save size={13} aria-hidden="true" />
                  {saving ? "Saving..." : "Save"}
                </button>
              ))}
            {onDelete &&
              (!confirmingDelete ? (
                <button
                  type="button"
                  onClick={() => setConfirmingDelete(true)}
                  className="flex items-center gap-1.5 px-3 py-1.5 rounded-lg border border-red-200 dark:border-red-500/30 text-xs font-mono text-red-600 dark:text-red-400 hover:bg-red-50 dark:hover:bg-red-500/10 transition-colors cursor-pointer"
                  aria-label="Delete memory"
                >
                  <Trash2 size={13} aria-hidden="true" />
                  Delete
                </button>
              ) : (
                <div className="flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={deleting}
                    onClick={handleConfirmDelete}
                    className="px-2.5 py-1.5 rounded-lg bg-red-600 text-white text-xs font-mono font-bold hover:bg-red-700 transition-colors cursor-pointer disabled:opacity-50"
                  >
                    {deleting ? "Deleting..." : "Confirm Delete"}
                  </button>
                  <button
                    type="button"
                    disabled={deleting}
                    onClick={() => setConfirmingDelete(false)}
                    className="px-2.5 py-1.5 rounded-lg border border-slate-200 dark:border-white/10 text-xs font-mono text-slate-600 dark:text-white/60 hover:bg-slate-100 dark:hover:bg-white/5 transition-colors cursor-pointer"
                  >
                    Cancel
                  </button>
                </div>
              ))}
            <button
              type="button"
              onClick={onClose}
              className="p-1.5 rounded-lg text-slate-400 hover:text-slate-900 dark:text-white/40 dark:hover:text-white hover:bg-slate-100 dark:hover:bg-white/5 transition-colors cursor-pointer"
              aria-label="Close note preview"
            >
              <X size={18} aria-hidden="true" />
            </button>
          </div>
        </div>

        {/* Note Metadata Bar & Tabs */}
        <div className="px-6 py-2.5 bg-slate-100/50 dark:bg-white/[0.01] border-b border-slate-200 dark:border-white/5 flex items-center justify-between gap-4 text-xs font-mono text-slate-500 dark:text-white/50 flex-wrap">
          <div className="flex items-center gap-4 flex-wrap">
            <div className="flex items-center gap-1">
              <Tag size={12} aria-hidden="true" />
              <span>Priority: {memory.priority || "medium"}</span>
            </div>
            <div>Source: {memory.source || "panel-ui"}</div>
            <div>Created: {new Date(memory.created_at).toLocaleString()}</div>
          </div>
          <div className="flex items-center gap-1" role="tablist">
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === "content"}
              onClick={() => setActiveTab("content")}
              className={`px-2.5 py-1 rounded-md text-xs font-mono transition-colors cursor-pointer ${
                activeTab === "content"
                  ? "bg-emerald-500/15 text-emerald-700 dark:text-[#39ff14] font-semibold"
                  : "text-slate-500 dark:text-white/50 hover:text-slate-900 dark:hover:text-white"
              }`}
            >
              Content
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={activeTab === "history"}
              onClick={() => {
                setIsEditing(false);
                setActiveTab("history");
              }}
              className={`flex items-center gap-1 px-2.5 py-1 rounded-md text-xs font-mono transition-colors cursor-pointer ${
                activeTab === "history"
                  ? "bg-emerald-500/15 text-emerald-700 dark:text-[#39ff14] font-semibold"
                  : "text-slate-500 dark:text-white/50 hover:text-slate-900 dark:hover:text-white"
              }`}
            >
              <History size={12} aria-hidden="true" />
              History
            </button>
          </div>
        </div>

        {/* Status / Error Banner */}
        {(actionError || statusMessage) && (
          <div
            className={`px-6 py-2 text-xs font-mono border-b ${
              actionError
                ? "bg-red-500/10 text-red-600 dark:text-red-400 border-red-500/20"
                : "bg-emerald-500/10 text-emerald-700 dark:text-emerald-300 border-emerald-500/20"
            }`}
          >
            {actionError || statusMessage}
          </div>
        )}

        {/* Body */}
        <div className="p-6 flex-1 overflow-y-auto">
          {activeTab === "content" ? (
            isEditing ? (
              <textarea
                value={content}
                onChange={(e) => setContent(e.target.value)}
                aria-label="Edit memory content"
                rows={14}
                className="w-full h-full p-4 rounded-xl border border-slate-200 dark:border-white/10 bg-slate-50/50 dark:bg-black/50 text-slate-900 dark:text-white text-sm font-mono resize-none focus:outline-none focus:border-emerald-500 dark:focus:border-[#39ff14] transition-colors"
              />
            ) : (
              <div className="prose dark:prose-invert max-w-none text-sm text-slate-800 dark:text-white/90 leading-relaxed font-sans whitespace-pre-wrap">
                {renderFormattedMarkdown(content)}
              </div>
            )
          ) : (
            <div className="space-y-3" data-testid="memory-history-panel">
              {loadingRevisions ? (
                <div className="text-sm text-slate-500 dark:text-white/50">
                  Loading revision history...
                </div>
              ) : revisionsError ? (
                <div className="text-sm text-red-500">
                  Error: {revisionsError}
                </div>
              ) : revisions.length === 0 ? (
                <div className="text-sm text-slate-500 dark:text-white/40 py-6 text-center">
                  No revisions recorded yet.
                </div>
              ) : (
                revisions.map((rev) => {
                  const isCurrent = rev.revision === currentRevision;
                  const restoredFrom =
                    typeof rev.metadata?.restored_from_revision === "number"
                      ? rev.metadata.restored_from_revision
                      : null;
                  return (
                    <div
                      key={rev.revision}
                      className="rounded-xl border border-slate-200 dark:border-white/10 bg-slate-50/60 dark:bg-white/[0.03] p-4 space-y-2"
                    >
                      <div className="flex items-center justify-between gap-2 flex-wrap">
                        <div className="flex items-center gap-2 text-xs font-mono">
                          <span className="font-bold text-slate-800 dark:text-white">
                            v{rev.revision}
                          </span>
                          {isCurrent && (
                            <span className="px-2 py-0.5 rounded-full text-[10px] font-bold uppercase bg-emerald-500/15 text-emerald-700 dark:text-[#39ff14] border border-emerald-500/20">
                              Current
                            </span>
                          )}
                          {restoredFrom !== null && (
                            <span className="px-2 py-0.5 rounded-full text-[10px] font-mono bg-blue-500/10 text-blue-600 dark:text-blue-300 border border-blue-500/20">
                              Restored from v{restoredFrom}
                            </span>
                          )}
                          <span className="inline-flex items-center gap-1 text-slate-500 dark:text-white/40">
                            <Clock size={11} aria-hidden="true" />
                            {new Date(rev.recorded_at).toLocaleString()}
                          </span>
                        </div>
                        {!isCurrent && onRestoreRevision && (
                          <button
                            type="button"
                            disabled={restoringRevision !== null}
                            onClick={() => handleRestore(rev.revision)}
                            className="inline-flex items-center gap-1.5 px-2.5 py-1 rounded-lg border border-emerald-500/30 bg-emerald-500/10 text-emerald-700 dark:text-[#39ff14] text-xs font-mono font-semibold hover:bg-emerald-500/20 transition-colors cursor-pointer disabled:opacity-50"
                          >
                            <RotateCcw size={12} aria-hidden="true" />
                            {restoringRevision === rev.revision
                              ? "Restoring..."
                              : "Restore"}
                          </button>
                        )}
                      </div>
                      <p className="text-xs sm:text-sm text-slate-700 dark:text-white/80 whitespace-pre-wrap line-clamp-4 font-sans">
                        {rev.content}
                      </p>
                    </div>
                  );
                })
              )}
            </div>
          )}
        </div>

        {/* Footer Obsidian-style tip */}
        <div className="px-6 py-3 border-t border-slate-200 dark:border-white/5 bg-slate-50/50 dark:bg-white/[0.01] flex items-center justify-between text-[11px] font-mono text-slate-400 dark:text-white/30">
          <span>Obsidian-compatible Wikilinks: [[Note Name]]</span>
          <span>Markdown + YAML Frontmatter supported</span>
        </div>
      </div>
    </div>
  );
}
