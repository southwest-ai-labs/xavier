import { Globe, RefreshCw, Server, X } from "lucide-react";
import { AnimatePresence, motion } from "motion/react";
import { useEffect, useState } from "react";
import { getApiUrl, normalizeApiBaseUrl } from "../../api/client";
import { useEscapeDismiss } from "../../hooks/useEscapeDismiss";
import { IconButton } from "../ui/IconButton";

export interface NodeConnectionModalProps {
  isOpen: boolean;
  onClose: () => void;
  nodeStatus: "connected" | "disconnected" | "retrying";
  retryCount: number;
  remoteUrl: string;
  onSaveRemoteUrl: (url: string | null) => void;
}

export function NodeConnectionModal({
  isOpen,
  onClose,
  nodeStatus,
  retryCount,
  remoteUrl,
  onSaveRemoteUrl,
}: NodeConnectionModalProps) {
  const [inputRemoteUrl, setInputRemoteUrl] = useState<string>(remoteUrl);
  const [testingConnection, setTestingConnection] = useState(false);
  const [testResult, setTestResult] = useState<{ ok: boolean; msg: string } | null>(null);

  useEscapeDismiss(isOpen, onClose);

  useEffect(() => {
    if (isOpen) {
      setInputRemoteUrl(remoteUrl);
      setTestResult(null);
    }
  }, [isOpen, remoteUrl]);

  const validateInput = (raw: string): string | null => {
    const trimmed = raw.trim();
    if (!trimmed) return null;
    const normalized = normalizeApiBaseUrl(trimmed);
    if (!normalized) {
      setTestResult({
        ok: false,
        msg: "Enter a valid http(s) URL without credentials, query or fragment.",
      });
      return null;
    }
    return normalized;
  };

  const handleTestConnection = async () => {
    setTestingConnection(true);
    setTestResult(null);
    try {
      const trimmed = inputRemoteUrl.trim();
      const target = trimmed ? validateInput(trimmed) : "";
      if (trimmed && !target) {
        setTestingConnection(false);
        return;
      }
      const healthUrl = target ? `${target}/health` : getApiUrl("/health");
      const res = await fetch(healthUrl);
      if (res.ok) {
        setTestResult({ ok: true, msg: "Connected successfully to node!" });
      } else {
        setTestResult({
          ok: false,
          msg: `HTTP Error ${res.status}: ${res.statusText}`,
        });
      }
    } catch (_err) {
      setTestResult({
        ok: false,
        msg: "Connection failed. Check node URL, CORS policies or network availability.",
      });
    } finally {
      setTestingConnection(false);
    }
  };

  const handleSave = () => {
    const trimmed = inputRemoteUrl.trim();
    if (!trimmed) {
      onSaveRemoteUrl(null);
      return;
    }
    const normalized = validateInput(trimmed);
    if (!normalized) return;
    onSaveRemoteUrl(normalized);
  };

  return (
    <AnimatePresence>
      {isOpen && (
        <div
          role="dialog"
          aria-modal="true"
          aria-label="Xavier Node Connectivity"
          className="fixed inset-0 z-[100] flex items-center justify-center p-4 pointer-events-auto"
        >
          <motion.div
            aria-hidden="true"
            data-testid="node-connection-backdrop"
            initial={{ opacity: 0 }}
            animate={{ opacity: 1 }}
            exit={{ opacity: 0 }}
            className="fixed inset-0 bg-black/20 dark:bg-black/70 backdrop-blur-md"
            onClick={onClose}
          />
          <motion.div
            initial={{ scale: 0.95, opacity: 0 }}
            animate={{ scale: 1, opacity: 1 }}
            exit={{ scale: 0.95, opacity: 0 }}
            className="relative z-10 bg-[var(--surface-card)] border border-[var(--border-subtle)] rounded-2xl p-6 w-full max-w-md shadow-2xl space-y-5"
          >
            <div className="flex items-center justify-between border-b border-[var(--border-subtle)] pb-4">
              <div className="flex items-center gap-2">
                <Server className="w-5 h-5 text-emerald-400" />
                <div>
                  <h3 className="text-sm font-bold text-[var(--foreground)] uppercase tracking-wider font-mono">
                    Xavier Node Connectivity
                  </h3>
                  <p className="text-[10px] text-[var(--foreground)]/50">
                    Configure active remote node URL & auto-reconnect settings
                  </p>
                </div>
              </div>
              <IconButton
                onClick={onClose}
                className="text-[var(--foreground)]/40 hover:text-[var(--foreground)]"
                aria-label="Close modal"
              >
                <X className="w-4 h-4" aria-hidden="true" />
              </IconButton>
            </div>

            <div className="space-y-4">
              {/* Active Mode Banner */}
              <div className="bg-black/5 dark:bg-white/5 border border-[var(--border-subtle)] p-3 rounded-xl flex items-center justify-between text-xs font-mono">
                <span className="text-[var(--foreground)]/60">Current Base URL:</span>
                <span
                  className="text-emerald-400 font-bold truncate max-w-[200px]"
                  title={getApiUrl("")}
                >
                  {getApiUrl("") || "Relative / Default"}
                </span>
              </div>

              {/* Status Indicator */}
              <div className="flex items-center gap-2 text-xs font-mono">
                <span className="text-[var(--foreground)]/60">Status:</span>
                <span
                  className={`px-2 py-0.5 rounded-full text-[10px] font-bold uppercase border ${
                    nodeStatus === "connected"
                      ? "bg-emerald-500/10 text-emerald-400 border-emerald-500/30"
                      : "bg-amber-500/10 text-amber-400 border-amber-500/30 animate-pulse"
                  }`}
                >
                  {nodeStatus === "connected"
                    ? "Connected"
                    : `Disconnected (${retryCount} retries)`}
                </span>
              </div>

              {/* Remote URL Input */}
              <div className="space-y-1.5">
                <label
                  htmlFor="remote-node-url-input"
                  className="block text-xs font-mono text-[var(--foreground)]/70"
                >
                  Remote Node Endpoint (e.g., https://xavier-node.domain.com:8006)
                </label>
                <div className="relative">
                  <Globe className="w-4 h-4 absolute left-3 top-1/2 -translate-y-1/2 text-[var(--foreground)]/40" />
                  <input
                    id="remote-node-url-input"
                    type="text"
                    value={inputRemoteUrl}
                    onChange={(e) => setInputRemoteUrl(e.target.value)}
                    placeholder="https://node.swal.local:8006"
                    className="w-full pl-9 pr-3 py-2 bg-black/5 dark:bg-black/50 border border-[var(--border-subtle)] rounded-xl text-[var(--foreground)] text-xs font-mono focus:outline-none focus:border-emerald-400 transition-colors"
                  />
                </div>
              </div>

              {testResult && (
                <div
                  className={`p-3 rounded-xl border text-xs font-mono ${
                    testResult.ok
                      ? "bg-emerald-500/10 border-emerald-500/30 text-emerald-300"
                      : "bg-red-500/10 border-red-500/30 text-red-300"
                  }`}
                >
                  {testResult.msg}
                </div>
              )}

              {/* Button Controls */}
              <div className="flex items-center justify-between gap-2 pt-2 border-t border-[var(--border-subtle)]">
                <button
                  type="button"
                  onClick={handleTestConnection}
                  disabled={testingConnection}
                  className="px-3 py-1.5 bg-black/5 dark:bg-white/5 hover:bg-black/10 dark:hover:bg-white/10 border border-[var(--border-subtle)] text-[var(--foreground)]/80 rounded-xl text-xs font-mono font-bold transition-colors flex items-center gap-1.5 disabled:opacity-50"
                >
                  {testingConnection && (
                    <RefreshCw className="w-3 h-3 animate-spin" />
                  )}
                  Test
                </button>
                <div className="flex items-center gap-2">
                  {remoteUrl && (
                    <button
                      type="button"
                      onClick={() => onSaveRemoteUrl(null)}
                      className="px-3 py-1.5 bg-red-500/10 hover:bg-red-500/20 border border-red-500/30 text-red-300 rounded-xl text-xs font-mono font-bold transition-colors"
                    >
                      Use Local
                    </button>
                  )}
                  <button
                    type="button"
                    onClick={handleSave}
                    className="px-4 py-1.5 bg-emerald-500 text-black hover:bg-emerald-400 rounded-xl text-xs font-mono font-bold transition-colors"
                  >
                    Save Remote Node
                  </button>
                </div>
              </div>
            </div>
          </motion.div>
        </div>
      )}
    </AnimatePresence>
  );
}

export default NodeConnectionModal;
