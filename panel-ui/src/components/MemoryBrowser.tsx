import {
  Archive,
  CheckSquare,
  ChevronLeft,
  ChevronRight,
  Download,
  Filter,
  Pause,
  Play,
  Plus,
  Search,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import type React from "react";
import { memo, useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiClient } from "../api/client";
import { useDebounce } from "../hooks/useDebounce";
import type {
  BulkImportItem,
  BulkLifecycleAction,
  MemoryEntry,
  MemoryLifecycleState,
} from "../types";
import { parseMarkdownVault } from "../utils/markdownVault";
import MemoryDetailModal from "./MemoryDetailModal";

const PAGE_SIZE = 20;
const IMPORT_BATCH_SIZE = 100;

const KIND_OPTIONS = [
  "",
  "note",
  "fact",
  "preference",
  "context",
  "task",
  "agent",
];

type StatusFilterValue = "active" | "archived" | "paused" | "all";

const STATUS_FILTER_OPTIONS: Array<{ value: StatusFilterValue; label: string }> = [
  { value: "active", label: "Active" },
  { value: "archived", label: "Archived" },
  { value: "paused", label: "Paused" },
  { value: "all", label: "All statuses" },
];

function lifecycleStatesForFilter(
  statusFilter: StatusFilterValue,
): MemoryLifecycleState[] | undefined {
  switch (statusFilter) {
    case "archived":
      return ["archived"];
    case "paused":
      return ["paused"];
    case "all":
      return ["active", "archived", "paused"];
    default:
      return undefined;
  }
}

function getActiveWorkspaceId(): string | undefined {
  if (typeof localStorage === "undefined") return undefined;
  const ws = localStorage.getItem("xavier_active_workspace")?.trim();
  return ws || undefined;
}

interface MemoryBrowserProps {
  token: string;
}

export default function MemoryBrowser({ token }: MemoryBrowserProps) {
  const api = useMemo(() => new ApiClient(token), [token]);
  const [query, setQuery] = useState("");
  const [kind, setKind] = useState("");
  const [statusFilter, setStatusFilter] = useState<StatusFilterValue>("active");
  const [memories, setMemories] = useState<MemoryEntry[]>([]);
  const [page, setPage] = useState(1);
  const [loading, setLoading] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [selectedMemory, setSelectedMemory] = useState<MemoryEntry | null>(null);

  // Bulk selection state
  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set());
  const [bulkPending, setBulkPending] = useState(false);
  const [confirmBulkDelete, setConfirmBulkDelete] = useState(false);

  // Import Vault state
  const importInputRef = useRef<HTMLInputElement | null>(null);
  const [pendingImport, setPendingImport] = useState<{
    fileNames: string[];
    items: BulkImportItem[];
  } | null>(null);
  const [importing, setImporting] = useState(false);

  // Add memory form
  const [showAdd, setShowAdd] = useState(false);
  const [newContent, setNewContent] = useState("");
  const [newKind, setNewKind] = useState("note");
  const [adding, setAdding] = useState(false);
  const debouncedQuery = useDebounce(query, 300);

  const doSearch = useCallback(
    (q: string, k: string, s: StatusFilterValue, p: number) => {
      setLoading(true);
      setError(null);
      const workspaceId = getActiveWorkspaceId();
      const lifecycleStates = lifecycleStatesForFilter(s);
      const offset = (p - 1) * PAGE_SIZE;

      api
        .searchMemories(
          q,
          k || undefined,
          PAGE_SIZE,
          workspaceId,
          lifecycleStates,
          offset > 0 ? offset : undefined,
        )
        .then((results) => {
          setMemories(results);
        })
        .catch((e: Error) => setError(e.message))
        .finally(() => setLoading(false));
    },
    [api],
  );

  useEffect(() => {
    setSelectedIds(new Set());
    setConfirmBulkDelete(false);
    doSearch(debouncedQuery, kind, statusFilter, page);

    const handleWorkspaceChange = () => {
      setSelectedIds(new Set());
      setConfirmBulkDelete(false);
      doSearch(debouncedQuery, kind, statusFilter, page);
    };

    window.addEventListener("xavier:workspace-changed", handleWorkspaceChange);
    return () => {
      window.removeEventListener(
        "xavier:workspace-changed",
        handleWorkspaceChange,
      );
    };
  }, [debouncedQuery, kind, statusFilter, page, doSearch]);

  const handleToggleSelect = useCallback((id: string) => {
    setSelectedIds((prev) => {
      const next = new Set(prev);
      if (next.has(id)) {
        next.delete(id);
      } else {
        next.add(id);
      }
      return next;
    });
    setConfirmBulkDelete(false);
  }, []);

  const handleOpenMemory = useCallback((memory: MemoryEntry) => {
    setSelectedMemory(memory);
  }, []);

  const allVisibleSelected =
    memories.length > 0 && memories.every((m) => selectedIds.has(m.id));

  const handleToggleSelectAll = () => {
    if (allVisibleSelected) {
      setSelectedIds(new Set());
    } else {
      setSelectedIds(new Set(memories.map((m) => m.id)));
    }
    setConfirmBulkDelete(false);
  };

  const handleClearSelection = () => {
    setSelectedIds(new Set());
    setConfirmBulkDelete(false);
  };

  const handleBulkLifecycle = async (action: BulkLifecycleAction) => {
    const ids = Array.from(selectedIds);
    if (ids.length === 0) return;
    setBulkPending(true);
    setError(null);
    setStatusMessage(null);
    try {
      const res = await api.bulkLifecycleMemories(ids, action);
      const actionLabel =
        action === "archive"
          ? "Archived"
          : action === "pause"
            ? "Paused"
            : "Resumed";
      if (res.failed.length > 0) {
        const failureSummary = res.failed
          .slice(0, 3)
          .map((f) => `${f.id}: ${f.error}`)
          .join("; ");
        setStatusMessage(
          `${actionLabel} ${res.succeeded.length}/${res.total} memories (${res.failed.length} failed: ${failureSummary}).`,
        );
      } else {
        setStatusMessage(`${actionLabel} ${res.succeeded.length} memories.`);
      }
      setSelectedIds(new Set());
      setConfirmBulkDelete(false);
      doSearch(debouncedQuery, kind, statusFilter, page);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : `Bulk ${action} action failed`,
      );
    } finally {
      setBulkPending(false);
    }
  };

  const handleBulkDeleteConfirm = async () => {
    const ids = Array.from(selectedIds);
    if (ids.length === 0) return;
    setBulkPending(true);
    setError(null);
    setStatusMessage(null);
    try {
      const res = await api.bulkDeleteMemories(ids);
      if (res.failed.length > 0) {
        const failureSummary = res.failed
          .slice(0, 3)
          .map((f) => `${f.id}: ${f.error}`)
          .join("; ");
        setStatusMessage(
          `Deleted ${res.succeeded.length}/${res.total} memories (${res.failed.length} failed: ${failureSummary}).`,
        );
      } else {
        setStatusMessage(`Deleted ${res.succeeded.length} memories.`);
      }
      setSelectedIds(new Set());
      setConfirmBulkDelete(false);
      doSearch(debouncedQuery, kind, statusFilter, page);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Bulk delete failed");
    } finally {
      setBulkPending(false);
    }
  };

  const handleAdd = async (e: React.FormEvent) => {
    e.preventDefault();
    if (!newContent.trim()) return;
    setAdding(true);
    try {
      await api.addMemory(newContent.trim(), newKind);
      setNewContent("");
      setShowAdd(false);
      doSearch(debouncedQuery, kind, statusFilter, page);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to add memory");
    } finally {
      setAdding(false);
    }
  };

  const handleExportVault = async () => {
    setExporting(true);
    try {
      const res = await api.exportMarkdownVault();
      if (res?.notes && res.notes.length > 0) {
        const vaultText = res.notes.map((n) => n.markdown).join("\n\n---\n\n");
        const blob = new Blob([vaultText], {
          type: "text/markdown;charset=utf-8",
        });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = `xavier-vault-${res.workspace_id || "default"}-${new Date().toISOString().slice(0, 10)}.md`;
        a.click();
        URL.revokeObjectURL(url);
      } else {
        const fallbackText = memories
          .map(
            (m) =>
              `---\nid: "${m.id}"\nkind: "${m.kind}"\ncreated_at: "${m.created_at}"\n---\n\n${m.content}`,
          )
          .join("\n\n---\n\n");
        const blob = new Blob([fallbackText], {
          type: "text/markdown;charset=utf-8",
        });
        const url = URL.createObjectURL(blob);
        const a = document.createElement("a");
        a.href = url;
        a.download = `xavier-memories-${new Date().toISOString().slice(0, 10)}.md`;
        a.click();
        URL.revokeObjectURL(url);
      }
    } catch (err) {
      console.error("Vault export failed:", err);
    } finally {
      setExporting(false);
    }
  };

  const handleImportFilesSelected = async (
    e: React.ChangeEvent<HTMLInputElement>,
  ) => {
    const files = Array.from(e.target.files ?? []);
    e.target.value = "";
    if (files.length === 0) return;

    setError(null);
    setStatusMessage(null);

    try {
      const parsedItems: BulkImportItem[] = [];
      const fileNames: string[] = [];
      for (const file of files) {
        fileNames.push(file.name);
        const text = await file.text();
        parsedItems.push(...parseMarkdownVault(text, file.name));
      }

      if (parsedItems.length === 0) {
        setError("No valid Markdown notes were found in the selected file(s).");
        return;
      }

      setPendingImport({ fileNames, items: parsedItems });
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to parse Markdown files",
      );
    }
  };

  const handleConfirmImport = async () => {
    if (!pendingImport || pendingImport.items.length === 0) return;
    setImporting(true);
    setError(null);
    setStatusMessage(null);

    let totalImported = 0;
    let totalFailed = 0;
    try {
      for (
        let i = 0;
        i < pendingImport.items.length;
        i += IMPORT_BATCH_SIZE
      ) {
        const batch = pendingImport.items.slice(i, i + IMPORT_BATCH_SIZE);
        const res = await api.bulkImportMemories(batch);
        totalImported += res.imported;
        totalFailed += res.failed_count;
      }

      if (totalFailed > 0) {
        setStatusMessage(
          `Imported ${totalImported} memories (${totalFailed} failed).`,
        );
      } else {
        setStatusMessage(`Imported ${totalImported} memories from vault.`);
      }
      setPendingImport(null);
      setPage(1);
      doSearch(debouncedQuery, kind, statusFilter, 1);
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to import vault notes",
      );
    } finally {
      setImporting(false);
    }
  };

  return (
    <div className="flex flex-col h-full p-4 sm:p-6 text-slate-900 dark:text-white space-y-4 sm:space-y-6 overflow-y-auto">
      <div className="flex flex-col sm:flex-row items-start sm:items-center justify-between gap-4">
        <div>
          <h2 className="text-2xl sm:text-3xl font-light tracking-tight">
            Memory Browser
          </h2>
          <p className="text-xs sm:text-sm text-slate-600 dark:text-white/40 mt-1">
            Search and browse the shared memory store
          </p>
        </div>
        <div className="flex items-center gap-2 flex-wrap">
          <input
            ref={importInputRef}
            type="file"
            accept=".md,.markdown,.txt"
            multiple
            onChange={handleImportFilesSelected}
            className="hidden"
            aria-label="Import Markdown vault files"
            data-testid="import-vault-input"
          />
          <button
            onClick={() => importInputRef.current?.click()}
            disabled={importing}
            type="button"
            aria-label="Import Vault"
            className="flex items-center gap-1.5 px-3 sm:px-4 py-2 bg-slate-100 dark:bg-white/10 text-slate-800 dark:text-white rounded-xl text-xs sm:text-sm font-semibold hover:bg-slate-200 dark:hover:bg-white/20 transition-all border border-slate-200 dark:border-white/10 cursor-pointer disabled:opacity-50"
          >
            <Upload size={15} aria-hidden="true" />
            {importing ? "Importing..." : "Import Vault"}
          </button>
          <button
            onClick={handleExportVault}
            disabled={exporting}
            type="button"
            aria-label="Export Vault"
            className="flex items-center gap-1.5 px-3 sm:px-4 py-2 bg-slate-100 dark:bg-white/10 text-slate-800 dark:text-white rounded-xl text-xs sm:text-sm font-semibold hover:bg-slate-200 dark:hover:bg-white/20 transition-all border border-slate-200 dark:border-white/10 cursor-pointer disabled:opacity-50"
          >
            <Download size={15} aria-hidden="true" />
            {exporting ? "Exporting..." : "Export Vault"}
          </button>
          <button
            onClick={() => setShowAdd(!showAdd)}
            type="button"
            aria-label="Add Memory"
            className="flex items-center gap-2 px-3 sm:px-4 py-2 bg-emerald-500 dark:bg-[#39ff14] text-white dark:text-black rounded-xl text-xs sm:text-sm font-bold hover:shadow-[0_0_15px_rgba(57,255,20,0.4)] transition-all cursor-pointer"
          >
            <Plus size={16} aria-hidden="true" />
            Add Memory
          </button>
        </div>
      </div>

      {/* Import Vault Preview */}
      {pendingImport && (
        <div
          data-testid="import-vault-preview"
          className="bg-emerald-500/5 dark:bg-emerald-500/10 border border-emerald-500/30 rounded-2xl p-4 flex flex-col sm:flex-row items-start sm:items-center justify-between gap-3"
        >
          <div className="space-y-1">
            <div className="text-sm font-semibold text-slate-900 dark:text-white">
              Ready to import {pendingImport.items.length}{" "}
              {pendingImport.items.length === 1 ? "memory" : "memories"} from{" "}
              {pendingImport.fileNames.join(", ")}
            </div>
            <div className="text-xs text-slate-600 dark:text-white/60">
              Notes will be added to the active workspace with their parsed
              frontmatter metadata.
            </div>
          </div>
          <div className="flex items-center gap-2">
            <button
              type="button"
              disabled={importing}
              onClick={handleConfirmImport}
              className="px-3.5 py-2 rounded-xl bg-emerald-500 dark:bg-[#39ff14] text-white dark:text-black text-xs font-bold hover:opacity-90 transition-opacity cursor-pointer disabled:opacity-50"
            >
              {importing
                ? "Importing..."
                : `Confirm Import (${pendingImport.items.length})`}
            </button>
            <button
              type="button"
              disabled={importing}
              onClick={() => setPendingImport(null)}
              className="px-3 py-2 rounded-xl border border-slate-200 dark:border-white/10 text-xs font-semibold text-slate-700 dark:text-white/70 hover:bg-slate-100 dark:hover:bg-white/10 transition-colors cursor-pointer"
            >
              Cancel
            </button>
          </div>
        </div>
      )}

      {/* Add Memory Form */}
      {showAdd && (
        <form
          onSubmit={handleAdd}
          className="bg-white/80 dark:bg-black/40 backdrop-blur-md rounded-2xl border border-slate-200 dark:border-white/10 p-4 sm:p-5 space-y-4 shadow-sm"
        >
          <div className="flex items-center justify-between">
            <h3 className="font-semibold text-slate-900 dark:text-white/90">
              Add New Memory
            </h3>
            <button
              type="button"
              onClick={() => setShowAdd(false)}
              aria-label="Close add memory form"
            >
              <X
                size={16}
                className="text-slate-400 dark:text-white/40 hover:text-slate-900 dark:hover:text-white"
                aria-hidden="true"
              />
            </button>
          </div>
          <textarea
            value={newContent}
            onChange={(e) => setNewContent(e.target.value)}
            placeholder="Memory content..."
            aria-label="Memory content"
            rows={3}
            className="w-full px-3 py-2 rounded-xl border border-slate-200 dark:border-white/10 bg-white/90 dark:bg-black/50 text-slate-900 dark:text-white text-sm resize-none focus:outline-none focus:border-emerald-500 dark:focus:border-[#39ff14] transition-colors"
          />
          <div className="flex flex-col sm:flex-row items-stretch sm:items-center gap-3">
            <select
              value={newKind}
              onChange={(e) => setNewKind(e.target.value)}
              aria-label="Memory kind"
              className="px-3 py-2 rounded-xl border border-slate-200 dark:border-white/10 bg-white dark:bg-black/50 text-slate-900 dark:text-white text-sm focus:outline-none focus:border-emerald-500 dark:focus:border-[#39ff14] appearance-none cursor-pointer"
            >
              {KIND_OPTIONS.slice(1).map((k) => (
                <option
                  key={k}
                  value={k}
                  className="bg-white dark:bg-stone-900 text-slate-900 dark:text-white"
                >
                  {k}
                </option>
              ))}
            </select>
            <button
              type="submit"
              disabled={adding || !newContent.trim()}
              className="px-4 py-2 bg-emerald-500 dark:bg-[#39ff14] text-white dark:text-black rounded-xl text-sm font-bold hover:shadow-[0_0_10px_rgba(57,255,20,0.4)] disabled:opacity-50 transition-all"
            >
              {adding ? "Saving..." : "Save"}
            </button>
          </div>
        </form>
      )}

      {/* Search & Filters */}
      <div className="flex flex-col sm:flex-row gap-3 md:gap-4 lg:gap-6">
        <div className="relative flex-1">
          <Search
            size={16}
            className="absolute left-3 top-1/2 -translate-y-1/2 text-slate-400 dark:text-white/40"
            aria-hidden="true"
          />
          <input
            type="text"
            value={query}
            onChange={(e) => {
              setQuery(e.target.value);
              setPage(1);
            }}
            placeholder="Search memories..."
            aria-label="Search memories"
            className="w-full pl-9 pr-4 py-2 rounded-xl border border-slate-200 dark:border-white/10 bg-white/80 dark:bg-black/30 text-slate-900 dark:text-white text-sm focus:outline-none focus:border-emerald-500 dark:focus:border-[#39ff14] transition-colors"
          />
        </div>
        <div className="flex items-center gap-2 flex-wrap">
          <Filter
            size={16}
            className="text-slate-400 dark:text-white/40"
            aria-hidden="true"
          />
          <select
            value={kind}
            onChange={(e) => {
              setKind(e.target.value);
              setPage(1);
            }}
            aria-label="Filter by kind"
            className="px-3 py-2 rounded-xl border border-slate-200 dark:border-white/10 bg-white/80 dark:bg-black/30 text-slate-900 dark:text-white text-sm focus:outline-none focus:border-emerald-500 dark:focus:border-[#39ff14] appearance-none cursor-pointer min-w-[120px]"
          >
            <option
              value=""
              className="bg-white dark:bg-stone-900 text-slate-900 dark:text-white"
            >
              All kinds
            </option>
            {KIND_OPTIONS.slice(1).map((k) => (
              <option
                key={k}
                value={k}
                className="bg-white dark:bg-stone-900 text-slate-900 dark:text-white"
              >
                {k}
              </option>
            ))}
          </select>
          <select
            value={statusFilter}
            onChange={(e) => {
              setStatusFilter(e.target.value as StatusFilterValue);
              setPage(1);
            }}
            aria-label="Filter by status"
            className="px-3 py-2 rounded-xl border border-slate-200 dark:border-white/10 bg-white/80 dark:bg-black/30 text-slate-900 dark:text-white text-sm focus:outline-none focus:border-emerald-500 dark:focus:border-[#39ff14] appearance-none cursor-pointer min-w-[130px]"
          >
            {STATUS_FILTER_OPTIONS.map((opt) => (
              <option
                key={opt.value}
                value={opt.value}
                className="bg-white dark:bg-stone-900 text-slate-900 dark:text-white"
              >
                {opt.label}
              </option>
            ))}
          </select>
        </div>
      </div>

      {/* Select All & Contextual Bulk Lifecycle Toolbar */}
      {memories.length > 0 && (
        <div className="flex flex-col sm:flex-row sm:items-center justify-between gap-3">
          <label className="inline-flex items-center gap-2 text-xs sm:text-sm text-slate-600 dark:text-white/70 cursor-pointer select-none">
            <input
              type="checkbox"
              checked={allVisibleSelected}
              onChange={handleToggleSelectAll}
              aria-label="Select all memories on this page"
              className="w-4 h-4 rounded border-slate-300 dark:border-white/20 accent-emerald-500 cursor-pointer"
            />
            <CheckSquare size={14} aria-hidden="true" />
            <span>Select All ({memories.length})</span>
          </label>

          {selectedIds.size > 0 && (
            <div
              data-testid="bulk-lifecycle-toolbar"
              className="flex items-center gap-2 flex-wrap px-3 py-2 rounded-xl bg-slate-100 dark:bg-white/10 border border-slate-200 dark:border-white/15"
            >
              <span className="text-xs font-mono font-semibold text-slate-700 dark:text-white/90 mr-1">
                {selectedIds.size} selected
              </span>
              <button
                type="button"
                disabled={bulkPending}
                onClick={() => handleBulkLifecycle("archive")}
                className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg bg-white dark:bg-black/40 border border-slate-200 dark:border-white/10 text-xs font-semibold text-slate-700 dark:text-white hover:bg-slate-50 dark:hover:bg-white/10 transition-colors cursor-pointer disabled:opacity-50"
              >
                <Archive size={13} aria-hidden="true" />
                Archive
              </button>
              <button
                type="button"
                disabled={bulkPending}
                onClick={() => handleBulkLifecycle("pause")}
                className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg bg-white dark:bg-black/40 border border-slate-200 dark:border-white/10 text-xs font-semibold text-amber-700 dark:text-amber-300 hover:bg-amber-50 dark:hover:bg-amber-500/10 transition-colors cursor-pointer disabled:opacity-50"
              >
                <Pause size={13} aria-hidden="true" />
                Pause
              </button>
              <button
                type="button"
                disabled={bulkPending}
                onClick={() => handleBulkLifecycle("resume")}
                className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg bg-white dark:bg-black/40 border border-slate-200 dark:border-white/10 text-xs font-semibold text-emerald-700 dark:text-[#39ff14] hover:bg-emerald-50 dark:hover:bg-emerald-500/10 transition-colors cursor-pointer disabled:opacity-50"
              >
                <Play size={13} aria-hidden="true" />
                Resume
              </button>
              {!confirmBulkDelete ? (
                <button
                  type="button"
                  disabled={bulkPending}
                  onClick={() => setConfirmBulkDelete(true)}
                  className="inline-flex items-center gap-1 px-2.5 py-1.5 rounded-lg bg-red-500/10 border border-red-500/30 text-xs font-semibold text-red-600 dark:text-red-400 hover:bg-red-500/20 transition-colors cursor-pointer disabled:opacity-50"
                >
                  <Trash2 size={13} aria-hidden="true" />
                  Delete
                </button>
              ) : (
                <div className="inline-flex items-center gap-1.5">
                  <button
                    type="button"
                    disabled={bulkPending}
                    onClick={handleBulkDeleteConfirm}
                    className="px-2.5 py-1.5 rounded-lg bg-red-600 text-white text-xs font-bold hover:bg-red-700 transition-colors cursor-pointer disabled:opacity-50"
                  >
                    Confirm Delete ({selectedIds.size})
                  </button>
                  <button
                    type="button"
                    disabled={bulkPending}
                    onClick={() => setConfirmBulkDelete(false)}
                    className="px-2 py-1.5 rounded-lg border border-slate-200 dark:border-white/10 text-xs text-slate-600 dark:text-white/70 hover:bg-slate-200 dark:hover:bg-white/10 cursor-pointer"
                  >
                    Cancel
                  </button>
                </div>
              )}
              <button
                type="button"
                disabled={bulkPending}
                onClick={handleClearSelection}
                className="px-2 py-1.5 rounded-lg text-xs text-slate-500 dark:text-white/60 hover:text-slate-900 dark:hover:text-white transition-colors cursor-pointer"
              >
                Clear Selection
              </button>
            </div>
          )}
        </div>
      )}

      {/* Status & Error feedback */}
      {statusMessage && (
        <div
          role="status"
          className="px-4 py-2.5 rounded-xl bg-emerald-500/10 border border-emerald-500/20 text-emerald-700 dark:text-emerald-300 text-sm flex items-center justify-between"
        >
          <span>{statusMessage}</span>
          <button
            type="button"
            onClick={() => setStatusMessage(null)}
            aria-label="Dismiss status message"
            className="text-emerald-700/60 dark:text-emerald-300/60 hover:text-emerald-900 dark:hover:text-emerald-100 cursor-pointer"
          >
            <X size={14} aria-hidden="true" />
          </button>
        </div>
      )}
      {error && <div className="text-red-500 text-sm">Error: {error}</div>}

      {/* Loading */}
      {loading && (
        <div className="text-slate-500 dark:text-white/40 text-sm">
          Searching...
        </div>
      )}

      {/* Results */}
      {!loading && (
        <>
          {memories.length === 0 ? (
            <div className="text-center py-12 text-slate-400 dark:text-white/20">
              No memories found
            </div>
          ) : (
            <div className="grid grid-cols-1 md:grid-cols-2 gap-3 sm:gap-4 lg:gap-6">
              {memories.map((m) => (
                <MemoryCard
                  key={m.id}
                  memory={m}
                  selected={selectedIds.has(m.id)}
                  onToggleSelect={handleToggleSelect}
                  onSelect={handleOpenMemory}
                />
              ))}
            </div>
          )}

          {/* Pagination */}
          {memories.length > 0 && (
            <div className="flex items-center justify-center gap-3 pt-4 pb-8">
              <button
                type="button"
                onClick={() => setPage((p) => Math.max(1, p - 1))}
                disabled={page === 1}
                aria-label="Previous page"
                className="p-2 rounded-xl border border-slate-200 dark:border-white/10 text-slate-600 dark:text-white/60 disabled:opacity-20 hover:bg-slate-100 dark:hover:bg-white/5 transition-colors"
              >
                <ChevronLeft size={16} aria-hidden="true" />
              </button>
              <span className="text-sm text-slate-500 dark:text-white/40 font-mono">
                Page {page}
              </span>
              <button
                type="button"
                onClick={() => setPage((p) => p + 1)}
                disabled={memories.length < PAGE_SIZE}
                aria-label="Next page"
                className="p-2 rounded-xl border border-slate-200 dark:border-white/10 text-slate-600 dark:text-white/60 disabled:opacity-20 hover:bg-slate-100 dark:hover:bg-white/5 transition-colors"
              >
                <ChevronRight size={16} aria-hidden="true" />
              </button>
            </div>
          )}
        </>
      )}

      {/* Obsidian-style Markdown Memory Detail Modal */}
      {selectedMemory && (
        <MemoryDetailModal
          memory={selectedMemory}
          onClose={() => setSelectedMemory(null)}
          onSave={async (updatedContent) => {
            await api.updateMemory(selectedMemory.id, updatedContent);
            setSelectedMemory((prev) =>
              prev ? { ...prev, content: updatedContent } : null,
            );
            doSearch(debouncedQuery, kind, statusFilter, page);
          }}
          onDelete={async (id) => {
            await api.deleteMemory(id);
            setSelectedIds((prev) => {
              if (!prev.has(id)) return prev;
              const next = new Set(prev);
              next.delete(id);
              return next;
            });
            setStatusMessage("Memory deleted.");
            doSearch(debouncedQuery, kind, statusFilter, page);
          }}
          onLoadRevisions={(id) => api.getMemoryRevisions(id)}
          onRestoreRevision={async (id, revision) => {
            const res = await api.restoreMemoryRevision(id, revision);
            setSelectedMemory((prev) =>
              prev
                ? { ...prev, content: res.content, revision: res.revision }
                : null,
            );
            doSearch(debouncedQuery, kind, statusFilter, page);
            return res;
          }}
          onNavigateWikilink={(target) => {
            setQuery(target);
            setPage(1);
            setSelectedMemory(null);
          }}
        />
      )}
    </div>
  );
}

const KIND_COLOR: Record<string, string> = {
  note: "bg-blue-500/10 text-blue-600 dark:text-blue-400 border-blue-500/20",
  document: "bg-blue-500/10 text-blue-600 dark:text-blue-400 border-blue-500/20",
  fact: "bg-emerald-500/10 text-emerald-600 dark:text-emerald-400 border-emerald-500/20",
  preference:
    "bg-purple-500/10 text-purple-600 dark:text-purple-400 border-purple-500/20",
  context:
    "bg-amber-500/10 text-amber-600 dark:text-amber-400 border-amber-500/20",
  task: "bg-red-500/10 text-red-600 dark:text-red-400 border-red-500/20",
  agent:
    "bg-slate-100 dark:bg-white/5 text-slate-600 dark:text-white/60 border-slate-200 dark:border-white/10",
};

const LIFECYCLE_CARD_BADGE: Record<Exclude<MemoryLifecycleState, "active">, string> = {
  archived:
    "bg-slate-500/10 text-slate-600 dark:text-slate-300 border-slate-500/20",
  paused:
    "bg-amber-500/10 text-amber-700 dark:text-amber-300 border-amber-500/20",
};

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Wrapped MemoryCard in memo() with primitive `selected` prop and stable callbacks
 * 🎯 Why: MemoryBrowser contains a list of memories, selection state, and search/filter state.
 *         Toggling one card's checkbox or typing in the search input must not re-render unrelated cards.
 * 📊 Impact: O(1) card updates on checkbox toggle and prevents O(N) re-renders when parent state changes.
 */
export const MemoryCard = memo(function MemoryCard({
  memory,
  selected = false,
  onToggleSelect,
  onSelect,
}: {
  memory: MemoryEntry;
  selected?: boolean;
  onToggleSelect?: (id: string) => void;
  onSelect?: (memory: MemoryEntry) => void;
}) {
  const [expanded, setExpanded] = useState(false);
  const lifecycleState = memory.lifecycle_state ?? "active";

  return (
    <article
      className={`relative bg-white dark:bg-white/5 backdrop-blur-sm rounded-2xl border p-4 hover:border-emerald-500/50 dark:hover:border-[#39ff14]/40 hover:shadow-[0_0_15px_rgba(57,255,20,0.1)] transition-all shadow-sm group ${
        selected
          ? "border-emerald-500 dark:border-[#39ff14] ring-1 ring-emerald-500/30 dark:ring-[#39ff14]/30"
          : "border-slate-200 dark:border-white/10"
      }`}
    >
      <div className="flex items-start justify-between gap-3">
        <div className="relative z-10 pt-0.5">
          <input
            type="checkbox"
            checked={selected}
            onChange={() => onToggleSelect?.(memory.id)}
            aria-label={`Select memory ${memory.id}`}
            className="w-4 h-4 rounded border-slate-300 dark:border-white/20 accent-emerald-500 cursor-pointer"
          />
        </div>
        <div className="flex-1 min-w-0">
          <button
            type="button"
            onClick={() => onSelect?.(memory)}
            className="block w-full text-left font-normal cursor-pointer rounded-xl focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500/70 dark:focus-visible:ring-[#39ff14]/70 after:content-[''] after:absolute after:inset-0 after:rounded-2xl"
          >
            <span className="flex items-center gap-2 mb-2 flex-wrap">
              <span
                className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wider border ${KIND_COLOR[memory.kind] ?? "bg-slate-100 dark:bg-white/5 text-slate-500 dark:text-white/40 border-slate-200 dark:border-white/10"}`}
              >
                {memory.kind}
              </span>
              {lifecycleState !== "active" && (
                <span
                  className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase tracking-wider border ${LIFECYCLE_CARD_BADGE[lifecycleState]}`}
                >
                  {lifecycleState}
                </span>
              )}
              {memory.source && (
                <span className="text-[10px] text-slate-400 dark:text-white/30 uppercase font-mono">
                  {memory.source}
                </span>
              )}
              <span className="text-[10px] text-slate-400 dark:text-white/30 ml-auto font-mono">
                {new Date(memory.created_at).toLocaleDateString()}
              </span>
            </span>
            <span
              className={`block text-sm text-slate-800 dark:text-white/80 leading-relaxed ${!expanded ? "line-clamp-2" : ""}`}
            >
              {memory.content}
            </span>
          </button>
          {memory.content.length > 200 && (
            <button
              type="button"
              onClick={() => setExpanded(!expanded)}
              className="relative z-10 text-xs text-emerald-600 dark:text-[#39ff14] mt-2 hover:underline font-medium cursor-pointer focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-emerald-500/70 dark:focus-visible:ring-[#39ff14]/70 rounded"
            >
              {expanded ? "Show less" : "Show more"}
            </button>
          )}
        </div>
      </div>
    </article>
  );
});
