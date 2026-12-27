import { Sparkles, Terminal, X } from "lucide-react";
import React from "react";
import { FormField } from "../ui/FormField";

interface PureRagTopSearchBarProps {
  query: string;
  onQueryChange: (q: string) => void;
  isLoading: boolean;
  totalMatches: number;
  latencyMs: number | null;
  onClear: () => void;
}

export const PureRagTopSearchBar: React.FC<PureRagTopSearchBarProps> = ({
  query,
  onQueryChange,
  isLoading,
  totalMatches,
  latencyMs,
  onClear,
}) => {
  return (
    <div className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] rounded-2xl p-3 sm:p-4 shadow-xl flex flex-col gap-2 transition-all">
      <div className="flex items-center gap-3">
        <div className="flex items-center justify-center w-10 h-10 rounded-xl bg-emerald-500/10 border border-emerald-500/30 text-emerald-400 shrink-0">
          <Sparkles className="w-5 h-5 animate-pulse" />
        </div>

        <FormField
          label="Buscar en la memoria RAG"
          srOnlyLabel
          className="relative flex-1"
        >
          {(id) => (
            <>
              <input
                id={id}
                type="text"
                data-testid="purerag-search-input"
                value={query}
                onChange={(e) => onQueryChange(e.target.value)}
                placeholder="Buscar en la memoria RAG en tiempo real (Zero-AI: BM25 + Vector + PageIndex)..."
                className="w-full bg-black/40 text-[var(--foreground)] placeholder-[var(--foreground)]/40 text-sm sm:text-base px-4 py-2.5 rounded-xl border border-[var(--border-subtle)] focus:outline-none focus:border-emerald-500/60 focus:ring-1 focus:ring-emerald-500/40 transition-all font-mono"
                // biome-ignore lint/a11y/noAutofocus: primary search bar focuses when opened
                autoFocus
              />
              {query && (
                <button
                  type="button"
                  onClick={onClear}
                  data-testid="purerag-clear-button"
                  className="absolute right-3 top-1/2 -translate-y-1/2 text-[var(--foreground)]/50 hover:text-[var(--foreground)] p-1 rounded-md transition-colors"
                  title="Limpiar búsqueda"
                >
                  <X className="w-4 h-4" />
                </button>
              )}
            </>
          )}
        </FormField>

        <div className="hidden sm:flex items-center gap-2 px-3 py-1.5 rounded-xl bg-white/[0.04] border border-[var(--border-subtle)] text-xs font-mono text-[var(--foreground)]/80">
          <Terminal className="w-3.5 h-3.5 text-emerald-400" />
          <span>Zero-AI</span>
        </div>
      </div>

      {/* Meta sub-bar */}
      <div className="flex items-center justify-between text-xs font-mono text-[var(--foreground)]/60 px-1 pt-1">
        <div className="flex items-center gap-2">
          {isLoading ? (
            <span className="text-emerald-400 flex items-center gap-1.5">
              <span className="w-2 h-2 rounded-full bg-emerald-400 animate-ping" />
              Buscando en la memoria...
            </span>
          ) : query ? (
            <span className="text-[var(--foreground)]/80">
              <strong className="text-[var(--foreground)]">{totalMatches}</strong> documentos coincidentes
            </span>
          ) : (
            <span>Teclea una palabra para buscar en tiempo real</span>
          )}
        </div>

        {latencyMs !== null && query && (
          <div className="text-[var(--foreground)]/60">
            Latencia: <span className="text-[#39ff14] font-medium">{latencyMs}ms</span>
          </div>
        )}
      </div>
    </div>
  );
};
