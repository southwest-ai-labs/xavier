import React, { useEffect, useState } from "react";
import { malocaApi, Proposal } from "../api";
import { Landmark, Vote, Target, CheckCircle2, Clock, XCircle, BarChart3 } from "lucide-react";
import ColabAuthButton from "../../components/ColabAuthButton";
import { InlineAlert } from "../../components/ui/InlineAlert";

const getStatusIcon = (status: string) => {
  switch (status.toLowerCase()) {
    case 'open': return <Clock size={16} className="text-amber-400" />;
    case 'closed': return <CheckCircle2 size={16} className="text-[var(--accent)]" />;
    case 'reconsidering': return <XCircle size={16} className="text-rose-400" />;
    case 'analyzing': return <BarChart3 size={16} className="text-cyan-400" />;
    default: return <Target size={16} className="text-[var(--foreground)]" />;
  }
};

const getStatusColor = (status: string) => {
  switch (status.toLowerCase()) {
    case 'open': return 'text-amber-400 border-amber-400/20 bg-amber-400/10';
    case 'closed': return 'text-[var(--accent)] border-[color-mix(in_srgb,var(--accent)_20%,transparent)] bg-[color-mix(in_srgb,var(--accent)_10%,transparent)]';
    case 'reconsidering': return 'text-rose-400 border-rose-400/20 bg-rose-400/10';
    case 'analyzing': return 'text-cyan-400 border-cyan-400/20 bg-cyan-400/10';
    default: return 'text-[var(--foreground)] border-[var(--border-subtle)] bg-white/5';
  }
};

/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted proposal row into ProposalItem and wrapped in React.memo()
 * 🎯 Why: When local state related to a proposal changes (such as casting a vote),
 *         GovernanceTab would re-render the entire list of proposals causing O(N)
 *         performance bottleneck.
 * 📊 Impact: Eliminates O(N) rendering for unchanged proposal items.
 */
const ProposalItem = React.memo(function ProposalItem({ proposal }: { proposal: Proposal }) {
  return (
    <div className="glass-panel p-4 border border-[var(--border-subtle)] rounded-xl bg-[var(--surface)] hover:bg-white/[0.02] transition-colors">
      <div className="flex items-start justify-between gap-4">
        <div className="flex-1">
          <div className="flex items-center gap-2 mb-1.5">
            <span className="font-mono text-xs text-cyan-400/50">#{proposal.id.substring(0, 8)}</span>
            <h5 className="text-[var(--foreground)] font-medium text-sm">{proposal.title}</h5>
          </div>
          <p className="text-xs text-[var(--foreground)] line-clamp-2">{proposal.body}</p>
        </div>
        <div className={`flex items-center gap-1.5 px-2.5 py-1 rounded-full border text-[10px] uppercase font-mono tracking-wider ${getStatusColor(proposal.status)}`}>
          {getStatusIcon(proposal.status)}
          {proposal.status}
        </div>
      </div>
      <div className="mt-4 pt-3 border-t border-[var(--border-subtle)] flex items-center justify-between text-xs text-[var(--foreground)]">
        <div className="flex gap-4">
          <span className="flex items-center gap-1.5">
            <Clock size={12} />
            {new Date(proposal.created_at).toLocaleDateString()}
          </span>
          <span className="font-mono px-1.5 py-0.5 rounded bg-white/5">
            Type: {proposal.type}
          </span>
        </div>
        {proposal.status === 'open' && (
          <button type="button" className="text-cyan-400 hover:text-cyan-300 font-mono transition-colors">
            Cast Vote →
          </button>
        )}
      </div>
    </div>
  );
});

export function GovernanceTab() {
  const [proposals, setProposals] = useState<Proposal[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let mounted = true;
    malocaApi.getProposals()
      .then((data) => {
        if (mounted) setProposals(data);
      })
      .catch((err) => {
        if (mounted) setError(err.message);
      })
      .finally(() => {
        if (mounted) setLoading(false);
      });

    return () => { mounted = false; };
  }, []);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-48">
        <div className="text-cyan-400 font-mono text-sm animate-pulse">Synchronizing Consensus State...</div>
      </div>
    );
  }

  if (error) {
    return (
      <InlineAlert
        variant="error"
        className="p-4 bg-rose-950/30 border border-rose-800/50 rounded-lg text-rose-300 text-xs font-mono"
      >
        Consensus Error: {error}
      </InlineAlert>
    );
  }

  return (
    <div className="space-y-6">
      <div className="flex justify-between items-center mb-2">
        <div>
          <h3 className="text-lg font-semibold text-[var(--foreground)] flex items-center gap-2">
            <Landmark size={18} className="text-cyan-400" />
            DAO Governance
          </h3>
          <p className="text-xs text-[var(--foreground)] mt-1">Council node consensus & parameter voting</p>
        </div>
        <button
          type="button"
          className="flex items-center gap-1.5 px-3 py-1.5 text-xs font-mono bg-cyan-500/10 hover:bg-cyan-500/20 text-cyan-400 border border-cyan-500/30 rounded transition-colors"
          onClick={() => alert("Submit proposal functionality coming soon")}
        >
          <Vote size={14} />
          Submit Proposal
        </button>
      </div>

      <div className="grid grid-cols-1 md:grid-cols-3 gap-4 mb-6">
        <div className="glass-panel p-4 border border-[var(--border-subtle)] rounded-xl bg-[var(--surface)]">
          <div className="text-[var(--foreground)] text-xs font-mono mb-1">Active Proposals</div>
          <div className="text-2xl font-bold text-[var(--foreground)]">{proposals.filter(p => p.status === 'open').length}</div>
        </div>
        <div className="glass-panel p-4 border border-[var(--border-subtle)] rounded-xl bg-[var(--surface)]">
          <div className="text-[var(--foreground)] text-xs font-mono mb-1">Total Passed</div>
          <div className="text-2xl font-bold text-[var(--accent)]">{proposals.filter(p => p.status === 'closed').length}</div>
        </div>
        <div className="glass-panel p-4 border border-[var(--border-subtle)] rounded-xl bg-[var(--surface)]">
          <div className="text-[var(--foreground)] text-xs font-mono mb-1">Participation Rate</div>
          <div className="text-2xl font-bold text-cyan-400">--%</div>
        </div>
      </div>

      <div className="space-y-3">
        <h4 className="text-sm font-medium text-[var(--foreground)] mb-3 border-b border-[var(--border-subtle)] pb-2">Recent Proposals</h4>
        {proposals.length === 0 ? (
          <div className="text-center py-8 text-xs text-[var(--foreground)] italic border border-dashed border-[var(--border-subtle)] rounded-lg">
            No proposals found in current era.
          </div>
        ) : (
          proposals.map(proposal => (
            <ProposalItem key={proposal.id} proposal={proposal} />
          ))
        )}
      </div>

      {/* Compute & Entrenamiento Section */}
      <div className="mt-8 pt-6 border-t border-[var(--border-subtle)] space-y-4">
        <div>
          <h4 className="text-sm font-medium text-[var(--foreground)] flex items-center gap-2">
            Compute & Entrenamiento
          </h4>
          <p className="text-xs text-[var(--foreground)] mt-1">
            Gestión de recursos de cómputo externos y vinculación de Google Colab para entrenamiento de modelos.
          </p>
        </div>

        <div className="bg-amber-500/5 border border-amber-500/20 rounded-xl p-4 space-y-2">
          <div className="text-amber-400 font-medium text-xs">
            Google Colab (P3): Los datos serán anonimizados antes de enviarse. Google procesará el dataset durante el entrenamiento.
          </div>
          <p className="text-xs text-[var(--foreground)]">
            Al conectar tu cuenta de Google Colab, se autorizará la ejecución de entornos de entrenamiento distribuido bajo strictly aceptadas garantías de privacidad P3.
          </p>
        </div>

        <div className="pt-2">
          <ColabAuthButton />
        </div>
      </div>
    </div>
  );
}
