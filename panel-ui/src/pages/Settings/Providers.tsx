import { Cpu, Globe, RefreshCcw, Save, ShieldCheck, Zap } from "lucide-react";
import { motion } from "motion/react";
import React, { useCallback, useEffect, useMemo, useState } from "react";
import {
  ApiClient,
  type ProviderConfig,
  type ProviderQuota,
  type SystemScan,
} from "../../api/client";
import { ApiKeyInput } from "../../components/ApiKeyInput";
import { CliAgentList } from "../../components/CliAgentList";
import { HeadlessToggle } from "../../components/HeadlessToggle";
import { OfflineModelManager } from "../../components/OfflineModelManager";
import { OllamaModelManager } from "../../components/OllamaModelManager";
import { ProviderSelector } from "../../components/ProviderSelector";
import { QuotaTable } from "../../components/QuotaTable";

interface ProvidersPageProps {
  token: string;
}

const CLI_AGENTS = [
  { name: "Xavier Core", status: "logged_in" as const, enabled: true },
  { name: "Code Graph", status: "not_logged_in" as const, enabled: true },
  {
    name: "Swarm Master",
    status: "not_installed" as const,
    enabled: false,
  },
];

function scanProviders(scan: SystemScan | null) {
  if (!scan) return [];
  const agents = (scan.cli_agents ?? [])
    .filter((a) => a.installed)
    .map((a) => ({ name: a.name, configured: a.logged_in }));
  const ollama = scan.ollama?.installed
    ? [{ name: "ollama", configured: scan.ollama.running }]
    : [];
  return [...agents, ...ollama];
}

export default function ProvidersPage({ token }: ProvidersPageProps) {
  const [client] = useState(() => new ApiClient(token));
  const [loading, setLoading] = useState(true);
  const [saving, setSaving] = useState(false);

  const [systemScan, setSystemScan] = useState<SystemScan | null>(null);
  const [quotas, setQuotas] = useState<ProviderQuota[]>([]);
  const [configs, setConfigs] = useState<ProviderConfig[]>([]);

  const [activeProvider, setActiveProvider] = useState("gemini");
  const [headlessEnabled, setHeadlessEnabled] = useState(true);
  const [headlessPort, setHeadlessPort] = useState(8006);

  const handleAgentToggle = useCallback(() => {}, []);
  const handleAgentLogin = useCallback(() => {}, []);

  const fetchData = useCallback(async () => {
    try {
      const [scan, quotaList, configList] = await Promise.all([
        client.systemScan(),
        client.getProvidersQuota(),
        client.getProvidersConfig(),
      ]);
      setSystemScan(scan);
      setQuotas(quotaList);
      setConfigs(configList.providers);

      // Assume first configured cloud provider is active or use local
      const firstConfigured = scanProviders(scan).find((p) => p.configured);
      if (firstConfigured) setActiveProvider(firstConfigured.name);
    } catch (e) {
      console.error("Failed to fetch provider data:", e);
    } finally {
      setLoading(false);
    }
  }, [client]);

  useEffect(() => {
    fetchData();
    const interval = setInterval(fetchData, 30000);
    return () => clearInterval(interval);
  }, [fetchData]);

  const handleSave = async () => {
    setSaving(true);
    try {
      await client.updateProvidersConfig(configs);
      await fetchData();
    } catch (e) {
      alert("Failed to save configuration");
    } finally {
      setSaving(false);
    }
  };

  const updateConfig = useCallback((name: string, fields: Partial<ProviderConfig>) => {
    setConfigs((prev) =>
      prev.map((c) => (c.provider === name ? { ...c, ...fields } : c)),
    );
  }, []);

  const mappedQuotas = useMemo(() => {
    return quotas.map((q) => ({
      provider: q.provider,
      tier: q.weekly_quota > 500000 ? "Pro" : "Free",
      requests: `${q.used_today / 100}K / 5K`, // Simulated request count
      tokens: `${(q.used_today / 1000).toFixed(1)}K / ${(q.weekly_quota / 1000).toFixed(0)}K`,
      reset: "2h",
      status: q.rate_limited_until
        ? "red"
        : ((q.weekly_quota > 0 && q.used_weekly / q.weekly_quota > 0.8
            ? "yellow"
            : "green") as "red" | "yellow" | "green"),
    }));
  }, [quotas]);

  const mappedProviders = useMemo(() => {
    return scanProviders(systemScan).map((p) => ({
      name: p.name,
      status: (p.configured ? "running" : "error") as "running" | "error" | "degraded",
      configured: p.configured,
    }));
  }, [systemScan]);

  const handleTestProvider = useCallback(async (provider: string) => {
    await client.testProvider(provider);
  }, [client]);

  if (loading) {
    return (
      <div className="flex items-center justify-center h-full">
        <RefreshCcw className="w-8 h-8 text-[#39ff14] animate-spin opacity-50" />
      </div>
    );
  }

  return (
    <motion.div
      initial={{ opacity: 0 }}
      animate={{ opacity: 1 }}
      className="flex flex-col gap-8 pb-12"
    >
      <div className="flex items-center justify-between">
        <div>
          <h2 className="text-3xl font-light text-[var(--foreground)] dark:text-white tracking-tight">
            AI Provider Ecosystem
          </h2>
          <p className="text-sm text-[var(--foreground)]/40 dark:text-white/40 mt-1">
            Manage LLM backends, API keys and system-wide routing.
          </p>
        </div>
        <button
          type="button"
          onClick={handleSave}
          disabled={saving}
          className="flex items-center gap-2 px-6 py-2.5 bg-[#39ff14] text-black font-bold rounded-xl hover:shadow-[0_0_20px_rgba(57,255,20,0.4)] transition-all disabled:opacity-50"
        >
          {saving ? (
            <RefreshCcw className="w-4 h-4 animate-spin" />
          ) : (
            <Save className="w-4 h-4" />
          )}
          {saving ? "Saving..." : "Apply Changes"}
        </button>
      </div>

      <div className="grid grid-cols-1 lg:grid-cols-3 gap-8">
        <div className="lg:col-span-2 space-y-8">
          {/* Active Provider & General Status */}
          <section className="bg-[var(--surface-card)] dark:bg-[#050505]/30 border border-[var(--border-subtle)] dark:border-white/5 rounded-[32px] p-8">
            <div className="flex items-center gap-2 mb-6">
              <Globe className="w-4 h-4 text-[#39ff14]" />
              <h3 className="text-xs uppercase tracking-[0.2em] font-bold text-[var(--foreground)]/60 dark:text-white/60">
                Primary Routing
              </h3>
            </div>
            <div className="grid grid-cols-1 md:grid-cols-2 gap-8 items-end">
              <ProviderSelector
                providers={mappedProviders}
                activeProvider={activeProvider}
                onSwitch={setActiveProvider}
              />
              <div className="flex gap-4 p-4 bg-black/5 dark:bg-white/5 rounded-2xl border border-[var(--border-subtle)] dark:border-white/5">
                <div className="p-2 bg-[#39ff14]/10 rounded-lg">
                  <ShieldCheck className="w-5 h-5 text-[#39ff14]" />
                </div>
                <div>
                  <p className="text-[10px] text-[var(--foreground)]/40 dark:text-white/40 uppercase font-bold tracking-wider">
                    Security Policy
                  </p>
                  <p className="text-sm text-[var(--foreground)]/90 dark:text-white/90">Hardware-Backed Keys</p>
                </div>
              </div>
            </div>
          </section>

          {/* Ollama Model Manager (Ola 4 hot-swap UI) */}
          <OllamaModelManager token={token} onModelChanged={fetchData} />

          {/* Offline GGUF Local Model Manager */}
          <OfflineModelManager token={token} />

          {/* API Credentials */}
          <section className="space-y-6">
            <div className="flex items-center gap-2 px-2">
              <Cpu className="w-4 h-4 text-[var(--foreground)]/40 dark:text-white/40" />
              <h3 className="text-xs uppercase tracking-[0.2em] font-bold text-[var(--foreground)]/40 dark:text-white/40">
                Model Credentials
              </h3>
            </div>
            <div className="grid gap-4">
              {configs.map((config) => (
                <ProviderConfigCard
                  key={config.provider}
                  config={config}
                  onUpdateConfig={updateConfig}
                  onTestProvider={handleTestProvider}
                />
              ))}
            </div>
          </section>
        </div>

        <div className="space-y-8">
          {/* Headless Toggle */}
          <HeadlessToggle
            enabled={headlessEnabled}
            port={headlessPort}
            onToggle={setHeadlessEnabled}
            onPortChange={setHeadlessPort}
          />

          {/* CLI Agents */}
          <section className="space-y-4">
            <div className="flex items-center gap-2 px-2">
              <Zap className="w-4 h-4 text-[var(--foreground)]/40 dark:text-white/40" />
              <h3 className="text-xs uppercase tracking-[0.2em] font-bold text-[var(--foreground)]/40 dark:text-white/40">
                CLI Agents
              </h3>
            </div>
            <CliAgentList
              agents={CLI_AGENTS}
              onToggle={handleAgentToggle}
              onLogin={handleAgentLogin}
            />
          </section>
        </div>
      </div>

      {/* Quota Table */}
      <section className="space-y-4 mt-4">
        <div className="flex items-center justify-between px-2">
          <div className="flex items-center gap-2">
            <RefreshCcw className="w-4 h-4 text-[var(--foreground)]/40 dark:text-white/40" />
            <h3 className="text-xs uppercase tracking-[0.2em] font-bold text-[var(--foreground)]/40 dark:text-white/40">
              Usage & Quotas
            </h3>
          </div>
          <span className="text-[10px] text-[var(--foreground)]/30 dark:text-white/30 italic">
            Auto-refreshes every 30s
          </span>
        </div>
        <QuotaTable quotas={mappedQuotas} />
      </section>
    </motion.div>
  );
}


/**
 * ⚡ Bolt Performance Optimization
 *
 * 💡 What: Extracted inline map items into a memoized component and wrapped handlers in useCallback.
 * 🎯 Why: Re-renders of ProvidersPage (e.g. typing in one config input field) caused O(N) array mapping and DOM reconciliation of all config items.
 * 📊 Impact: Eliminates unnecessary re-renders of configuration cards when other fields or parent state changes.
 */
interface ProviderConfigCardProps {
  config: ProviderConfig;
  onUpdateConfig: (name: string, fields: Partial<ProviderConfig>) => void;
  onTestProvider: (provider: string) => Promise<void>;
}

const ProviderConfigCard = React.memo(function ProviderConfigCard({
  config,
  onUpdateConfig,
  onTestProvider,
}: ProviderConfigCardProps) {
  return (
    <div className="bg-[var(--surface-card)] dark:bg-[#050505]/30 border border-[var(--border-subtle)] dark:border-white/5 rounded-2xl p-6">
      <div className="flex items-center justify-between mb-4">
        <h4 className="text-sm font-bold capitalize">{config.provider}</h4>
        <div className="flex items-center gap-4">
          <div className="flex flex-col items-end">
            <label
              htmlFor={`${config.provider}-model-input`}
              className="text-[9px] text-[var(--foreground)]/30 dark:text-white/30 uppercase font-bold"
            >
              Model
            </label>
            <input
              id={`${config.provider}-model-input`}
              value={config.model}
              onChange={(e) =>
                onUpdateConfig(config.provider, {
                  model: e.target.value,
                })
              }
              className="bg-transparent rounded px-1 text-right text-xs text-[var(--foreground)]/80 dark:text-white/80 focus:text-[#39ff14] focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--border-focus)]"
            />
          </div>
        </div>
      </div>
      <ApiKeyInput
        label="API Key"
        value={config.api_key || ""}
        onChange={(val) => onUpdateConfig(config.provider, { api_key: val })}
        onTest={() => onTestProvider(config.provider)}
        onRemove={() => onUpdateConfig(config.provider, { api_key: "" })}
      />
      {config.provider === "local" && (
        <div className="mt-4">
          <label
            htmlFor={`${config.provider}-endpoint-input`}
            className="text-[10px] uppercase text-[var(--foreground)]/50 dark:text-white/50 tracking-widest block mb-2"
          >
            Endpoint URL
          </label>
          <input
            id={`${config.provider}-endpoint-input`}
            value={config.base_url || ""}
            onChange={(e) =>
              onUpdateConfig(config.provider, {
                base_url: e.target.value,
              })
            }
            className="w-full bg-black/5 dark:bg-black/40 border border-[var(--border-subtle)] dark:border-white/5 rounded-lg px-4 py-2 text-xs font-mono outline-none focus:border-[#39ff14]/30"
            placeholder="http://localhost:11434"
          />
        </div>
      )}
    </div>
  );
});