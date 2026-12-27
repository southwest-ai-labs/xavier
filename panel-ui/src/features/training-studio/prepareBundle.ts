/**
 * prepareBundle.ts — Fail-closed validation of `POST /v1/studio/prepare-bundle`.
 *
 * The node (Rust `xavier-training-studio`) returns
 *   { manifest: ColabBundleManifest, notebook: <ipynb as text>, train_jsonl: <text> }
 * where `manifest` carries the P3 report, the mandated Drive folder path and the
 * SHA-256 of the sanitized dataset.
 *
 * Before anything is uploaded to Google Drive this module re-derives the SHA-256 of the
 * dataset in the browser and refuses the bundle when it does not match the node's
 * manifest, when the P3 gate is not passed, when the schema is unknown, or when the
 * record count differs from `p3_audit.included_records`. A tampered/partial response can
 * therefore never reach Drive.
 */

import { isP3GateReady, parseP3AuditReport } from "./p3Report.js";
import type { P3AuditSummary } from "./types.js";

export const STUDIO_BUNDLE_SCHEMA_VERSION = "xavier-studio-bundle/1";

export class PrepareBundleError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "PrepareBundleError";
  }
}

export interface StudioPreparedBundle {
  readonly manifest: {
    readonly schema_version: string;
    readonly p3_audit: P3AuditSummary;
    readonly train_jsonl_sha256: string;
    readonly drive_folder_path: string;
  };
  readonly notebook: string;
  readonly train_jsonl: string;
}

function asRecord(value: unknown, label: string): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new PrepareBundleError(`Bundle inválido: '${label}' no es un objeto JSON.`);
  }
  return value as Record<string, unknown>;
}

function asText(value: unknown, label: string): string {
  if (typeof value !== "string" || value.trim().length === 0) {
    throw new PrepareBundleError(`Bundle inválido: '${label}' está vacío o no es texto.`);
  }
  return value;
}

async function sha256HexOfText(text: string): Promise<string> {
  const digest = await globalThis.crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(text),
  );
  return Array.from(new Uint8Array(digest))
    .map((byte) => byte.toString(16).padStart(2, "0"))
    .join("");
}

function assertNotebook(notebook: string): void {
  let parsed: unknown;
  try {
    parsed = JSON.parse(notebook);
  } catch {
    throw new PrepareBundleError("Bundle inválido: el notebook no es JSON (ipynb) válido.");
  }
  const doc = asRecord(parsed, "notebook");
  if (typeof doc.nbformat !== "number" || !Array.isArray(doc.cells)) {
    throw new PrepareBundleError(
      "Bundle inválido: el notebook no tiene nbformat/cells de un .ipynb.",
    );
  }
}

/**
 * @param raw Untrusted JSON body of `/v1/studio/prepare-bundle`.
 * @param expectedRunId Run id the panel asked for; the manifest must match it.
 */
export async function parsePreparedBundle(
  raw: unknown,
  expectedRunId: string,
  expectedNamespace: string,
): Promise<StudioPreparedBundle> {
  const body = asRecord(raw, "body");
  const manifest = asRecord(body.manifest, "manifest");
  const job = asRecord(manifest.job, "job");
  if (job.run_id !== expectedRunId || job.namespace !== expectedNamespace) {
    throw new PrepareBundleError("El paquete pertenece a otra solicitud.");
  }
  const notebook = asText(body.notebook, "notebook");
  const trainJsonl = asText(body.train_jsonl, "train_jsonl");

  if (manifest.schema_version !== STUDIO_BUNDLE_SCHEMA_VERSION) {
    throw new PrepareBundleError(
      `Bundle inválido: schema_version '${String(manifest.schema_version)}' no es '${STUDIO_BUNDLE_SCHEMA_VERSION}'.`,
    );
  }

  const p3Audit = parseP3AuditReport(manifest.p3_audit);
  if (!isP3GateReady(p3Audit)) {
    throw new PrepareBundleError(
      "Bundle rechazado: el manifiesto del nodo no trae un gate P3 aprobado con 0 secretos.",
    );
  }

  const expectedFolder = `Xavier-Studio/${expectedRunId}`;
  if (manifest.drive_folder_path !== expectedFolder) {
    throw new PrepareBundleError(
      `Bundle inválido: drive_folder_path '${String(manifest.drive_folder_path)}' no corresponde a '${expectedFolder}'.`,
    );
  }

  const declaredSha =
    typeof manifest.train_jsonl_sha256 === "string"
      ? manifest.train_jsonl_sha256.trim().toLowerCase()
      : "";
  if (!/^[0-9a-f]{64}$/.test(declaredSha)) {
    throw new PrepareBundleError(
      "Bundle inválido: train_jsonl_sha256 no es un SHA-256 hexadecimal.",
    );
  }

  assertNotebook(notebook);

  const actualSha = await sha256HexOfText(trainJsonl);
  if (actualSha !== declaredSha) {
    throw new PrepareBundleError(
      "Bundle rechazado: el SHA-256 local del dataset no coincide con el manifiesto del nodo.",
    );
  }

  const records = trainJsonl.split("\n").filter((line) => line.trim().length > 0).length;
  if (records !== p3Audit.included_records) {
    throw new PrepareBundleError(
      `Bundle rechazado: el dataset trae ${records} registros y el reporte P3 declara ${p3Audit.included_records}.`,
    );
  }

  return {
    manifest: {
      schema_version: manifest.schema_version,
      p3_audit: p3Audit,
      train_jsonl_sha256: declaredSha,
      drive_folder_path: expectedFolder,
    },
    notebook,
    train_jsonl: trainJsonl,
  };
}
