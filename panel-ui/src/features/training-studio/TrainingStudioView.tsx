import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { ApiClient } from "../../api/client";
import { getActiveWorkspaceId, getWorkspaceList } from "../../components/WorkspaceSelector";
import {
  buildPkceAuthorizationUrl,
  createOAuthState,
  createPkcePair,
  exchangePkceAuthorizationCode,
  parsePkceRedirect,
  resolveStudioOAuthAvailability,
  storePendingPkce,
  takePendingPkce,
} from "./oauthPkce";
import { parseP3AuditReport } from "./p3Report";
import {
  type DriveOAuthPanelState,
  type StudioLimitation,
  TrainingStudioPage,
} from "./TrainingStudioPage";
import { REQUIRED_DRIVE_OAUTH_SCOPE, type StudioJobDraft, type P3AuditSummary } from "./types";
import { launchColabTrainingBundle } from "./colabDriveClient";
import { parsePreparedBundle } from "./prepareBundle";

export interface TrainingStudioViewProps {
  readonly token?: string;
}

/**
 * Honest statement of the missing channels. The panel must not call an endpoint that the
 * node does not expose, so these steps are disabled (and explained) instead of simulated.
 */
const STUDIO_LIMITATIONS: readonly StudioLimitation[] = [
  {
    code: "artifact_import",
    title: "Re-importación de artefactos y benchmark",
    detail:
      "La re-importación con verificación SHA-256 y la comparativa xavier_eval_v2 necesitan un canal verificado del nodo; mientras no exista, no se muestran métricas ni se declara ninguna mejora.",
  },
  {
    code: "model_promotion",
    title: "Activación del modelo",
    detail:
      "La activación de un modelo entrenado requiere el canal anterior de re-importación verificado; no está disponible en este nodo.",
  },
];

/**
 * Panel workspaces are the operator-facing namespace handle; the studio namespace is
 * `app/xavier/<workspace>` (the convention used by the `xavier-training-studio` crate).
 */
function studioNamespacesFor(workspaces: readonly string[], active: string): string[] {
  const ordered = [active, ...workspaces.filter((ws) => ws !== active)];
  const namespaces = ordered
    .map((ws) => ws.trim())
    .filter((ws) => ws.length > 0)
    .map((ws) => (ws.startsWith("app/") ? ws : `app/xavier/${ws}`));
  return Array.from(new Set(namespaces));
}

export function TrainingStudioView({ token }: TrainingStudioViewProps) {
  const api = useMemo(() => new ApiClient(token ?? ""), [token]);

  const namespaces = useMemo(
    () => studioNamespacesFor(getWorkspaceList(), getActiveWorkspaceId()),
    [],
  );

  const [driveToken, setDriveToken] = useState<{
    readonly accessToken: string;
    readonly grantedScopes: readonly string[];
  } | null>(null);
  const [driveError, setDriveError] = useState<string | null>(null);
  const handledRedirect = useRef(false);

  const availability = useMemo(
    () =>
      resolveStudioOAuthAvailability({
        env: { VITE_GOOGLE_OAUTH_CLIENT_ID: import.meta.env.VITE_GOOGLE_OAUTH_CLIENT_ID },
        locationHref: typeof window === "undefined" ? "" : window.location.href,
        isSecureContext:
          typeof window === "undefined" ? false : window.isSecureContext === true,
      }),
    [],
  );

  const onRunP3Audit = useCallback(
    async (namespace: string): Promise<P3AuditSummary> => {
      const payload = await api.auditTrainingStudioP3(namespace);
      return parseP3AuditReport(payload);
    },
    [api],
  );

  const [review, setReview] = useState<{ text: string; finish: (accepted: boolean) => void } | null>(null);
  const launch = async (job: StudioJobDraft) => {
    if (!driveToken) throw new Error("Conecta Google Drive primero.");
    const raw = await api.prepareTrainingStudioBundle({
      run_id: job.runId, namespace: job.namespace, target: job.target,
      base_model: job.baseModel, expert_name: job.expertName, gpu_profile: job.gpuProfile,
      epochs: job.epochs, learning_rate: job.learningRate, lora_rank: job.loraRank,
      embedding_dim: job.embeddingDim, interactive_user_initiated: true,
      oauth_scope: REQUIRED_DRIVE_OAUTH_SCOPE,
    });
    const bundle = await parsePreparedBundle(raw, job.runId, job.namespace);
    const accepted = await new Promise<boolean>(resolve => setReview({
      text: bundle.train_jsonl,
      finish: ok => { setReview(null); resolve(ok); },
    }));
    if (!accepted) throw new Error("Subida cancelada.");
    return launchColabTrainingBundle({ auth: driveToken, job, p3Audit: bundle.manifest.p3_audit,
      trainJsonl: bundle.train_jsonl, notebookJson: bundle.notebook });
  };

  const onConnectDrive = useCallback(async () => {
    if (!availability.available) {
      setDriveError(availability.reason);
      return;
    }
    try {
      const pkce = await createPkcePair();
      const state = createOAuthState();
      const stored = storePendingPkce({
        verifier: pkce.verifier,
        state,
        createdAt: Date.now(),
      });
      if (!stored) {
        throw new Error(
          "No se pudo guardar el verificador PKCE en sessionStorage: se aborta el flujo OAuth.",
        );
      }
      const url = buildPkceAuthorizationUrl({
        clientId: availability.clientId,
        redirectUri: availability.redirectUri,
        challenge: pkce.challenge,
        state,
      });
      window.location.assign(url);
    } catch (err) {
      setDriveError(err instanceof Error ? err.message : String(err));
    }
  }, [availability]);

  // Completes the real PKCE roundtrip when Google redirects back with ?code=...&state=...
  useEffect(() => {
    if (handledRedirect.current) return;
    if (typeof window === "undefined") return;
    if (!availability.available) return;
    const search = window.location.search;
    if (!search.includes("code=") && !search.includes("error=")) return;
    handledRedirect.current = true;

    const pending = takePendingPkce();
    if (!pending) {
      setDriveError(
        "El redirect de OAuth llegó sin verificador PKCE pendiente (sesión expirada o recarga): no se canjea el código.",
      );
      return;
    }

    void (async () => {
      try {
        const { code } = parsePkceRedirect(search, pending.state);
        const result = await exchangePkceAuthorizationCode({
          clientId: availability.clientId,
          code,
          codeVerifier: pending.verifier,
          redirectUri: availability.redirectUri,
        });
        setDriveToken({
          accessToken: result.accessToken,
          grantedScopes: result.grantedScopes,
        });
        setDriveError(null);
      } catch (err) {
        setDriveToken(null);
        setDriveError(err instanceof Error ? err.message : String(err));
      } finally {
        // Drop the one-time code from the address bar so a reload cannot replay it.
        window.history.replaceState(
          null,
          "",
          `${window.location.pathname}${window.location.hash}`,
        );
      }
    })();
  }, [availability]);

  const driveOAuth: DriveOAuthPanelState = useMemo(() => {
    if (driveToken) {
      const minutes =
        driveToken.grantedScopes.length > 0
          ? `scopes: ${driveToken.grantedScopes.join(" ")}`
          : "sin scopes reportados";
      return {
        status: "connected",
        detail: `Token OAuth en memoria (${minutes}). Se descarta al recargar la página; no se guarda en localStorage.`,
      };
    }
    if (driveError) {
      return { status: "error", detail: driveError, onConnect: onConnectDrive };
    }
    if (!availability.available) {
      return {
        status: availability.reason.includes("no está definido") ? "not_configured" : "unavailable",
        detail: availability.reason,
      };
    }
    return {
      status: "configured",
      detail: `Cliente OAuth público detectado; redirect_uri: ${availability.redirectUri}. Solo se pedirá el scope mínimo drive.file.`,
      onConnect: onConnectDrive,
    };
  }, [availability, driveError, driveToken, onConnectDrive]);

  return (
    <>
    {review && (
      <dialog ref={el => { if (el && !el.open) el.showModal(); }} onCancel={() => review.finish(false)}
        className="m-auto rounded-xl p-6 max-w-2xl w-11/12 bg-slate-900 text-slate-100 backdrop:bg-black/60">
        <h2 className="text-lg font-semibold">Revisa los datos antes de subirlos</h2>
        <p className="my-3 text-sm">Confirma el consentimiento y revisa que no queden datos privados. Se enviaran el texto, el informe P3 y el notebook a tu Drive.</p>
        <pre className="max-h-72 overflow-auto whitespace-pre-wrap break-all bg-slate-950 p-3 text-xs">{review.text}</pre>
        <div className="mt-4 flex gap-4 justify-end">
          <button type="button" onClick={() => review.finish(false)}>Cancelar</button>
          <button type="button" className="rounded bg-orange-400 px-4 py-2 text-slate-950" onClick={() => review.finish(true)}>Confirmar subida a Drive</button>
        </div>
      </dialog>
    )}
    <TrainingStudioPage
      onLaunchColab={driveToken ? launch : undefined}
      availableNamespaces={namespaces}
      onRunP3Audit={onRunP3Audit}
      limitations={STUDIO_LIMITATIONS}
      driveOAuth={driveOAuth}
    />
    </>
  );
};

export default TrainingStudioView;
