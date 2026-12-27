import { Check, ChevronDown, ChevronsUpDown, Folder, Layers, Plus } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import type React from "react";
import { useEffect, useRef, useState } from "react";

const STORAGE_KEY_ACTIVE = "xavier_active_workspace";
const STORAGE_KEY_LIST = "xavier_workspaces";
const DEFAULT_WORKSPACES = ["default", "swal", "personal", "work"];

export function getActiveWorkspaceId(): string {
  if (typeof localStorage === "undefined") return "default";
  return localStorage.getItem(STORAGE_KEY_ACTIVE) || "default";
}

export function getWorkspaceList(): string[] {
  if (typeof localStorage === "undefined") return DEFAULT_WORKSPACES;
  try {
    const raw = localStorage.getItem(STORAGE_KEY_LIST);
    if (!raw) return DEFAULT_WORKSPACES;
    const parsed = JSON.parse(raw);
    if (Array.isArray(parsed) && parsed.length > 0) return parsed;
  } catch (e) {
    console.debug("Failed to parse xavier_workspaces from localStorage", e);
  }
  return DEFAULT_WORKSPACES;
}

export interface WorkspaceSelectorProps {
  variant?: "pill" | "sidebar";
  collapsed?: boolean;
}

export default function WorkspaceSelector({
  variant = "pill",
  collapsed = false,
}: WorkspaceSelectorProps) {
  const [activeWorkspace, setActiveWorkspace] = useState<string>(
    getActiveWorkspaceId(),
  );
  const [workspaces, setWorkspaces] = useState<string[]>(getWorkspaceList());
  const [isOpen, setIsOpen] = useState(false);
  const [showAddInput, setShowAddInput] = useState(false);
  const [newWorkspaceName, setNewWorkspaceName] = useState("");
  const dropdownRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    const syncWorkspaces = () => {
      setWorkspaces(getWorkspaceList());
      setActiveWorkspace(getActiveWorkspaceId());
    };
    window.addEventListener("xavier:workspace-changed", syncWorkspaces);
    return () => {
      window.removeEventListener("xavier:workspace-changed", syncWorkspaces);
    };
  }, []);

  // Close dropdown on outside click
  useEffect(() => {
    const handleClickOutside = (event: MouseEvent) => {
      if (
        dropdownRef.current &&
        !dropdownRef.current.contains(event.target as Node)
      ) {
        setIsOpen(false);
        setShowAddInput(false);
      }
    };
    document.addEventListener("mousedown", handleClickOutside);
    return () => document.removeEventListener("mousedown", handleClickOutside);
  }, []);

  const switchWorkspace = (wsId: string) => {
    const sanitized = wsId.trim();
    if (!sanitized) return;

    setActiveWorkspace(sanitized);
    if (typeof localStorage !== "undefined") {
      localStorage.setItem(STORAGE_KEY_ACTIVE, sanitized);
    }

    window.dispatchEvent(
      new CustomEvent("xavier:workspace-changed", {
        detail: { workspaceId: sanitized },
      }),
    );

    setIsOpen(false);
    setShowAddInput(false);
  };

  const handleCreateWorkspace = (e: React.FormEvent) => {
    e.preventDefault();
    const name = newWorkspaceName.trim().toLowerCase().replace(/\s+/g, "-");
    if (!name) return;

    let updatedList = workspaces;
    if (!workspaces.includes(name)) {
      updatedList = [...workspaces, name];
      setWorkspaces(updatedList);
      if (typeof localStorage !== "undefined") {
        localStorage.setItem(STORAGE_KEY_LIST, JSON.stringify(updatedList));
      }
    }

    setNewWorkspaceName("");
    switchWorkspace(name);
  };

  const isSidebar = variant === "sidebar";

  return (
    <div className="relative" ref={dropdownRef}>
      <button
        type="button"
        onClick={() => setIsOpen(!isOpen)}
        data-testid={isSidebar ? "sidebar-workspace-switcher" : undefined}
        className={
          isSidebar
            ? `flex items-center ${
                collapsed ? "justify-center px-2" : "justify-between px-2.5"
              } w-full py-1.5 rounded-lg bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] hover:bg-[var(--surface-hover)] text-[13px] font-medium transition-colors duration-150 cursor-pointer`
            : "bg-[var(--surface-card)]/80 dark:bg-[#0a0a0a]/80 backdrop-blur-md border border-[var(--border-subtle)] dark:border-white/10 shadow-lg rounded-full px-3 py-1 flex items-center gap-2 h-7 text-[var(--foreground)]/80 dark:text-white/80 shrink-0 hover:bg-[var(--foreground)]/5 dark:hover:bg-white/5 hover:border-[var(--foreground)]/20 dark:hover:border-white/20 transition-all text-xs font-mono group"
        }
        title={`Active Workspace: ${activeWorkspace}`}
        aria-label={`Select workspace. Active: ${activeWorkspace}`}
      >
        {isSidebar ? (
          <>
            <span className="flex items-center gap-2.5 truncate">
              <Layers className="w-4 h-4 text-emerald-500 dark:text-emerald-400 shrink-0" aria-hidden="true" />
              {!collapsed && (
                <span className="truncate font-semibold text-[var(--foreground)] dark:text-white/90">
                  {activeWorkspace === "default" ? "Default Workspace" : activeWorkspace}
                </span>
              )}
            </span>
            {!collapsed && (
              <ChevronsUpDown
                className="w-3.5 h-3.5 text-[var(--foreground-muted)] shrink-0"
                aria-hidden="true"
              />
            )}
          </>
        ) : (
          <>
            <Folder className="w-3 h-3 text-emerald-500 dark:text-emerald-400 group-hover:scale-110 transition-transform" />
            <span className="font-semibold text-[10px] uppercase tracking-wider text-[var(--foreground)]/90 dark:text-white/90">
              {activeWorkspace}
            </span>
            <ChevronDown
              className={`w-3 h-3 text-[var(--foreground)]/40 dark:text-white/40 transition-transform duration-200 ${isOpen ? "rotate-180" : ""}`}
            />
          </>
        )}
      </button>

      <AnimatePresence>
        {isOpen && (
          <motion.div
            initial={{ opacity: 0, y: isSidebar ? -8 : 8, scale: 0.95 }}
            animate={{ opacity: 1, y: 0, scale: 1 }}
            exit={{ opacity: 0, y: isSidebar ? -8 : 8, scale: 0.95 }}
            transition={{ duration: 0.15 }}
            className={`absolute left-0 ${
              isSidebar ? "bottom-full mb-2 w-56" : "top-full mt-2 w-52"
            } bg-[var(--surface-card)]/95 dark:bg-[#0a0a0a]/95 backdrop-blur-xl border border-[var(--border-subtle)] dark:border-white/10 rounded-xl p-2 shadow-2xl z-[70] flex flex-col gap-1 text-xs`}
          >
            <div className="flex items-center justify-between px-2 py-1 border-b border-[var(--border-subtle)] dark:border-white/5 mb-1">
              <span className="text-[9px] uppercase tracking-widest text-[var(--foreground)]/40 dark:text-white/40 font-mono font-semibold">
                Workspaces / Vaults
              </span>
            </div>

            <div className="max-h-48 overflow-y-auto space-y-0.5 scrollbar-thin">
              {workspaces.map((ws) => {
                const isSelected = ws === activeWorkspace;
                return (
                  <button
                    key={ws}
                    type="button"
                    onClick={() => switchWorkspace(ws)}
                    className={`w-full flex items-center justify-between px-2.5 py-1.5 rounded-lg text-left transition-colors font-mono ${
                      isSelected
                        ? "bg-emerald-500/15 text-emerald-600 dark:text-emerald-300 font-semibold border border-emerald-500/30"
                        : "text-[var(--foreground)]/70 dark:text-white/70 hover:bg-[var(--foreground)]/5 dark:hover:bg-white/5 hover:text-[var(--foreground)] dark:hover:text-white"
                    }`}
                  >
                    <span className="truncate">{ws}</span>
                    {isSelected && (
                      <Check className="w-3 h-3 text-emerald-600 dark:text-emerald-400 shrink-0" />
                    )}
                  </button>
                );
              })}
            </div>

            <div className="border-t border-[var(--border-subtle)] dark:border-white/5 pt-1.5 mt-1">
              {!showAddInput ? (
                <button
                  type="button"
                  onClick={() => setShowAddInput(true)}
                  className="w-full flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg text-[var(--foreground)]/50 dark:text-white/50 hover:text-emerald-600 dark:hover:text-emerald-300 hover:bg-emerald-500/10 transition-colors font-mono text-[11px]"
                >
                  <Plus className="w-3.5 h-3.5" />
                  <span>New Workspace</span>
                </button>
              ) : (
                <form onSubmit={handleCreateWorkspace} className="flex gap-1">
                  <input
                    type="text"
                    aria-label="New workspace name"
                    value={newWorkspaceName}
                    onChange={(e) => setNewWorkspaceName(e.target.value)}
                    placeholder="workspace-name"
                    // biome-ignore lint/a11y/noAutofocus: focus input immediately after clicking New Workspace
                    autoFocus
                    className="flex-1 bg-[var(--background)]/60 dark:bg-black/60 border border-[var(--border-subtle)] dark:border-white/10 rounded-lg px-2 py-1 text-[11px] text-[var(--foreground)] dark:text-white font-mono placeholder:text-[var(--foreground)]/30 dark:placeholder:text-white/30 focus:outline-none focus:border-emerald-500 dark:focus:border-emerald-400"
                  />
                  <button
                    type="submit"
                    disabled={!newWorkspaceName.trim()}
                    className="px-2 py-1 bg-emerald-500 text-white dark:text-black font-semibold rounded-lg text-[10px] uppercase disabled:opacity-40 hover:bg-emerald-400 transition-colors"
                  >
                    Add
                  </button>
                </form>
              )}
            </div>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  );
}
