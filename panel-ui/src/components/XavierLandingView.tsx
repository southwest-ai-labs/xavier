import React, { useState } from "react";
import {
  XAVIER_CLOUD_HOSTNAME,
  XAVIER_CLOUD_URL,
  XAVIER_GITHUB_URL,
} from "../config/cloud";
import {
  Shield,
  Terminal,
  Database,
  ExternalLink,
  Sparkles,
  Lock,
  Boxes,
  ArrowRight,
  Globe,
  CheckCircle2,
  Cpu,
  Layers,
  Search,
  Code2,
  Key,
  BookOpen,
  FileText,
  Activity,
  Server,
  ChevronDown,
  Filter,
} from "lucide-react";
import { useTranslation, type SupportedLanguage } from "../i18n";
import {
  CANONICAL_ROADMAP,
  FEATURE_CATALOG,
  MCP_TOOLS_SUITE,
  type FeatureItem,
} from "../constants/landingData";

export function XavierLandingView() {
  const { t, currentLocale, setLocale, languages, isAutoDetected } = useTranslation();
  const [activePrivacy, setActivePrivacy] = useState<"p4" | "p3">("p4");
  const [activeToolTab, setActiveToolTab] = useState<"mcp" | "cli" | "rest">("mcp");
  const [activeFeatureFilter, setActiveFeatureFilter] = useState<string>("all");
  const [activeToolCategory, setActiveToolCategory] = useState<string>("all");
  const [isLangMenuOpen, setIsLangMenuOpen] = useState<boolean>(false);

  const CLOUD_URL = XAVIER_CLOUD_URL;

  const pipelineSteps = [
    {
      phase: "01",
      title: t("pipeline.p1Title"),
      tech: "sqlite-vec + AST Multi-Language",
      desc: t("pipeline.p1Desc"),
    },
    {
      phase: "02",
      title: t("pipeline.p2Title"),
      tech: "IntrospectionEngine + CurationGate",
      desc: t("pipeline.p2Desc"),
    },
    {
      phase: "03",
      title: t("pipeline.p3Title"),
      tech: "P4 Local / P3 Zero-Leak",
      desc: t("pipeline.p3Desc"),
    },
    {
      phase: "04",
      title: t("pipeline.p4Title"),
      tech: "GGUF / Q4_K_M (0.5B – 3B)",
      desc: t("pipeline.p4Desc"),
    },
  ];

  const filteredFeatures = FEATURE_CATALOG.filter((f) => {
    if (activeFeatureFilter === "all") return true;
    if (activeFeatureFilter === "v1_core") return f.tier === "v1_core";
    if (activeFeatureFilter === "experimental_opt_in") return f.tier === "experimental_opt_in";
    return f.category === activeFeatureFilter;
  });

  const filteredTools = MCP_TOOLS_SUITE.filter((tItem) => {
    if (activeToolCategory === "all") return true;
    return tItem.category === activeToolCategory;
  });

  const currentLangObj = languages.find((l) => l.code === currentLocale) || languages[0];

  return (
    <div className="min-h-screen bg-[var(--background,#090d16)] text-[var(--foreground,#f1f5f9)] font-sans selection:bg-emerald-500/30 selection:text-emerald-200 relative overflow-x-hidden">
      {/* Background Gradients */}
      <div className="fixed inset-0 pointer-events-none z-0">
        <div className="absolute -top-40 left-1/2 -translate-x-1/2 w-[1000px] h-[500px] bg-emerald-500/10 rounded-full blur-[140px]" />
        <div className="absolute top-[600px] -left-40 w-[600px] h-[600px] bg-indigo-500/10 rounded-full blur-[160px]" />
        <div className="absolute top-[1200px] -right-40 w-[700px] h-[700px] bg-cyan-500/10 rounded-full blur-[160px]" />
        <div className="absolute inset-0 bg-[radial-gradient(ellipse_80%_80%_at_50%_-20%,rgba(16,185,129,0.15),rgba(255,255,255,0))]" />
      </div>

      {/* Top Navbar */}
      <nav className="relative z-30 border-b border-[var(--border-subtle,#1e293b)] bg-[var(--surface,#0b0f19)]/80 dark:bg-black/60 backdrop-blur-xl sticky top-0">
        <div className="max-w-7xl mx-auto px-4 sm:px-6 lg:px-8 h-16 flex items-center justify-between gap-2">
          {/* Brand */}
          <div className="flex items-center gap-3">
            <div className="w-9 h-9 rounded-xl bg-emerald-500/20 border border-emerald-500/40 flex items-center justify-center text-emerald-400 font-mono font-bold text-base shadow-[0_0_15px_rgba(16,185,129,0.3)]">
              X
            </div>
            <div>
              <div className="flex items-center gap-2">
                <span className="font-bold tracking-wider text-[var(--foreground,#fff)] text-lg font-mono">
                  XAVIER
                </span>
                <span className="text-[10px] uppercase font-mono px-2 py-0.5 rounded bg-emerald-500/10 border border-emerald-500/30 text-emerald-400">
                  {t("nav.brandSubtitle")}
                </span>
              </div>
            </div>
          </div>

          {/* Center Navigation Links */}
          <div className="hidden lg:flex items-center gap-6 text-xs font-mono text-[var(--foreground)]/70">
            <a href="#pipeline" className="hover:text-emerald-400 transition-colors">
              Pipeline
            </a>
            <a href="#roadmap" className="hover:text-emerald-400 transition-colors">
              {t("nav.roadmap")}
            </a>
            <a href="#features" className="hover:text-emerald-400 transition-colors">
              {t("nav.features")}
            </a>
            <a href="#tools" className="hover:text-emerald-400 transition-colors">
              {t("nav.tools")}
            </a>
            <a href="#privacy" className="hover:text-emerald-400 transition-colors">
              Privacy (P4/P3)
            </a>
          </div>

          {/* Right Controls: Language Selector + External Links + CTA */}
          <div className="flex items-center gap-2 sm:gap-3">
            {/* Top 10 Language Dropdown */}
            <div className="relative">
              <button
                type="button"
                onClick={() => setIsLangMenuOpen(!isLangMenuOpen)}
                className="flex items-center gap-1.5 px-2.5 py-1.5 rounded-lg bg-[var(--surface-card,#131b2e)] hover:bg-[var(--surface-card)]/80 border border-[var(--border-subtle,#1e293b)] text-xs font-mono text-[var(--foreground)] transition-all"
                title="Select language / Seleccionar idioma"
                aria-label="Language selector"
                aria-expanded={isLangMenuOpen}
                aria-haspopup="menu"
              >
                <Globe className="w-3.5 h-3.5 text-emerald-400" />
                <span className="font-bold">{currentLangObj.native}</span>
                {isAutoDetected && (
                  <span className="hidden sm:inline-block text-[9px] px-1 py-0.2 rounded bg-emerald-500/10 text-emerald-400 border border-emerald-500/20">
                    Auto
                  </span>
                )}
                <ChevronDown className="w-3 h-3 opacity-60" />
              </button>

              {isLangMenuOpen && (
                <div className="absolute right-0 mt-2 w-56 rounded-xl bg-[var(--surface,#0f172a)] border border-[var(--border-subtle,#1e293b)] shadow-2xl py-2 z-50 backdrop-blur-xl animate-in fade-in slide-in-from-top-2">
                  <div className="px-3 py-1 text-[10px] font-mono uppercase tracking-wider text-[var(--foreground)]/50 border-b border-[var(--border-subtle,#1e293b)] mb-1 flex items-center justify-between">
                    <span>Top 10 Languages</span>
                    {isAutoDetected && <span className="text-emerald-400">Auto-detected</span>}
                  </div>
                  <div className="max-h-72 overflow-y-auto">
                    {languages.map((lang) => (
                      <button
                        key={lang.code}
                        type="button"
                        onClick={() => {
                          setLocale(lang.code as SupportedLanguage);
                          setIsLangMenuOpen(false);
                        }}
                        className={`w-full text-left px-3 py-2 text-xs flex items-center justify-between hover:bg-emerald-500/10 transition-colors ${
                          currentLocale === lang.code
                            ? "text-emerald-400 font-bold bg-emerald-500/5"
                            : "text-[var(--foreground)]/80"
                        }`}
                      >
                        <div className="flex items-center gap-2">
                          <span className="font-mono text-xs">{lang.native}</span>
                          <span className="text-[10px] opacity-60 font-mono">({lang.name})</span>
                        </div>
                        {currentLocale === lang.code && (
                          <CheckCircle2 className="w-3.5 h-3.5 text-emerald-400" />
                        )}
                      </button>
                    ))}
                  </div>
                </div>
              )}
            </div>

            <a
              href="https://swal.network"
              className="text-xs font-mono text-[var(--foreground)]/70 hover:text-[var(--foreground)] dark:hover:text-white px-2.5 py-1.5 rounded-lg hover:bg-white/5 transition-all hidden md:flex items-center gap-1"
            >
              <span>SWAL Mesh</span>
              <ExternalLink className="w-3 h-3" />
            </a>

            <a
              href={CLOUD_URL}
              className="inline-flex items-center gap-2 px-3 sm:px-4 py-2 rounded-lg bg-emerald-500 hover:bg-emerald-400 text-black text-xs font-mono font-bold transition-all shadow-[0_0_20px_rgba(16,185,129,0.4)] hover:scale-[1.02] active:scale-[0.98]"
            >
              <span>{t("nav.login")}</span>
              <ArrowRight className="w-3.5 h-3.5" />
            </a>
          </div>
        </div>
      </nav>

      {/* Hero Section */}
      <section className="relative z-10 pt-16 pb-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto text-center">
        <div className="inline-flex items-center gap-2 px-3 py-1.5 rounded-full bg-emerald-500/10 border border-emerald-500/30 text-emerald-400 text-xs font-mono mb-8 animate-pulse shadow-[0_0_20px_rgba(16,185,129,0.2)]">
          <Sparkles className="w-3.5 h-3.5" />
          <span>{t("hero.badge")}</span>
        </div>

        <h1 className="text-4xl sm:text-6xl lg:text-7xl font-extrabold tracking-tight text-[var(--foreground)] mb-6 leading-tight">
          {t("hero.title")} <br />
          <span className="bg-clip-text text-transparent bg-gradient-to-r from-emerald-400 via-cyan-400 to-indigo-400 drop-shadow-[0_0_35px_rgba(16,185,129,0.3)]">
            {t("hero.titleGradient")}
          </span>
        </h1>

        <p className="max-w-3xl mx-auto text-base sm:text-lg text-[var(--foreground)]/70 leading-relaxed mb-10">
          {t("hero.description")}
        </p>

        {/* CTA Group */}
        <div className="flex flex-col sm:flex-row items-center justify-center gap-4 mb-16">
          <a
            href={CLOUD_URL}
            className="w-full sm:w-auto inline-flex items-center justify-center gap-2 px-6 py-3.5 rounded-xl bg-emerald-500 hover:bg-emerald-400 text-black text-sm font-mono font-bold transition-all shadow-[0_0_25px_rgba(16,185,129,0.5)] hover:scale-[1.03] active:scale-[0.98]"
          >
            <span>{t("hero.ctaCloud")}</span>
            <ExternalLink className="w-4 h-4" />
          </a>
          <a
            href="https://github.com/southwest-ai-labs/xavier/releases"
            target="_blank"
            rel="noopener noreferrer"
            className="w-full sm:w-auto inline-flex items-center justify-center gap-2 px-6 py-3.5 rounded-xl bg-[var(--surface-card,#131b2e)] hover:bg-[var(--surface-card)]/80 border border-[var(--border-subtle,#1e293b)] text-[var(--foreground)] text-sm font-mono transition-all hover:border-emerald-500/30"
          >
            <Terminal className="w-4 h-4 text-emerald-400" />
            <span>{t("hero.ctaDaemon")}</span>
          </a>
        </div>

        {/* Live Metrics Grid */}
        <div className="grid grid-cols-2 sm:grid-cols-5 gap-3 max-w-5xl mx-auto">
          <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)]/80 border border-[var(--border-subtle,#1e293b)] backdrop-blur-md">
            <div className="text-2xl font-bold font-mono text-emerald-400">{t("hero.metricBoot")}</div>
            <div className="text-[11px] text-[var(--foreground)]/70 mt-1 font-mono uppercase">
              {t("hero.metricBootLabel")}
            </div>
          </div>
          <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)]/80 border border-[var(--border-subtle,#1e293b)] backdrop-blur-md">
            <div className="text-2xl font-bold font-mono text-cyan-400">{t("hero.metricSearch")}</div>
            <div className="text-[11px] text-[var(--foreground)]/70 mt-1 font-mono uppercase">
              {t("hero.metricSearchLabel")}
            </div>
          </div>
          <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)]/80 border border-[var(--border-subtle,#1e293b)] backdrop-blur-md">
            <div className="text-2xl font-bold font-mono text-indigo-400">{t("hero.metricInference")}</div>
            <div className="text-[11px] text-[var(--foreground)]/70 mt-1 font-mono uppercase">
              {t("hero.metricInferenceLabel")}
            </div>
          </div>
          <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)]/80 border border-[var(--border-subtle,#1e293b)] backdrop-blur-md">
            <div className="text-2xl font-bold font-mono text-emerald-400">{t("hero.metricPrivacy")}</div>
            <div className="text-[11px] text-[var(--foreground)]/70 mt-1 font-mono uppercase">
              {t("hero.metricPrivacyLabel")}
            </div>
          </div>
          <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)]/80 border border-[var(--border-subtle,#1e293b)] backdrop-blur-md col-span-2 sm:col-span-1">
            <div className="text-2xl font-bold font-mono text-emerald-400">113 / 129</div>
            <div className="text-[11px] text-[var(--foreground)]/70 mt-1 font-mono uppercase">
              Features Estables
            </div>
          </div>
        </div>
      </section>

      {/* Pipeline Section */}
      <section id="pipeline" className="relative z-10 py-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto border-t border-[var(--border-subtle,#1e293b)]">
        <div className="text-center mb-16">
          <div className="inline-flex items-center gap-2 px-3 py-1 rounded-full bg-cyan-500/10 border border-cyan-500/30 text-cyan-400 text-xs font-mono mb-3">
            {t("pipeline.tag")}
          </div>
          <h2 className="text-3xl sm:text-4xl font-bold text-[var(--foreground)] mb-4">
            {t("pipeline.title")}
          </h2>
          <p className="text-[var(--foreground)]/70 text-sm max-w-2xl mx-auto">
            {t("pipeline.subtitle")}
          </p>
        </div>

        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-4 gap-6">
          {pipelineSteps.map((step) => (
            <div
              key={step.phase}
              className="p-6 rounded-2xl bg-[var(--surface-card,#131b2e)]/70 border border-[var(--border-subtle,#1e293b)] hover:border-emerald-500/40 transition-all duration-300 group flex flex-col justify-between hover:bg-[var(--surface-card)]"
            >
              <div>
                <span className="text-xs font-mono font-bold text-emerald-400">FASE {step.phase}</span>
                <h3 className="text-lg font-bold text-[var(--foreground)] mt-2 mb-3 group-hover:text-emerald-400 transition-colors">
                  {step.title}
                </h3>
                <p className="text-xs text-[var(--foreground)]/70 leading-relaxed mb-4">
                  {step.desc}
                </p>
              </div>
              <div className="pt-3 border-t border-[var(--border-subtle,#1e293b)] text-[10px] font-mono text-[var(--foreground)]/60">
                {step.tech}
              </div>
            </div>
          ))}
        </div>
      </section>

      {/* Canonical Project Roadmap Section */}
      <section id="roadmap" className="relative z-10 py-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto border-t border-[var(--border-subtle,#1e293b)]">
        <div className="text-center mb-16">
          <div className="inline-flex items-center gap-2 px-3 py-1 rounded-full bg-emerald-500/10 border border-emerald-500/30 text-emerald-400 text-xs font-mono mb-3">
            <Layers className="w-3.5 h-3.5" />
            <span>{t("roadmap.tag")}</span>
          </div>
          <h2 className="text-3xl sm:text-4xl font-bold text-[var(--foreground)] mb-4">
            {t("roadmap.title")}
          </h2>
          <p className="text-[var(--foreground)]/70 text-sm max-w-2xl mx-auto">
            {t("roadmap.subtitle")}
          </p>
        </div>

        <div className="grid grid-cols-1 md:grid-cols-3 gap-6">
          {CANONICAL_ROADMAP.map((milestone) => {
            const isCompleted = milestone.statusType === "completed";
            const isActive = milestone.statusType === "active";
            return (
              <div
                key={milestone.phase}
                className={`p-6 rounded-2xl bg-[var(--surface-card,#131b2e)]/70 border ${
                  isActive
                    ? "border-emerald-500/50 shadow-[0_0_30px_rgba(16,185,129,0.15)] ring-1 ring-emerald-500/30"
                    : "border-[var(--border-subtle,#1e293b)]"
                } flex flex-col justify-between`}
              >
                <div>
                  <div className="flex items-center justify-between mb-4">
                    <span className="text-xs font-mono font-bold text-emerald-400">
                      FASE {milestone.phase} · {milestone.version}
                    </span>
                    <span
                      className={`text-[10px] font-mono font-bold px-2 py-0.5 rounded ${
                        isCompleted
                          ? "bg-emerald-500/10 text-emerald-400 border border-emerald-500/30"
                          : isActive
                          ? "bg-cyan-500/10 text-cyan-400 border border-cyan-500/30 animate-pulse"
                          : "bg-indigo-500/10 text-indigo-400 border border-indigo-500/30"
                      }`}
                    >
                      {t(milestone.statusKey)}
                    </span>
                  </div>

                  <h3 className="text-xl font-bold text-[var(--foreground)] mb-2">
                    {t(milestone.titleKey)}
                  </h3>
                  <p className="text-xs text-[var(--foreground)]/70 leading-relaxed mb-6">
                    {t(milestone.descKey)}
                  </p>

                  <div className="space-y-2 mb-6">
                    {milestone.highlights.map((h, i) => (
                      <div key={i} className="flex items-start gap-2 text-xs text-[var(--foreground)]/80">
                        <CheckCircle2
                          className={`w-4 h-4 shrink-0 mt-0.5 ${
                            isCompleted || isActive ? "text-emerald-400" : "text-[var(--foreground)]/40"
                          }`}
                        />
                        <span>{h}</span>
                      </div>
                    ))}
                  </div>
                </div>

                <div className="pt-4 border-t border-[var(--border-subtle,#1e293b)] flex items-center justify-between text-[11px] font-mono text-[var(--foreground)]/60">
                  <span>Métrica clave:</span>
                  <span className="text-emerald-400 font-bold">{milestone.metrics}</span>
                </div>
              </div>
            );
          })}
        </div>
      </section>

      {/* Feature Maturity Matrix Section */}
      <section id="features" className="relative z-10 py-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto border-t border-[var(--border-subtle,#1e293b)]">
        <div className="text-center mb-12">
          <div className="inline-flex items-center gap-2 px-3 py-1 rounded-full bg-indigo-500/10 border border-indigo-500/30 text-indigo-400 text-xs font-mono mb-3">
            <CheckCircle2 className="w-3.5 h-3.5" />
            <span>{t("features.tag")}</span>
          </div>
          <h2 className="text-3xl sm:text-4xl font-bold text-[var(--foreground)] mb-4">
            {t("features.title")}
          </h2>
          <p className="text-[var(--foreground)]/70 text-sm max-w-2xl mx-auto mb-8">
            {t("features.subtitle")}
          </p>

          {/* Stats Bar */}
          <div className="grid grid-cols-2 sm:grid-cols-4 gap-4 max-w-3xl mx-auto mb-10">
            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="text-2xl font-bold font-mono text-emerald-400">129</div>
              <div className="text-xs text-[var(--foreground)]/70 mt-1 font-mono">
                {t("features.statTotal")}
              </div>
            </div>
            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="text-2xl font-bold font-mono text-cyan-400">121</div>
              <div className="text-xs text-[var(--foreground)]/70 mt-1 font-mono">
                V1 Supported Core
              </div>
            </div>
            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="text-2xl font-bold font-mono text-emerald-400">100%</div>
              <div className="text-xs text-[var(--foreground)]/70 mt-1 font-mono">
                {t("features.statVerified")}
              </div>
            </div>
            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="text-2xl font-bold font-mono text-emerald-400">0</div>
              <div className="text-xs text-[var(--foreground)]/70 mt-1 font-mono">
                {t("features.statRegressions")}
              </div>
            </div>
          </div>

          {/* Filter Pills */}
          <div className="flex flex-wrap items-center justify-center gap-2 mb-8 font-mono text-xs">
            {[
              { id: "all", label: "Todos los Features" },
              { id: "v1_core", label: "V1 Supported Core (Default)" },
              { id: "experimental_opt_in", label: "Experimental Opt-In" },
              { id: "core", label: "Storage & Core" },
              { id: "code-graph", label: "CodeGraph AST" },
              { id: "security", label: "Seguridad & Cripto" },
            ].map((f) => (
              <button
                key={f.id}
                type="button"
                onClick={() => setActiveFeatureFilter(f.id)}
                className={`px-3 py-1.5 rounded-lg transition-all ${
                  activeFeatureFilter === f.id
                    ? "bg-emerald-500 text-black font-bold shadow-[0_0_15px_rgba(16,185,129,0.3)]"
                    : "bg-[var(--surface-card,#131b2e)] text-[var(--foreground)]/70 hover:text-[var(--foreground)] border border-[var(--border-subtle,#1e293b)]"
                }`}
              >
                {f.label}
              </button>
            ))}
          </div>
        </div>

        {/* Features Grid */}
        <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
          {filteredFeatures.map((feat) => {
            const isCore = feat.tier === "v1_core";
            return (
              <div
                key={feat.id}
                className="p-5 rounded-xl bg-[var(--surface-card,#131b2e)]/80 border border-[var(--border-subtle,#1e293b)] hover:border-emerald-500/30 transition-all flex flex-col justify-between"
              >
                <div>
                  <div className="flex items-center justify-between mb-2">
                    <span
                      className={`text-[9px] font-mono px-2 py-0.5 rounded uppercase font-bold ${
                        isCore
                          ? "bg-emerald-500/10 text-emerald-400 border border-emerald-500/30"
                          : "bg-indigo-500/10 text-indigo-400 border border-indigo-500/30"
                      }`}
                    >
                      {isCore ? "V1 Core" : "Experimental"}
                    </span>
                    <span className="text-[10px] font-mono text-emerald-400 flex items-center gap-1">
                      <CheckCircle2 className="w-3 h-3" />
                      <span>{feat.progressPct}%</span>
                    </span>
                  </div>

                  <h3 className="text-base font-bold text-[var(--foreground)] mb-1">
                    {feat.name}
                  </h3>
                  <div className="text-[10px] font-mono text-[var(--foreground)]/50 mb-2">
                    {feat.id}
                  </div>
                  <p className="text-xs text-[var(--foreground)]/70 leading-relaxed mb-4">
                    {feat.description}
                  </p>
                </div>

                <div className="pt-3 border-t border-[var(--border-subtle,#1e293b)]">
                  <div className="w-full bg-white/5 rounded-full h-1.5 mb-2 overflow-hidden">
                    <div
                      className={`h-full rounded-full ${
                        isCore ? "bg-emerald-500" : "bg-indigo-500"
                      }`}
                      style={{ width: `${feat.progressPct}%` }}
                    />
                  </div>
                  <div className="text-[10px] font-mono text-[var(--foreground)]/60 truncate" title={feat.testEvidence}>
                    {feat.testEvidence}
                  </div>
                </div>
              </div>
            );
          })}
        </div>
      </section>

      {/* Tool Suite & Protocols Section */}
      <section id="tools" className="relative z-10 py-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto border-t border-[var(--border-subtle,#1e293b)]">
        <div className="text-center mb-12">
          <div className="inline-flex items-center gap-2 px-3 py-1 rounded-full bg-cyan-500/10 border border-cyan-500/30 text-cyan-400 text-xs font-mono mb-3">
            <Cpu className="w-3.5 h-3.5" />
            <span>{t("tools.tag")}</span>
          </div>
          <h2 className="text-3xl sm:text-4xl font-bold text-[var(--foreground)] mb-4">
            {t("tools.title")}
          </h2>
          <p className="text-[var(--foreground)]/70 text-sm max-w-2xl mx-auto mb-8">
            {t("tools.subtitle")}
          </p>

          {/* Tool Suite Tabs */}
          <div className="flex gap-2 p-1.5 bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)] rounded-xl w-fit mx-auto font-mono text-xs mb-8">
            <button
              type="button"
              onClick={() => setActiveToolTab("mcp")}
              className={`px-4 py-2 rounded-lg transition-all ${
                activeToolTab === "mcp"
                  ? "bg-emerald-500 text-black font-bold shadow-[0_0_15px_rgba(16,185,129,0.3)]"
                  : "text-[var(--foreground)]/70 hover:text-[var(--foreground)]"
              }`}
            >
              {t("tools.tabMcp")}
            </button>
            <button
              type="button"
              onClick={() => setActiveToolTab("cli")}
              className={`px-4 py-2 rounded-lg transition-all ${
                activeToolTab === "cli"
                  ? "bg-cyan-500 text-black font-bold shadow-[0_0_15px_rgba(6,182,212,0.3)]"
                  : "text-[var(--foreground)]/70 hover:text-[var(--foreground)]"
              }`}
            >
              {t("tools.tabCli")}
            </button>
            <button
              type="button"
              onClick={() => setActiveToolTab("rest")}
              className={`px-4 py-2 rounded-lg transition-all ${
                activeToolTab === "rest"
                  ? "bg-indigo-500 text-white font-bold shadow-[0_0_15px_rgba(99,102,241,0.3)]"
                  : "text-[var(--foreground)]/70 hover:text-[var(--foreground)]"
              }`}
            >
              {t("tools.tabRest")}
            </button>
          </div>
        </div>

        {/* Tab Content: MCP */}
        {activeToolTab === "mcp" && (
          <div className="space-y-6">
            <div className="text-center text-xs text-[var(--foreground)]/70 max-w-xl mx-auto">
              {t("tools.mcpDesc")}
            </div>

            {/* MCP Category Filter */}
            <div className="flex flex-wrap justify-center gap-2 font-mono text-xs">
              {[
                { id: "all", label: "Todas las Tools" },
                { id: "memory", label: "Memoria & Vectores" },
                { id: "codegraph", label: "CodeGraph AST" },
                { id: "context", label: "Contexto & Skills" },
                { id: "security", label: "Seguridad & Secretos" },
                { id: "wiki", label: "Wiki & Grafo" },
                { id: "pageindex", label: "PageIndex Trees" },
              ].map((c) => (
                <button
                  key={c.id}
                  type="button"
                  onClick={() => setActiveToolCategory(c.id)}
                  className={`px-3 py-1 rounded-md transition-all ${
                    activeToolCategory === c.id
                      ? "bg-emerald-500/20 text-emerald-400 border border-emerald-500/40 font-bold"
                      : "bg-[var(--surface-card,#131b2e)] text-[var(--foreground)]/60 border border-transparent hover:border-[var(--border-subtle,#1e293b)]"
                  }`}
                >
                  {c.label}
                </button>
              ))}
            </div>

            <div className="grid grid-cols-1 md:grid-cols-2 lg:grid-cols-3 gap-4">
              {filteredTools.map((tool) => (
                <div
                  key={tool.name}
                  className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)] hover:border-emerald-500/40 transition-all font-mono"
                >
                  <div className="flex items-center justify-between mb-2">
                    <span className="text-emerald-400 font-bold text-xs">
                      {tool.name}
                    </span>
                    <div className="flex gap-1">
                      {tool.transports.map((tr) => (
                        <span
                          key={tr}
                          className="text-[9px] px-1.5 py-0.2 rounded bg-white/5 border border-white/10 text-[var(--foreground)]/60"
                        >
                          {tr}
                        </span>
                      ))}
                    </div>
                  </div>
                  <p className="text-xs font-sans text-[var(--foreground)]/70 mb-3">
                    {tool.description}
                  </p>
                  <div className="p-2 rounded bg-[var(--surface)] border border-[var(--border-subtle)] text-[10px] text-emerald-700 dark:text-emerald-300 truncate font-mono">
                    {tool.params}
                  </div>
                </div>
              ))}
            </div>
          </div>
        )}

        {/* Tab Content: CLI */}
        {activeToolTab === "cli" && (
          <div className="max-w-4xl mx-auto space-y-6">
            <div className="text-center text-xs text-[var(--foreground)]/70">
              {t("tools.cliDesc")}
            </div>

            <div className="p-6 rounded-2xl bg-slate-900 dark:bg-black/70 border border-[var(--border-subtle,#1e293b)] font-mono text-xs space-y-4">
              <div>
                <div className="text-slate-400 mb-1"># Búsqueda semántica de memorias</div>
                <div className="text-emerald-400 p-2.5 rounded bg-white/5 select-all">
                  xavier memory search --query "arquitectura de base de datos" --limit 5
                </div>
              </div>
              <div>
                <div className="text-slate-400 mb-1"># Exploración de árbol AST y blast-radius</div>
                <div className="text-emerald-400 p-2.5 rounded bg-white/5 select-all">
                  xavier codegraph explore --symbol "UserAuth" --depth 2
                </div>
              </div>
              <div>
                <div className="text-slate-400 mb-1"># Ejecución proxy RTK (ahorro de 60-90% de tokens en LLM)</div>
                <div className="text-emerald-400 p-2.5 rounded bg-white/5 select-all">
                  xavier rtk-execution cargo test --package xavier-core
                </div>
              </div>
              <div>
                <div className="text-slate-400 mb-1"># Estado de salud y engines activos</div>
                <div className="text-emerald-400 p-2.5 rounded bg-white/5 select-all">
                  xavier health --format json
                </div>
              </div>
            </div>
          </div>
        )}

        {/* Tab Content: REST API */}
        {activeToolTab === "rest" && (
          <div className="max-w-4xl mx-auto space-y-6">
            <div className="text-center text-xs text-[var(--foreground)]/70">
              {t("tools.restDesc")}
            </div>

            <div
              tabIndex={0}
              role="region"
              aria-label="REST API Endpoints"
              className="overflow-x-auto rounded-xl border border-[var(--border-subtle,#1e293b)] focus-visible:outline-2 focus-visible:outline-[var(--border-focus)]"
            >
              <table className="w-full text-left font-mono text-xs">
                <thead className="bg-[var(--surface-card,#131b2e)] border-b border-[var(--border-subtle,#1e293b)] text-[var(--foreground)]/80">
                  <tr>
                    <th scope="col" className="p-3">Método</th>
                    <th scope="col" className="p-3">Endpoint (:8006)</th>
                    <th scope="col" className="p-3">Latencia</th>
                    <th scope="col" className="p-3">Descripción</th>
                  </tr>
                </thead>
                <tbody className="divide-y divide-[var(--border-subtle,#1e293b)] bg-[var(--surface)]">
                  <tr>
                    <td className="p-3 font-bold text-emerald-700 dark:text-emerald-400">POST</td>
                    <td className="p-3 text-[var(--foreground)]">/v1/memories/search</td>
                    <td className="p-3 text-cyan-700 dark:text-cyan-400">&lt; 1ms</td>
                    <td className="p-3 font-sans text-[var(--foreground)]/80">
                      Búsqueda de similaridad coseno vectorial + BM25.
                    </td>
                  </tr>
                  <tr>
                    <td className="p-3 font-bold text-cyan-700 dark:text-cyan-400">GET</td>
                    <td className="p-3 text-[var(--foreground)]">/v1/sys/health</td>
                    <td className="p-3 text-cyan-700 dark:text-cyan-400">&lt; 0.5ms</td>
                    <td className="p-3 font-sans text-[var(--foreground)]/80">
                      Chequeo de estado de SQLite, sqlite-vec y uptime de daemon.
                    </td>
                  </tr>
                  <tr>
                    <td className="p-3 font-bold text-emerald-700 dark:text-emerald-400">POST</td>
                    <td className="p-3 text-[var(--foreground)]">/v1/context/search</td>
                    <td className="p-3 text-cyan-700 dark:text-cyan-400">&lt; 2ms</td>
                    <td className="p-3 font-sans text-[var(--foreground)]/80">
                      Inyección contextual multi-capa para agentes CLI.
                    </td>
                  </tr>
                  <tr>
                    <td className="p-3 font-bold text-emerald-700 dark:text-emerald-400">POST</td>
                    <td className="p-3 text-[var(--foreground)]">/v1/graph/query</td>
                    <td className="p-3 text-cyan-700 dark:text-cyan-400">&lt; 1.5ms</td>
                    <td className="p-3 font-sans text-[var(--foreground)]/80">
                      Consulta de relaciones semánticas y jerarquías AST.
                    </td>
                  </tr>
                </tbody>
              </table>
            </div>
          </div>
        )}
      </section>

      {/* Privacy Protocols Section */}
      <section id="privacy" className="relative z-10 py-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto border-t border-[var(--border-subtle,#1e293b)]">
        <div className="grid grid-cols-1 lg:grid-cols-12 gap-8 items-center">
          <div className="lg:col-span-6 space-y-6">
            <div className="inline-flex items-center gap-2 px-3 py-1 rounded-full bg-indigo-500/10 border border-indigo-500/30 text-indigo-400 text-xs font-mono">
              <Shield className="w-3.5 h-3.5" />
              <span>{t("privacy.tag")}</span>
            </div>
            <h2 className="text-3xl sm:text-4xl font-bold text-[var(--foreground)]">
              {t("privacy.title")}
            </h2>
            <p className="text-[var(--foreground)]/70 text-sm leading-relaxed">
              {t("privacy.desc")}
            </p>

            <div className="flex gap-2 p-1.5 bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)] rounded-xl w-fit font-mono text-xs">
              <button
                type="button"
                onClick={() => setActivePrivacy("p4")}
                className={`px-4 py-2 rounded-lg transition-all ${
                  activePrivacy === "p4"
                    ? "bg-emerald-500 text-black font-bold shadow-[0_0_15px_rgba(16,185,129,0.3)]"
                    : "text-[var(--foreground)]/70 hover:text-[var(--foreground)]"
                }`}
              >
                {t("privacy.p4Btn")}
              </button>
              <button
                type="button"
                onClick={() => setActivePrivacy("p3")}
                className={`px-4 py-2 rounded-lg transition-all ${
                  activePrivacy === "p3"
                    ? "bg-indigo-500 text-white font-bold shadow-[0_0_15px_rgba(99,102,241,0.3)]"
                    : "text-[var(--foreground)]/70 hover:text-[var(--foreground)]"
                }`}
              >
                {t("privacy.p3Btn")}
              </button>
            </div>

            <div className="p-5 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)] space-y-3 font-mono text-xs">
              {activePrivacy === "p4" ? (
                <>
                  <div className="flex items-center justify-between text-emerald-400 font-bold">
                    <span>{t("privacy.p4Title")}</span>
                    <Lock className="w-4 h-4" />
                  </div>
                  <p className="text-[var(--foreground)]/70 text-[11px] font-sans">
                    {t("privacy.p4Desc")}
                  </p>
                </>
              ) : (
                <>
                  <div className="flex items-center justify-between text-indigo-400 font-bold">
                    <span>{t("privacy.p3Title")}</span>
                    <Shield className="w-4 h-4" />
                  </div>
                  <p className="text-[var(--foreground)]/70 text-[11px] font-sans">
                    {t("privacy.p3Desc")}
                  </p>
                </>
              )}
            </div>
          </div>

          <div className="lg:col-span-6 space-y-4">
            <h3 className="text-xs font-mono uppercase tracking-wider text-[var(--foreground)]/70 flex items-center gap-2">
              <Lock className="w-4 h-4 text-cyan-400" />
              <span>Garantías Criptográficas de Privacidad</span>
            </h3>

            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="flex items-center justify-between mb-1.5">
                <span className="font-mono font-bold text-sm text-[var(--foreground)]">Identidad Soberana Ed25519</span>
                <span className="text-[10px] font-mono px-2 py-0.5 rounded bg-emerald-500/10 text-emerald-400 border border-emerald-500/20">
                  BIP39 24-Words
                </span>
              </div>
              <p className="text-xs text-[var(--foreground)]/70 leading-relaxed font-sans">
                Firma criptográfica determinista sin cuentas externas. Cada nodo genera su identidad localmente sin depender de ningún proveedor centralizado.
              </p>
            </div>

            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="flex items-center justify-between mb-1.5">
                <span className="font-mono font-bold text-sm text-[var(--foreground)]">Perturbación Laplaciana Diferencial</span>
                <span className="text-[10px] font-mono px-2 py-0.5 rounded bg-cyan-500/10 text-cyan-400 border border-cyan-500/20">
                  P3 Sanitizer
                </span>
              </div>
              <p className="text-xs text-[var(--foreground)]/70 leading-relaxed font-sans">
                Scrubbing automático con ruido matemático sobre PII, tokens, rutas y credenciales antes de cualquier sincronización o exportación.
              </p>
            </div>

            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="flex items-center justify-between mb-1.5">
                <span className="font-mono font-bold text-sm text-[var(--foreground)]">Cero Telemetría Saliente (Air-Gapped)</span>
                <span className="text-[10px] font-mono px-2 py-0.5 rounded bg-emerald-500/10 text-emerald-400 border border-emerald-500/20">
                  P4 100% On-Device
                </span>
              </div>
              <p className="text-xs text-[var(--foreground)]/70 leading-relaxed font-sans">
                El daemon se enlaza estrictamente a loopback (127.0.0.1:8006). Cero llamadas a APIs de analíticas, cero rastreadores y cero llamadas no solicitadas.
              </p>
            </div>

            <div className="p-4 rounded-xl bg-[var(--surface-card,#131b2e)] border border-[var(--border-subtle,#1e293b)]">
              <div className="flex items-center justify-between mb-1.5">
                <span className="font-mono font-bold text-sm text-[var(--foreground)]">Cifrado Local en Reposo</span>
                <span className="text-[10px] font-mono px-2 py-0.5 rounded bg-indigo-500/10 text-indigo-400 border border-indigo-500/20">
                  AES-256 / ChaCha20
                </span>
              </div>
              <p className="text-xs text-[var(--foreground)]/70 leading-relaxed font-sans">
                Base de datos vectorial y grafo de creencias sellados criptográficamente. Desbloqueo mediante credenciales en memoria local.
              </p>
            </div>
          </div>
        </div>
      </section>

      {/* Cloud & Mesh Section */}
      <section className="relative z-10 py-20 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto border-t border-[var(--border-subtle,#1e293b)] text-center">
        <div className="max-w-3xl mx-auto p-10 rounded-3xl bg-gradient-to-b from-emerald-500/10 to-[var(--surface,#0b0f19)]/90 border border-emerald-500/30 backdrop-blur-xl relative overflow-hidden">
          <div className="absolute top-0 right-0 p-8 opacity-10 pointer-events-none">
            <Database className="w-48 h-48 text-emerald-400" />
          </div>

          <h2 className="text-2xl sm:text-3xl font-bold text-[var(--foreground)] mb-4">
            ¿Listo para orquestar tu nodo en la nube?
          </h2>
          <p className="text-sm text-[var(--foreground)]/80 mb-8 max-w-xl mx-auto">
            Inicia sesión en Xavier Cloud (<code className="text-emerald-700 dark:text-emerald-300">{XAVIER_CLOUD_HOSTNAME}</code>)
            para sincronizar chunks cifrados vía Shamir 2-de-3 y monitorear la salud de tus agentes.
          </p>

          <div className="flex flex-col sm:flex-row items-center justify-center gap-4">
            <a
              href={CLOUD_URL}
              className="w-full sm:w-auto inline-flex items-center justify-center gap-2 px-8 py-3.5 rounded-xl bg-emerald-500 hover:bg-emerald-400 text-black text-sm font-mono font-bold transition-all shadow-[0_0_30px_rgba(16,185,129,0.5)]"
            >
              <span>Abrir Xavier Cloud</span>
              <ArrowRight className="w-4 h-4" />
            </a>
            <a
              href="https://swal.network"
              className="w-full sm:w-auto inline-flex items-center justify-center gap-2 px-6 py-3.5 rounded-xl bg-[var(--surface-card,#131b2e)] hover:bg-[var(--surface-card)]/80 border border-[var(--border-subtle,#1e293b)] text-[var(--foreground)]/80 text-sm font-mono transition-all"
            >
              <span>Conocer la Red SWAL</span>
              <ExternalLink className="w-4 h-4" />
            </a>
          </div>
        </div>
      </section>

      {/* Footer */}
      <footer className="relative z-10 border-t border-[var(--border-subtle,#1e293b)] py-8 px-4 sm:px-6 lg:px-8 max-w-7xl mx-auto flex flex-col sm:flex-row items-center justify-between gap-4 text-xs font-mono text-[var(--foreground)]/60">
        <div>
          {t("footer.rights")}
        </div>
        <div className="flex items-center gap-6">
          <a href={CLOUD_URL} className="hover:text-emerald-400 transition-colors">
            Xavier Cloud
          </a>
          <a href="https://swal.network" className="hover:text-cyan-400 transition-colors">
            swal.network
          </a>
          <a href={XAVIER_GITHUB_URL} className="hover:text-[var(--foreground)] dark:hover:text-white transition-colors">
            GitHub
          </a>
        </div>
      </footer>
    </div>
  );
}
