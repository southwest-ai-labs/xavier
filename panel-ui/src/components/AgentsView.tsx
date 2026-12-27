import {
  Bot,
  Database,
  Eye,
  KeyRound,
  Pause,
  Play,
  RefreshCw,
  ShieldAlert,
  Trash2,
} from "lucide-react";
import React, { useCallback, useEffect, useMemo, useState } from "react";
import { ApiClient } from "../api/client";
import { useAuthStore } from "../auth/AuthProvider";
import type {
  Agent,
  ApiTokenMetadata,
  ClientMemoryCount,
  ClientMemoryFilter,
} from "../types";
import MemoryBrowser from "./MemoryBrowser";

type ClientStatus = Agent["status"] | "paused";

interface ManagedClientCardData {
  key: string;
  id: string;
  name: string;
  status: ClientStatus;
  lastSeen: string | null;
  token: ApiTokenMetadata | null;
  createdCount: number;
  accessedCount: number;
}

function StatusBadge({ status }: { status: ClientStatus }) {
  const colors: Record<ClientStatus, string> = {
    running:
      "text-emerald-700 dark:text-[#39ff14] bg-emerald-500/10 dark:bg-[#39ff14]/10 border-emerald-500/20 dark:border-[#39ff14]/20",
    paused:
      "text-amber-700 dark:text-amber-300 bg-amber-500/10 border-amber-500/30",
    stopped:
      "text-gray-500 dark:text-white/40 bg-black/5 dark:bg-white/5 border-black/10 dark:border-white/10",
    error:
      "text-red-500 dark:text-red-400 bg-red-500/10 dark:bg-red-400/10 border-red-500/20 dark:border-red-400/20",
  };

  return (
    <div
      data-testid="agent-status-badge"
      className={`px-3 py-1 rounded-full text-[10px] font-bold uppercase tracking-wider border ${colors[status] || colors.stopped}`}
    >
      {status}
    </div>
  );
}

interface AgentItemProps {
  client: ManagedClientCardData;
  canManageTokens: boolean;
  mutating: boolean;
  confirmingRevoke: boolean;
  onTogglePause: (token: ApiTokenMetadata) => void;
  onRequestRevoke: (tokenId: string) => void;
  onCancelRevoke: () => void;
  onConfirmRevoke: (tokenId: string) => void;
  onDrillDown: (filter: ClientMemoryFilter) => void;
}

const AgentItem = React.memo(function AgentItem({
  client,
  canManageTokens,
  mutating,
  confirmingRevoke,
  onTogglePause,
  onRequestRevoke,
  onCancelRevoke,
  onConfirmRevoke,
  onDrillDown,
}: AgentItemProps) {
  const token = client.token;

  return (
    <div
      data-testid={`agent-card-${client.name}`}
      className="bg-[var(--surface-card,#ffffff)] dark:bg-white/5 border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/10 rounded-[24px] p-6 hover:border-[#39ff14]/30 transition-all group flex flex-col justify-between gap-5"
    >
      <div>
        <div className="flex items-start justify-between mb-5">
          <div className="p-3 bg-black/5 dark:bg-white/5 rounded-2xl group-hover:bg-[#39ff14]/10 group-hover:text-emerald-600 dark:group-hover:text-[#39ff14] transition-colors">
            <Bot size={24} aria-hidden="true" />
          </div>
          <StatusBadge status={client.status} />
        </div>

        <div className="space-y-1 mb-5">
          <h3 className="font-bold text-[var(--foreground,#1c1c1f)] dark:text-white tracking-tight">
            {client.name}
          </h3>
          <p className="text-[10px] text-[var(--foreground-muted,#8f919a)] dark:text-white/30 font-mono truncate">
            {client.id}
          </p>
        </div>

        {/* Memory counts with drill-down */}
        <div className="grid grid-cols-2 gap-2.5 mb-5">
          <button
            type="button"
            data-testid={`client-created-count-${client.name}`}
            onClick={() =>
              onDrillDown({
                clientName: client.name,
                tokenId: token?.id ?? null,
                mode: "created",
              })
            }
            className="flex flex-col items-start p-3 rounded-xl bg-black/[0.03] dark:bg-white/[0.03] hover:bg-emerald-500/10 dark:hover:bg-[#39ff14]/10 border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/10 transition-colors cursor-pointer text-left"
          >
            <span className="flex items-center gap-1.5 text-[10px] uppercase tracking-wider text-[var(--foreground-muted,#8f919a)] dark:text-white/40">
              <Database size={11} aria-hidden="true" />
              Created
            </span>
            <span className="text-lg font-bold font-mono text-[var(--foreground,#1c1c1f)] dark:text-white mt-0.5">
              {client.createdCount}
            </span>
          </button>

          <button
            type="button"
            data-testid={`client-accessed-count-${client.name}`}
            onClick={() =>
              onDrillDown({
                clientName: client.name,
                tokenId: token?.id ?? null,
                mode: "accessed",
              })
            }
            className="flex flex-col items-start p-3 rounded-xl bg-black/[0.03] dark:bg-white/[0.03] hover:bg-emerald-500/10 dark:hover:bg-[#39ff14]/10 border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/10 transition-colors cursor-pointer text-left"
          >
            <span className="flex items-center gap-1.5 text-[10px] uppercase tracking-wider text-[var(--foreground-muted,#8f919a)] dark:text-white/40">
              <Eye size={11} aria-hidden="true" />
              Accessed
            </span>
            <span className="text-lg font-bold font-mono text-[var(--foreground,#1c1c1f)] dark:text-white mt-0.5">
              {client.accessedCount}
            </span>
          </button>
        </div>

        {/* Scoped token metadata */}
        {token && (
          <div className="p-3 rounded-xl bg-black/[0.02] dark:bg-black/20 border border-[var(--border-subtle,rgba(0,0,0,0.06))] dark:border-white/5 space-y-2 text-[11px]">
            <div className="flex items-center justify-between gap-2">
              <span className="flex items-center gap-1.5 text-[var(--foreground-muted,#8f919a)] dark:text-white/50 font-mono">
                <KeyRound size={12} aria-hidden="true" />
                {token.partial_hash}
              </span>
              <div className="flex items-center gap-1 flex-wrap justify-end">
                {(token.scopes.length > 0 ? token.scopes : ["read"]).map(
                  (scope) => (
                    <span
                      key={scope}
                      className="px-1.5 py-0.5 rounded bg-black/5 dark:bg-white/10 text-[10px] font-mono text-[var(--foreground,#1c1c1f)] dark:text-white/70"
                    >
                      {scope}
                    </span>
                  ),
                )}
              </div>
            </div>
            {token.expires_at && (
              <div className="text-[10px] font-mono text-[var(--foreground-muted,#8f919a)] dark:text-white/40">
                Expires {new Date(token.expires_at).toLocaleDateString()}
              </div>
            )}
          </div>
        )}
      </div>

      <div className="space-y-3 pt-4 border-t border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/5">
        <div className="flex items-center justify-between">
          <div className="text-[10px] uppercase tracking-widest text-[var(--foreground-muted,#8f919a)] dark:text-white/40">
            Last Active
          </div>
          <div className="text-[11px] font-mono text-black/60 dark:text-white/60">
            {client.lastSeen
              ? new Date(client.lastSeen).toLocaleTimeString()
              : "Never"}
          </div>
        </div>

        {/* Token Governance Controls */}
        {token && (
          <div className="flex items-center justify-between gap-2 pt-2">
            <button
              type="button"
              role="switch"
              aria-checked={!token.paused}
              aria-label={
                token.paused
                  ? `Resume ${client.name} token`
                  : `Pause ${client.name} token`
              }
              data-testid={`toggle-pause-${client.name}`}
              disabled={!canManageTokens || mutating}
              title={
                canManageTokens
                  ? token.paused
                    ? "Resume client token"
                    : "Pause client token"
                  : "Admin permissions required"
              }
              onClick={() => onTogglePause(token)}
              className={`flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold border transition-colors ${
                token.paused
                  ? "bg-amber-500/10 text-amber-700 dark:text-amber-300 border-amber-500/30 hover:bg-amber-500/20"
                  : "bg-emerald-500/10 text-emerald-700 dark:text-[#39ff14] border-emerald-500/25 hover:bg-emerald-500/20"
              } disabled:opacity-40 disabled:cursor-not-allowed cursor-pointer`}
            >
              {token.paused ? (
                <>
                  <Play size={12} aria-hidden="true" />
                  Resume
                </>
              ) : (
                <>
                  <Pause size={12} aria-hidden="true" />
                  Pause
                </>
              )}
            </button>

            {confirmingRevoke ? (
              <div className="flex items-center gap-1.5">
                <button
                  type="button"
                  data-testid={`confirm-revoke-${client.name}`}
                  disabled={!canManageTokens || mutating}
                  onClick={() => onConfirmRevoke(token.id)}
                  className="px-2.5 py-1.5 rounded-xl text-xs font-bold bg-red-600 text-white hover:bg-red-700 transition-colors disabled:opacity-40 cursor-pointer"
                >
                  Confirm Revoke
                </button>
                <button
                  type="button"
                  onClick={onCancelRevoke}
                  disabled={mutating}
                  className="px-2.5 py-1.5 rounded-xl text-xs font-semibold border border-[var(--border-subtle,rgba(0,0,0,0.12))] dark:border-white/15 text-[var(--foreground,#1c1c1f)] dark:text-white/70 hover:bg-black/5 dark:hover:bg-white/10 transition-colors cursor-pointer"
                >
                  Cancel
                </button>
              </div>
            ) : (
              <button
                type="button"
                data-testid={`revoke-token-${client.name}`}
                disabled={!canManageTokens || mutating}
                title={
                  canManageTokens
                    ? "Permanently revoke client token"
                    : "Admin permissions required"
                }
                onClick={() => onRequestRevoke(token.id)}
                className="flex items-center gap-1.5 px-3 py-1.5 rounded-xl text-xs font-semibold text-red-600 dark:text-red-400 bg-red-500/10 hover:bg-red-500/20 border border-red-500/20 transition-colors disabled:opacity-40 disabled:cursor-not-allowed cursor-pointer"
              >
                <Trash2 size={12} aria-hidden="true" />
                Revoke
              </button>
            )}
          </div>
        )}
      </div>
    </div>
  );
});

export default React.memo(function AgentsView({
  token,
  onSelectClientMemories,
}: {
  token: string;
  onSelectClientMemories?: (filter: ClientMemoryFilter) => void;
}) {
  const user = useAuthStore((state) => state.user);
  const canManageTokens = user?.role === "admin";

  const [agents, setAgents] = useState<Agent[]>([]);
  const [tokens, setTokens] = useState<ApiTokenMetadata[]>([]);
  const [counts, setCounts] = useState<ClientMemoryCount[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);
  const [mutatingTokenId, setMutatingTokenId] = useState<string | null>(null);
  const [confirmRevokeId, setConfirmRevokeId] = useState<string | null>(null);
  const [activeFilter, setActiveFilter] = useState<ClientMemoryFilter | null>(
    null,
  );

  const loadData = useCallback(() => {
    const api = new ApiClient(token);
    setLoading(true);
    setError(null);
    Promise.allSettled([
      api.getAgents(),
      api.listTokens(),
      api.getClientMemoryCounts(),
    ])
      .then(([agentsRes, tokensRes, countsRes]) => {
        if (agentsRes.status === "fulfilled") {
          setAgents(agentsRes.value);
        } else {
          setError(
            agentsRes.reason instanceof Error
              ? agentsRes.reason.message
              : "Failed to load agents",
          );
        }
        if (tokensRes.status === "fulfilled") {
          setTokens(tokensRes.value);
        } else {
          setTokens([]);
        }
        if (countsRes.status === "fulfilled") {
          setCounts(countsRes.value);
        } else {
          setCounts([]);
        }
      })
      .finally(() => setLoading(false));
  }, [token]);

  useEffect(() => {
    loadData();
  }, [loadData]);

  const clients = useMemo<ManagedClientCardData[]>(() => {
    const countByName = new Map<string, ClientMemoryCount>();
    const countByTokenId = new Map<string, ClientMemoryCount>();
    for (const c of counts) {
      countByName.set(c.client_name.toLowerCase(), c);
      if (c.token_id) {
        countByTokenId.set(c.token_id, c);
      }
    }

    const tokenByName = new Map<string, ApiTokenMetadata>();
    for (const t of tokens) {
      tokenByName.set(t.name.toLowerCase(), t);
    }

    const cards: ManagedClientCardData[] = [];
    const seenKeys = new Set<string>();

    for (const agent of agents) {
      const nameKey = agent.name.toLowerCase();
      const matchedToken = tokenByName.get(nameKey) ?? null;
      const matchedCount =
        (matchedToken ? countByTokenId.get(matchedToken.id) : undefined) ??
        countByName.get(nameKey);
      const status: ClientStatus = matchedToken?.paused
        ? "paused"
        : agent.status;

      cards.push({
        key: matchedToken ? `token-${matchedToken.id}` : `agent-${agent.id}`,
        id: matchedToken?.id ?? agent.id,
        name: agent.name,
        status,
        lastSeen: agent.last_seen || matchedToken?.last_used_at || null,
        token: matchedToken,
        createdCount: matchedCount?.created_count ?? 0,
        accessedCount: matchedCount?.accessed_count ?? 0,
      });
      seenKeys.add(nameKey);
    }

    for (const tok of tokens) {
      const nameKey = tok.name.toLowerCase();
      if (seenKeys.has(nameKey)) continue;
      const matchedCount =
        countByTokenId.get(tok.id) ?? countByName.get(nameKey);
      cards.push({
        key: `token-${tok.id}`,
        id: tok.id,
        name: tok.name,
        status: tok.paused ? "paused" : "running",
        lastSeen: tok.last_used_at ?? null,
        token: tok,
        createdCount: matchedCount?.created_count ?? 0,
        accessedCount: matchedCount?.accessed_count ?? 0,
      });
      seenKeys.add(nameKey);
    }

    return cards;
  }, [agents, tokens, counts]);

  const handleTogglePause = useCallback(
    async (tok: ApiTokenMetadata) => {
      if (!canManageTokens) return;
      setMutatingTokenId(tok.id);
      setError(null);
      try {
        const api = new ApiClient(token);
        const updated = await api.setTokenPaused(tok.id, !tok.paused);
        setTokens((prev) =>
          prev.map((item) => (item.id === tok.id ? updated : item)),
        );
      } catch (e: unknown) {
        setError(
          e instanceof Error ? e.message : "Failed to update token status",
        );
      } finally {
        setMutatingTokenId(null);
      }
    },
    [canManageTokens, token],
  );

  const handleConfirmRevoke = useCallback(
    async (tokenId: string) => {
      if (!canManageTokens) return;
      setMutatingTokenId(tokenId);
      setError(null);
      try {
        const api = new ApiClient(token);
        await api.revokeToken(tokenId);
        setTokens((prev) => prev.filter((item) => item.id !== tokenId));
        setConfirmRevokeId(null);
      } catch (e: unknown) {
        setError(e instanceof Error ? e.message : "Failed to revoke token");
      } finally {
        setMutatingTokenId(null);
      }
    },
    [canManageTokens, token],
  );

  const handleDrillDown = useCallback(
    (filter: ClientMemoryFilter) => {
      if (onSelectClientMemories) {
        onSelectClientMemories(filter);
      } else {
        setActiveFilter(filter);
      }
    },
    [onSelectClientMemories],
  );

  if (activeFilter) {
    return (
      <MemoryBrowser
        token={token}
        clientFilter={activeFilter}
        onClearClientFilter={() => setActiveFilter(null)}
      />
    );
  }

  return (
    <div className="space-y-8">
      <div className="flex items-center justify-between">
        <div>
          <h2 className="text-3xl font-light text-[var(--foreground,#1c1c1f)] dark:text-white tracking-tight">
            Agent Manager
          </h2>
          <p className="text-sm text-[var(--foreground-muted,#8f919a)] dark:text-white/40 mt-1">
            Monitor client memory usage and control scoped agent tokens
          </p>
        </div>
        <button
          type="button"
          disabled={loading}
          onClick={loadData}
          className="flex items-center gap-2 px-4 py-2 bg-[var(--surface-card,#ffffff)] dark:bg-white/5 hover:bg-black/5 dark:hover:bg-white/10 border border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/10 rounded-xl text-xs font-bold text-[var(--foreground,#1c1c1f)] dark:text-white transition-all disabled:opacity-50 disabled:cursor-not-allowed cursor-pointer"
        >
          <RefreshCw
            size={14}
            className={loading ? "animate-spin" : ""}
            aria-hidden="true"
          />
          Refresh
        </button>
      </div>

      {!canManageTokens && clients.some((c) => c.token !== null) && (
        <div
          data-testid="readonly-governance-notice"
          className="flex items-center gap-2 px-4 py-3 rounded-xl bg-amber-500/10 border border-amber-500/20 text-xs text-amber-800 dark:text-amber-200"
        >
          <ShieldAlert size={14} aria-hidden="true" />
          <span>
            Read-only access: admin permissions are required to pause or revoke
            client tokens.
          </span>
        </div>
      )}

      {error && (
        <div className="p-4 bg-red-500/10 border border-red-500/20 rounded-xl text-red-500 dark:text-red-400 text-sm">
          Error: {error}
        </div>
      )}

      {loading && clients.length === 0 ? (
        <div className="text-black/40 dark:text-white/20 text-sm font-mono">
          Loading agents...
        </div>
      ) : clients.length === 0 ? (
        <div className="text-center py-20 text-black/40 dark:text-white/20 bg-[var(--surface-card,#ffffff)] dark:bg-white/[0.02] border border-dashed border-[var(--border-subtle,rgba(0,0,0,0.08))] dark:border-white/10 rounded-[32px]">
          No active agents detected in the current workspace.
        </div>
      ) : (
        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-6">
          {clients.map((client) => (
            <AgentItem
              key={client.key}
              client={client}
              canManageTokens={canManageTokens}
              mutating={mutatingTokenId === client.token?.id}
              confirmingRevoke={
                client.token !== null && confirmRevokeId === client.token.id
              }
              onTogglePause={handleTogglePause}
              onRequestRevoke={(id) => setConfirmRevokeId(id)}
              onCancelRevoke={() => setConfirmRevokeId(null)}
              onConfirmRevoke={handleConfirmRevoke}
              onDrillDown={handleDrillDown}
            />
          ))}
        </div>
      )}
    </div>
  );
});
