import { ShieldAlert, ShieldCheck, Terminal } from "lucide-react";
import React from "react";

export interface CliAgentStatus {
  name: string;
  status: "logged_in" | "not_logged_in" | "not_installed";
  version?: string | null;
}

interface CliAgentListProps {
  agents: CliAgentStatus[];
}

const CliAgentItem = React.memo(function CliAgentItem({
  agent,
}: {
  agent: CliAgentStatus;
}) {
  return (
    <div className="bg-[var(--surface-card)] border border-[var(--border-subtle)] rounded-2xl p-4 transition-colors">
      <div className="flex items-start justify-between gap-3 mb-3">
        <div className="flex items-center gap-3 min-w-0">
          <div className="p-2 bg-[var(--surface)] border border-[var(--border-subtle)] rounded-lg shrink-0">
            <Terminal
              className="w-4 h-4 text-[var(--foreground-muted)]"
              aria-hidden="true"
            />
          </div>
          <div className="min-w-0">
            <h4 className="text-sm font-semibold capitalize text-[var(--foreground)] truncate">
              {agent.name}
            </h4>
            <p className="text-[10px] text-[var(--foreground-muted)] font-mono truncate">
              {agent.version ? `v${agent.version}` : "Detected CLI agent"}
            </p>
          </div>
        </div>
      </div>

      <div className="flex items-center">
        <StatusBadge status={agent.status} />
      </div>
    </div>
  );
});

export function CliAgentList({ agents }: CliAgentListProps) {
  if (agents.length === 0) {
    return (
      <div
        data-testid="cli-agents-empty"
        className="p-5 rounded-2xl bg-[var(--surface-card)] border border-[var(--border-subtle)] text-xs text-[var(--foreground-muted)]"
      >
        No CLI agents detected on this host.
      </div>
    );
  }

  return (
    <div className="grid grid-cols-1 gap-3" data-testid="cli-agents-list">
      {agents.map((agent) => (
        <CliAgentItem key={agent.name} agent={agent} />
      ))}
    </div>
  );
}

function StatusBadge({ status }: { status: CliAgentStatus["status"] }) {
  if (status === "logged_in") {
    return (
      <div className="flex items-center gap-1.5 text-emerald-600 dark:text-emerald-400 text-[11px] font-medium bg-emerald-500/10 px-2.5 py-0.5 rounded-full border border-emerald-500/20">
        <ShieldCheck className="w-3 h-3" aria-hidden="true" />
        Logged In
      </div>
    );
  }
  if (status === "not_logged_in") {
    return (
      <div className="flex items-center gap-1.5 text-amber-600 dark:text-amber-400 text-[11px] font-medium bg-amber-500/10 px-2.5 py-0.5 rounded-full border border-amber-500/20">
        <ShieldAlert className="w-3 h-3" aria-hidden="true" />
        Auth Required
      </div>
    );
  }
  return (
    <div className="flex items-center gap-1.5 text-[var(--foreground-muted)] text-[11px] font-medium bg-[var(--surface)] px-2.5 py-0.5 rounded-full border border-[var(--border-subtle)]">
      Not Installed
    </div>
  );
}
