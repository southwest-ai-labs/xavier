import type React from "react";
import { useState } from "react";
import { isP3GateReady } from "./p3Report.js";
import {
  type BenchmarkDeltaView,
  type ColabLaunchResult,
  type GpuTierProfile,
  type P3AuditSummary,
  REQUIRED_DRIVE_OAUTH_SCOPE,
  type StudioJobDraft,
  type TrainingTarget,
} from "./types.js";

/**
 * An honest, machine-readable statement that a step cannot run in this node/build.
 * The page renders it verbatim instead of simulating the step.
 */
export interface StudioLimitation {
  readonly code: "bundle_upload" | "artifact_import" | "model_promotion" | string;
  readonly title: string;
  readonly detail: string;
}

export type DriveOAuthStatus =
  | "not_configured"
  | "configured"
  | "connecting"
  | "connected"
  | "unavailable"
  | "error";

export interface DriveOAuthPanelState {
  readonly status: DriveOAuthStatus;
  /** Plain-language explanation shown to the operator (never a placeholder success). */
  readonly detail: string;
  readonly onConnect?: () => void;
}

export interface TrainingStudioProps {
  readonly availableNamespaces: readonly string[];
  readonly onRunP3Audit: (namespace: string) => Promise<P3AuditSummary>;
  /** Absent when this node exposes no secure channel to prepare/upload the bundle. */
  readonly onLaunchColab?: (
    draft: StudioJobDraft,
    audit: P3AuditSummary,
  ) => Promise<ColabLaunchResult>;
  /** Absent when there is no verified artifact import/benchmark channel. */
  readonly onImportAndBenchmark?: (runId: string) => Promise<BenchmarkDeltaView>;
  readonly onPromoteModel?: (runId: string) => Promise<void>;
  readonly limitations?: readonly StudioLimitation[];
  readonly driveOAuth?: DriveOAuthPanelState;
}

const DEFAULT_MODELS: Record<TrainingTarget, string> = {
  slm_lora_gguf: "Qwen/Qwen2.5-Coder-1.5B-Instruct",
  custom_embedding_onnx: "google/embeddinggemma",
};

const DRIVE_STATUS_LABEL: Record<DriveOAuthStatus, string> = {
  not_configured: "NO CONFIGURADO",
  configured: "LISTO PARA CONECTAR",
  connecting: "CONECTANDO…",
  connected: "CONECTADO (drive.file)",
  unavailable: "NO DISPONIBLE",
  error: "ERROR",
};

function findLimitation(
  limitations: readonly StudioLimitation[] | undefined,
  code: string,
): StudioLimitation | undefined {
  return limitations?.find((item) => item.code === code);
}

export const TrainingStudioPage: React.FC<TrainingStudioProps> = ({
  availableNamespaces,
  onRunP3Audit,
  onLaunchColab,
  onImportAndBenchmark,
  onPromoteModel,
  limitations,
  driveOAuth,
}) => {
  const [namespace, setNamespace] = useState(
    availableNamespaces[0] ?? "app/xavier/default",
  );
  const [target, setTarget] = useState<TrainingTarget>("custom_embedding_onnx");
  const [baseModel, setBaseModel] = useState(DEFAULT_MODELS.custom_embedding_onnx);
  const [expertName, setExpertName] = useState("swal_custom_embed_768");
  const [gpuProfile, setGpuProfile] = useState<GpuTierProfile>("auto_detect");
  const [epochs, setEpochs] = useState(3);

  const [audit, setAudit] = useState<P3AuditSummary | null>(null);
  const [launch, setLaunch] = useState<ColabLaunchResult | null>(null);
  const [delta, setDelta] = useState<BenchmarkDeltaView | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  const bundleLimitation = findLimitation(limitations, "bundle_upload");
  const importLimitation = findLimitation(limitations, "artifact_import");
  const promoteLimitation = findLimitation(limitations, "model_promotion");

  const canLaunch = Boolean(onLaunchColab) && bundleLimitation === undefined;
  const canImport = Boolean(onImportAndBenchmark) && importLimitation === undefined;
  const canPromote = Boolean(onPromoteModel) && promoteLimitation === undefined;

  const handleTargetChange = (next: TrainingTarget) => {
    setTarget(next);
    setBaseModel(DEFAULT_MODELS[next]);
    setExpertName(next === "slm_lora_gguf" ? "swal_slm_expert" : "swal_custom_embed_768");
  };

  const handleAudit = async () => {
    setBusy(true);
    setError(null);
    try {
      const report = await onRunP3Audit(namespace);
      setAudit(report);
      setLaunch(null);
      setDelta(null);
    } catch (e) {
      setAudit(null);
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleOneClickLaunch = async () => {
    if (!onLaunchColab) {
      setError(
        bundleLimitation?.detail ??
          "Este nodo no expone un canal seguro para preparar el bundle de entrenamiento.",
      );
      return;
    }
    if (!isP3GateReady(audit)) {
      setError(
        "Debes aprobar el Gate de Privacidad P3 (0 secretos) antes de abrir Google Colab.",
      );
      return;
    }
    const readyAudit = audit as P3AuditSummary;
    setBusy(true);
    setError(null);
    try {
      const runId = `run-${new Date().toISOString().replace(/[^0-9]/g, "").slice(0, 14)}`;
      const res = await onLaunchColab(
        {
          runId,
          namespace,
          target,
          baseModel,
          expertName,
          gpuProfile,
          epochs,
          learningRate: target === "slm_lora_gguf" ? 2e-4 : 2e-5,
          loraRank: 16,
          embeddingDim: 768,
        },
        readyAudit,
      );
      setLaunch(res);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handleBenchmark = async () => {
    if (!launch) return;
    if (!onImportAndBenchmark) {
      setError(
        importLimitation?.detail ??
          "Este nodo no expone un canal verificado de re-importación de artefactos.",
      );
      return;
    }
    setBusy(true);
    setError(null);
    try {
      const report = await onImportAndBenchmark(launch.runId);
      setDelta(report);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const handlePromote = async () => {
    if (!launch) return;
    if (!onPromoteModel) {
      setError(
        promoteLimitation?.detail ??
          "Este nodo no permite activar modelos desde el panel.",
      );
      return;
    }
    setBusy(true);
    setError(null);
    try {
      await onPromoteModel(launch.runId);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const p3Ready = isP3GateReady(audit);

  return (
    <section className="max-w-4xl mx-auto p-6 space-y-6 text-slate-100">
      <header className="border-b border-slate-800 pb-4">
        <h1 className="text-2xl font-bold tracking-tight">
          Xavier Training Studio — 1-Click Colab GPU
        </h1>
        <p className="text-sm text-slate-400 mt-1">
          Usa las GPUs (T4 / L4 / A100) de tu propia suscripcion Google AI Pro o Ultra
          mediante OAuth minimo{" "}
          <code className="text-emerald-400">{REQUIRED_DRIVE_OAUTH_SCOPE}</code>. La GPU depende de la disponibilidad de Colab. Inicia el entrenamiento manualmente.
        </p>
      </header>

      {error && (
        <div
          role="alert"
          className="rounded-lg border border-red-700 bg-red-950/60 p-3 text-sm text-red-200"
        >
          {error}
        </div>
      )}

      {/* Estado real de los canales de datos de este nodo */}
      {limitations && limitations.length > 0 && (
        <div
          data-testid="studio-limitations"
          className="rounded-xl border border-amber-700/60 bg-amber-950/40 p-4 space-y-2"
        >
          <h2 className="font-semibold text-amber-200 text-sm">
            Canales no disponibles en este nodo
          </h2>
          <ul className="space-y-2 text-xs text-amber-100/80">
            {limitations.map((item) => (
              <li key={item.code}>
                <span className="font-semibold text-amber-200">{item.title}: </span>
                <span>{item.detail}</span>
              </li>
            ))}
          </ul>
          <p className="text-[11px] text-amber-200/60 border-t border-amber-800/40 pt-2">
            Revisa el contenido y confirma la subida antes de enviar datos a Drive.
          </p>
        </div>
      )}

      {/* Paso 1: Namespace + Auditoria P3 Visual */}
      <div className="rounded-xl border border-slate-800 bg-slate-900/70 p-4 space-y-3">
        <div className="flex items-center justify-between gap-4 flex-wrap">
          <div>
            <h2 className="font-semibold">
              1. Gate de Privacidad P3 (Cero Secretos / Cero PII)
            </h2>
            <p className="text-xs text-slate-400">
              Reporte generado por el nodo (
              <code className="text-slate-300">POST /v1/studio/audit-p3</code> →{" "}
              <code className="text-slate-300">privacy_p3.rs</code>): excluye registros{" "}
              <code>secret</code>, consentimientos revocados y redacta rutas/correos antes de
              salir de tu equipo.
            </p>
          </div>
          <div className="flex items-center gap-2">
            <select
              aria-label="Namespace de Xavier"
              value={namespace}
              disabled={busy} onChange={(e) => { setNamespace(e.target.value); setAudit(null); setLaunch(null); setDelta(null); }}
              className="rounded-md bg-slate-950 border border-slate-700 px-3 py-1.5 text-sm"
            >
              {availableNamespaces.map((ns) => (
                <option key={ns} value={ns}>
                  {ns}
                </option>
              ))}
            </select>
            <button
              type="button"
              disabled={busy}
              onClick={handleAudit}
              className="rounded-md bg-emerald-600 hover:bg-emerald-500 px-3 py-1.5 text-sm font-medium text-white disabled:opacity-50"
            >
              Auditar Dataset P3
            </button>
          </div>
        </div>

        {audit && (
          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 pt-2 text-xs">
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">Incluidos P3</div>
              <div className="text-lg font-bold text-emerald-400">
                {audit.included_records}
              </div>
            </div>
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">Secretos bloqueados</div>
              <div className="text-lg font-bold text-amber-400">
                {audit.excluded_records_secret_scope + audit.excluded_records_secret_leak}
              </div>
            </div>
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">Redacciones PII/Rutas</div>
              <div className="text-lg font-bold text-sky-400">{audit.total_redactions}</div>
            </div>
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">Estado Gate</div>
              <div
                className={`text-lg font-bold ${p3Ready ? "text-emerald-400" : "text-red-400"}`}
              >
                {p3Ready ? "APROBADO (0 fugas)" : "BLOQUEADO"}
              </div>
            </div>
          </div>
        )}
      </div>

      {/* Paso 2: Configuracion de Entrenamiento & Auto-GPU */}
      <div className="rounded-xl border border-slate-800 bg-slate-900/70 p-4 space-y-4">
        <h2 className="font-semibold">2. Pipeline y Perfil GPU (Google AI Pro / Ultra)</h2>
        <div className="grid sm:grid-cols-2 gap-3">
          <button
            type="button"
            onClick={() => handleTargetChange("custom_embedding_onnx")}
            className={`text-left rounded-lg border p-3 ${
              target === "custom_embedding_onnx"
                ? "border-emerald-500 bg-emerald-950/30"
                : "border-slate-800 bg-slate-950"
            }`}
          >
            <div className="font-medium">Embeddings Personalizados (.onnx 768d)</div>
            <div className="text-xs text-slate-400 mt-1">
              Fine-tuning contrastivo compatible con ADR-042 para disparar Recall@5 en tu
              dominio.
            </div>
          </button>
          <button
            type="button"
            onClick={() => handleTargetChange("slm_lora_gguf")}
            className={`text-left rounded-lg border p-3 ${
              target === "slm_lora_gguf"
                ? "border-emerald-500 bg-emerald-950/30"
                : "border-slate-800 bg-slate-950"
            }`}
          >
            <div className="font-medium">Micro-Experto SLM (LoRA -&gt; .gguf Q4_K_M)</div>
            <div className="text-xs text-slate-400 mt-1">
              Modelo pequeno especializado (0.5B–3B) acoplado al contexto determinista de
              Xavier.
            </div>
          </button>
        </div>

        <div className="grid sm:grid-cols-3 gap-3 text-sm">
          <label className="space-y-1">
            <span className="text-xs text-slate-400">Modelo base</span>
            <input
              value={baseModel}
              onChange={(e) => setBaseModel(e.target.value)}
              className="w-full rounded-md bg-slate-950 border border-slate-700 px-3 py-1.5"
            />
          </label>
          <label className="space-y-1">
            <span className="text-xs text-slate-400">Nombre del artefacto</span>
            <input
              value={expertName}
              onChange={(e) => setExpertName(e.target.value)}
              className="w-full rounded-md bg-slate-950 border border-slate-700 px-3 py-1.5"
            />
          </label>
          <label className="space-y-1">
            <span className="text-xs text-slate-400">Perfil GPU / Epocas</span>
            <div className="flex gap-2">
              <select
                value={gpuProfile}
                onChange={(e) => setGpuProfile(e.target.value as GpuTierProfile)}
                className="flex-1 rounded-md bg-slate-950 border border-slate-700 px-2 py-1.5"
              >
                <option value="auto_detect">Auto (T4 / L4 / A100)</option>
                <option value="t4">T4 (16 GB)</option>
                <option value="l4">L4 (24 GB)</option>
                <option value="a100">A100 (40/80 GB)</option>
              </select>
              <input
                type="number"
                min={1}
                max={20}
                value={epochs}
                onChange={(e) => setEpochs(Number(e.target.value))}
                className="w-16 rounded-md bg-slate-950 border border-slate-700 px-2 py-1.5"
              />
            </div>
          </label>
        </div>

        {driveOAuth && (
          <div
            data-testid="studio-drive-oauth"
            className="rounded-lg border border-slate-800 bg-slate-950 p-3 text-xs space-y-2"
          >
            <div className="flex items-center justify-between gap-3 flex-wrap">
              <div>
                <span className="text-slate-400">Google Drive OAuth PKCE · </span>
                <span
                  className={
                    driveOAuth.status === "connected"
                      ? "font-bold text-emerald-400"
                      : driveOAuth.status === "not_configured" ||
                          driveOAuth.status === "unavailable"
                        ? "font-bold text-amber-400"
                        : "font-bold text-slate-200"
                  }
                >
                  {DRIVE_STATUS_LABEL[driveOAuth.status]}
                </span>
              </div>
              {driveOAuth.onConnect &&
                (driveOAuth.status === "configured" || driveOAuth.status === "error") && (
                  <button
                    type="button"
                    onClick={driveOAuth.onConnect}
                    className="rounded-md border border-sky-600 text-sky-300 hover:bg-sky-950 px-3 py-1.5 text-xs font-medium"
                  >
                    Conectar Google Drive ({REQUIRED_DRIVE_OAUTH_SCOPE})
                  </button>
                )}
            </div>
            <p className="text-slate-400">{driveOAuth.detail}</p>
          </div>
        )}

        <button
          type="button"
          disabled={busy || !p3Ready || !canLaunch}
          onClick={handleOneClickLaunch}
          className="w-full sm:w-auto rounded-lg bg-orange-500 hover:bg-orange-400 text-slate-950 font-semibold px-5 py-2.5 text-sm disabled:opacity-40"
        >
          Preparar y revisar para Colab
        </button>
        {!canLaunch && (
          <p className="text-[11px] text-amber-300/80">
            {bundleLimitation?.detail ??
              "La subida del bundle esta deshabilitada: falta el canal seguro de preparacion de datos."}
          </p>
        )}
      </div>

      {/* Paso 3: Enlace Colab + Re-importacion y Comparativa en Vivo */}
      {launch && (
        <div className="rounded-xl border border-slate-800 bg-slate-900/70 p-4 space-y-3">
          <h2 className="font-semibold">3. Sesion Activa: {launch.runId}</h2>
          <div className="flex flex-wrap items-center gap-3">
            <a
              href={launch.colabLaunchUrl}
              target="_blank"
              rel="noopener noreferrer"
              className="rounded-md bg-sky-600 hover:bg-sky-500 px-4 py-2 text-sm font-medium text-white"
            >
              Abrir Notebook en Google Colab -&gt;
            </a>
            <button
              type="button"
              disabled={busy || !canImport}
              onClick={handleBenchmark}
              className="rounded-md border border-emerald-500 text-emerald-300 hover:bg-emerald-950 px-4 py-2 text-sm font-medium disabled:opacity-40"
            >
              Re-importar SHA-256 y Correr Benchmark en Vivo
            </button>
          </div>
          <p className="text-[11px] text-slate-400">
            Archivos en la carpeta <code>{launch.driveFolderId}</code> creados por ti (
            {launch.uploadedFiles.join(", ")}).
            {!canImport &&
              ` ${importLimitation?.detail ?? "La re-importacion verificada no esta disponible en este nodo."}`}
          </p>
        </div>
      )}

      {delta && (
        <div className="rounded-xl border border-slate-800 bg-slate-900/70 p-4 space-y-3">
          <div className="flex items-center justify-between">
            <h2 className="font-semibold">
              4. Comparativa Antes vs. Despues (xavier_eval_v2)
            </h2>
            <span className="rounded-full px-3 py-1 text-xs font-bold bg-slate-800 text-emerald-300">
              {delta.decision}
            </span>
          </div>
          <p className="text-xs text-slate-400">{delta.reason}</p>
          <div className="grid grid-cols-2 sm:grid-cols-4 gap-3 text-xs">
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">Recall@5</div>
              <div className="font-bold">
                {(delta.baseline.recall_at_5 * 100).toFixed(1)}% -&gt;{" "}
                {(delta.candidate.recall_at_5 * 100).toFixed(1)}%
              </div>
            </div>
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">MRR</div>
              <div className="font-bold">
                {delta.baseline.mrr.toFixed(3)} -&gt; {delta.candidate.mrr.toFixed(3)}
              </div>
            </div>
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">NDCG@10</div>
              <div className="font-bold">
                {delta.baseline.ndcg_at_10.toFixed(3)} -&gt;{" "}
                {delta.candidate.ndcg_at_10.toFixed(3)}
              </div>
            </div>
            <div className="rounded-lg bg-slate-950 p-3 border border-slate-800">
              <div className="text-slate-400">Latencia p95</div>
              <div className="font-bold">
                {delta.baseline.latency_p95_ms.toFixed(1)} ms -&gt;{" "}
                {delta.candidate.latency_p95_ms.toFixed(1)} ms
              </div>
            </div>
          </div>
          {delta.decision === "promote_candidate" && launch && (
            <button
              type="button"
              disabled={busy || !canPromote}
              onClick={handlePromote}
              className="rounded-md bg-emerald-600 hover:bg-emerald-500 px-4 py-2 text-sm font-semibold text-white disabled:opacity-40"
            >
              Activar Modelo Verificado en Xavier
            </button>
          )}
        </div>
      )}
    </section>
  );
};
