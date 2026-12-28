import {
  Activity,
  CheckCircle2,
  Copy,
  Crown,
  Database,
  Globe,
  Network,
  RefreshCw,
  ShieldCheck,
  Wifi,
  Zap,
} from "lucide-react";
import React, { useCallback, useEffect, useState } from "react";
import { authorizedFetch } from "../api/client";
import { getApiTokenSync } from "../hooks/useApiToken";
import { StatusIndicator } from "./ui/StatusIndicator";

export interface ConnectedPeerInfo {
  node_id: string;
  provider: string;
  status: string;
  latency_ms?: number;
  pubkey?: string;
}

/** `null` metrics mean the daemon has not reported a value. */
export interface FounderSyncState {
  status: "Loading" | "Unknown" | "Synced" | "Lagging" | "Offline";
  lagMs: number | null;
  saveOkRate: number | null;
  activeAgents: number | null;
}

const UNKNOWN_SYNC_STATE: FounderSyncState = {
  status: "Loading",
  lagMs: null,
  saveOkRate: null,
  activeAgents: null,
};

export interface FounderTelemetryState {
  role: string;
  cryptographicIdentity: string;
  verificationLevel: string;
  syncState: FounderSyncState;
  peers: ConnectedPeerInfo[];
}

interface FounderNodeStatusCardProps {
  onClose?: () => void;
  className?: string;
}

function formatMetric(value: number | null, unit = ""): string {
  return value === null ? "—" : `${value}${unit}`;
}

function getToken(): string {
  return getApiTokenSync();
}

export const FounderNodeStatusCard: React.FC<FounderNodeStatusCardProps> = ({
  onClose,
  className = "",
}) => {
  const [telemetry, setTelemetry] = useState<FounderTelemetryState>({
    role: "Genesis Founder",
    cryptographicIdentity: "ed25519:xavier_founder_01#7f8a93b2",
    verificationLevel: "Level 3 - Hardware Cryptographic Attestation",
    syncState: UNKNOWN_SYNC_STATE,
    peers: [],
  });

  const [isLoading, setIsLoading] = useState(false);
  const [copied, setCopied] = useState(false);
  const [lastUpdated, setLastUpdated] = useState<string>("never");

  const fetchTelemetry = useCallback(async () => {
    setIsLoading(true);
    try {
      // 1. Fetch health endpoint
      let healthData: any = null;
      try {
        const res = await authorizedFetch("/health", { token: getToken() });
        if (res.ok) {
          healthData = await res.json();
        }
      } catch (e) {
        console.debug("Error fetching /health:", e);
      }

      // 2. Fetch sync check endpoint
      let syncData: any = null;
      try {
        const res = await authorizedFetch("/xavier/sync/check", {
          method: "POST",
          token: getToken(),
        });
        if (res.ok) {
          syncData = await res.json();
        }
      } catch (e) {
        console.debug("Error fetching /xavier/sync/check:", e);
      }

      // 3. Fetch public nodes endpoint
      let nodesData: ConnectedPeerInfo[] = [];
      try {
        const res = await authorizedFetch("/v1/mesh/public/nodes", {
          token: getToken(),
        });
        if (res.ok) {
          const list = await res.json();
          if (Array.isArray(list)) {
            nodesData = list.map((item: any) => ({
              node_id: item.node_id || "unknown",
              provider: item.provider || "vps",
              status: item.status || "active",
              latency_ms: item.latency_ms,
              pubkey: item.pubkey,
            }));
          }
        }
      } catch (e) {
        console.debug("Error fetching /v1/mesh/public/nodes:", e);
      }

      // The daemon reports "unknown" until its first sync check has run.
      const hasSync = syncData !== null && syncData.status !== "unknown";
      const lagMs: number | null = hasSync ? (syncData.lag_ms ?? null) : null;
      const status: FounderSyncState["status"] =
        healthData?.status === "unhealthy"
          ? "Offline"
          : lagMs === null
            ? "Unknown"
            : lagMs > 30000
              ? "Lagging"
              : "Synced";

      setTelemetry((prev) => ({
        ...prev,
        syncState: {
          status,
          lagMs,
          saveOkRate:
            hasSync && typeof syncData.save_ok_rate === "number"
              ? Math.round(syncData.save_ok_rate * 100)
              : null,
          activeAgents: hasSync ? (syncData.active_agents ?? null) : null,
        },
        peers: nodesData,
      }));

      setLastUpdated(
        new Date().toLocaleTimeString([], {
          hour: "2-digit",
          minute: "2-digit",
          second: "2-digit",
        }),
      );
    } finally {
      setIsLoading(false);
    }
  }, []);

  useEffect(() => {
    fetchTelemetry();
    // Poll telemetry every 15 seconds
    const interval = setInterval(fetchTelemetry, 15000);
    return () => clearInterval(interval);
  }, [fetchTelemetry]);

  const handleCopyIdentity = () => {
    navigator.clipboard.writeText(telemetry.cryptographicIdentity);
    setCopied(true);
    setTimeout(() => setCopied(false), 2000);
  };

  return (
    <div
      className={`bg-[var(--surface-card,#ffffff)] dark:bg-[var(--surface-card,#0a0a0a)] text-[var(--foreground,#1c1c1f)] dark:text-[var(--foreground,#e5e7eb)] border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-[var(--border-subtle,rgba(255,255,255,0.08))] rounded-2xl p-5 shadow-2xl backdrop-blur-xl transition-all duration-200 w-full max-w-md ${className}`}
      data-testid="founder-node-status-card"
    >
      {/* Header */}
      <div className="flex items-center justify-between pb-4 border-b border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-[var(--border-subtle,rgba(255,255,255,0.08))]">
        <div className="flex items-center gap-2.5">
          <div className="p-2 rounded-xl bg-amber-500/10 dark:bg-amber-400/10 border border-amber-500/30 text-amber-600 dark:text-amber-400">
            <Crown className="w-5 h-5" aria-hidden="true" />
          </div>
          <div>
            <div className="flex items-center gap-2">
              <h3 className="text-sm font-bold tracking-wide uppercase text-[var(--foreground,#1c1c1f)] dark:text-[var(--foreground,#e5e7eb)] font-mono">
                SWAL Founder Node
              </h3>
              <span className="px-2 py-0.5 text-[9px] font-bold font-mono rounded-full bg-emerald-500/15 text-emerald-600 dark:text-[#39ff14] border border-emerald-500/30">
                GENESIS
              </span>
            </div>
            <p className="text-[11px] opacity-70 font-mono">
              Role: {telemetry.role}
            </p>
          </div>
        </div>

        <div className="flex items-center gap-1.5">
          <button
            type="button"
            onClick={fetchTelemetry}
            disabled={isLoading}
            title="Refresh Telemetry"
            aria-label="Refresh Telemetry"
            className="p-1.5 rounded-lg bg-[var(--surface,#ebe8e1)] dark:bg-white/5 hover:bg-black/5 dark:hover:bg-white/10 transition-colors opacity-80 hover:opacity-100"
          >
            <RefreshCw
              className={`w-3.5 h-3.5 ${isLoading ? "animate-spin" : ""}`}
              aria-hidden="true"
            />
          </button>
          {onClose && (
            <button
              type="button"
              onClick={onClose}
              className="p-1.5 rounded-lg bg-[var(--surface,#ebe8e1)] dark:bg-white/5 hover:bg-black/5 dark:hover:bg-white/10 transition-colors opacity-80 hover:opacity-100 text-xs font-mono"
              aria-label="Close"
            >
              ✕
            </button>
          )}
        </div>
      </div>

      {/* Cryptographic Identity Section */}
      <div className="py-3 border-b border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-[var(--border-subtle,rgba(255,255,255,0.08))] space-y-1.5">
        <div className="flex items-center justify-between text-[11px] font-mono opacity-70">
          <span className="flex items-center gap-1">
            <ShieldCheck className="w-3.5 h-3.5 text-cyan-500 dark:text-cyan-400" />
            Cryptographic Identity
          </span>
          <button
            type="button"
            onClick={handleCopyIdentity}
            className="flex items-center gap-1 text-[10px] text-emerald-600 dark:text-[#39ff14] hover:underline"
          >
            {copied ? (
              <>
                <CheckCircle2 className="w-3 h-3" />
                Copied
              </>
            ) : (
              <>
                <Copy className="w-3 h-3" />
                Copy ID
              </>
            )}
          </button>
        </div>
        <div className="p-2 rounded-lg bg-[var(--surface,#ebe8e1)] dark:bg-black/50 border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-[var(--border-subtle,rgba(255,255,255,0.08))] font-mono text-[10px] text-[var(--foreground,#1c1c1f)] dark:text-emerald-400 break-all select-all">
          {telemetry.cryptographicIdentity}
        </div>
      </div>

      {/* Sync State Section */}
      <div className="py-3 border-b border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-[var(--border-subtle,rgba(255,255,255,0.08))] space-y-2">
        <div className="flex items-center justify-between">
          <span className="text-[11px] font-mono font-semibold uppercase opacity-70 flex items-center gap-1.5">
            <Wifi className="w-3.5 h-3.5 text-blue-500 dark:text-blue-400" />
            Mesh Synchronization State
          </span>
          <span
            className={`px-2 py-0.5 rounded text-[10px] font-mono font-bold uppercase ${
              telemetry.syncState.status === "Synced"
                ? "bg-emerald-500/15 text-emerald-600 dark:text-[#39ff14] border border-emerald-500/30"
                : telemetry.syncState.status === "Lagging"
                  ? "bg-amber-500/15 text-amber-600 dark:text-amber-400 border border-amber-500/30"
                  : telemetry.syncState.status === "Offline"
                    ? "bg-red-500/15 text-red-600 dark:text-red-400 border border-red-500/30"
                    : "bg-[var(--surface,#ebe8e1)] dark:bg-white/5 border border-[var(--border-subtle,rgba(0,0,0,0.08))] opacity-70"
            }`}
          >
            {telemetry.syncState.status}
          </span>
        </div>

        <div className="grid grid-cols-3 gap-2 pt-1 font-mono text-[10px]">
          <div className="bg-[var(--surface,#ebe8e1)] dark:bg-white/5 p-2 rounded-lg text-center border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/5">
            <span className="opacity-60 block">Sync Lag</span>
            <span className="font-bold text-[var(--foreground,#1c1c1f)] dark:text-[var(--foreground,#e5e7eb)]">
              {formatMetric(telemetry.syncState.lagMs, " ms")}
            </span>
          </div>
          <div className="bg-[var(--surface,#ebe8e1)] dark:bg-white/5 p-2 rounded-lg text-center border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/5">
            <span className="opacity-60 block">Save Rate</span>
            <span className="font-bold text-emerald-600 dark:text-[#39ff14]">
              {formatMetric(telemetry.syncState.saveOkRate, "%")}
            </span>
          </div>
          <div className="bg-[var(--surface,#ebe8e1)] dark:bg-white/5 p-2 rounded-lg text-center border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/5">
            <span className="opacity-60 block">Active Agents</span>
            <span className="font-bold text-[var(--foreground,#1c1c1f)] dark:text-[var(--foreground,#e5e7eb)]">
              {formatMetric(telemetry.syncState.activeAgents)}
            </span>
          </div>
        </div>
      </div>

      {/* Connected Mesh Peers Section */}
      <div className="py-3 border-b border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-[var(--border-subtle,rgba(255,255,255,0.08))] space-y-2">
        <div className="flex items-center justify-between text-[11px] font-mono opacity-70">
          <span className="flex items-center gap-1.5 font-semibold uppercase">
            <Network className="w-3.5 h-3.5 text-purple-500 dark:text-purple-400" />
            Connected Mesh Peers ({telemetry.peers.length})
          </span>
        </div>

        <div className="space-y-1.5 max-h-36 overflow-y-auto pr-1">
          {telemetry.peers.length === 0 && (
            <p className="p-2 text-center font-mono text-[10px] opacity-60">
              No peer data
            </p>
          )}
          {telemetry.peers.map((peer) => (
            <div
              key={`${peer.node_id}-${peer.provider}`}
              className="flex items-center justify-between p-2 rounded-lg bg-[var(--surface,#ebe8e1)] dark:bg-white/5 border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/5 font-mono text-[10px]"
            >
              <div className="flex items-center gap-2">
                <Globe className="w-3 h-3 text-cyan-500 dark:text-cyan-400" />
                <span className="font-bold text-[var(--foreground,#1c1c1f)] dark:text-[var(--foreground,#e5e7eb)]">
                  {peer.node_id}
                </span>
                <span className="text-[9px] uppercase px-1.5 py-0.2 rounded bg-black/5 dark:bg-white/10 opacity-80">
                  {peer.provider}
                </span>
              </div>
              <div className="flex items-center gap-2">
                {peer.latency_ms !== undefined && (
                  <span className="opacity-70">
                    {peer.latency_ms}ms
                  </span>
                )}
                <StatusIndicator status="connected" size="xs" />
              </div>
            </div>
          ))}
        </div>
      </div>

      {/* Verification Level & Footer */}
      <div className="pt-3 flex items-center justify-between text-[10px] font-mono">
        <div className="flex items-center gap-1.5 text-emerald-600 dark:text-[#39ff14]">
          <Zap className="w-3.5 h-3.5" />
          <span>{telemetry.verificationLevel}</span>
        </div>
        <span className="opacity-50">
          Updated {lastUpdated}
        </span>
      </div>
    </div>
  );
};

export default FounderNodeStatusCard;
