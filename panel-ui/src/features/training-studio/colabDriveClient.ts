/**
 * colabDriveClient.ts — ToS-Compliant Google Drive (`drive.file` minimal scope) + 1-Click Colab Launcher.
 *
 * Security & ToS guarantees:
 *   - Requires minimal OAuth scope `https://www.googleapis.com/auth/drive.file` (cannot read unrelated Drive files).
 *   - Blocks upload if `p3Audit.passed !== true` or `p3Audit.secrets_remaining > 0`.
 *   - Opens the official `https://colab.research.google.com/drive/<fileId>` URL for interactive execution
 *     using the user's own Google AI Pro / Ultra GPU compute units.
 *   - Verifies SHA-256 integrity of re-imported `.gguf` / `.onnx` artifacts via WebCrypto before activation.
 */

import {
  type ColabLaunchResult,
  type ImportedArtifactManifest,
  type P3AuditSummary,
  REQUIRED_DRIVE_OAUTH_SCOPE,
  type StudioJobDraft,
} from "./types.js";

export type FetchLike = typeof fetch;

export interface DriveAuthToken {
  readonly accessToken: string;
  readonly grantedScopes: readonly string[];
}

export interface ColabBundleUploadInput {
  readonly auth: DriveAuthToken;
  readonly job: StudioJobDraft;
  readonly p3Audit: P3AuditSummary;
  readonly trainJsonl: string;
  readonly notebookJson: string;
  readonly fetchImpl?: FetchLike;
}

export function assertMinimalDriveScope(auth: DriveAuthToken): void {
  if (!auth.accessToken || auth.accessToken.trim().length < 10) {
    throw new Error("Missing or invalid Google OAuth access token");
  }
  if (auth.grantedScopes.length !== 1 || !auth.grantedScopes.includes(REQUIRED_DRIVE_OAUTH_SCOPE)) {
    throw new Error(`OAuth token must include minimal scope '${REQUIRED_DRIVE_OAUTH_SCOPE}'`);
  }
  if (auth.grantedScopes.includes("https://www.googleapis.com/auth/drive")) {
    throw new Error("Broad 'auth/drive' scope rejected; use minimal 'auth/drive.file' only");
  }
}

export function assertP3GatePassed(p3Audit: P3AuditSummary): void {
  if (p3Audit.privacy_level !== "P3" || p3Audit.passed !== true || p3Audit.secrets_remaining !== 0 || !Number.isSafeInteger(p3Audit.included_records) || p3Audit.included_records <= 0) {
    throw new Error("Privacy Level P3 gate failed: refusing to upload dataset to Google Drive");
  }
}

export function buildColabLaunchUrl(notebookFileId: string): string {
  const clean = notebookFileId.trim();
  if (!/^[a-zA-Z0-9_-]{8,128}$/.test(clean)) {
    throw new Error(`Invalid Google Drive fileId for Colab URL: '${notebookFileId}'`);
  }
  return `https://colab.research.google.com/drive/${clean}`;
}

async function createDriveFolder(
  name: string,
  parentId: string | null,
  accessToken: string,
  fetchImpl: FetchLike,
): Promise<string> {
  const metadata: Record<string, unknown> = {
    name,
    mimeType: "application/vnd.google-apps.folder",
  };
  if (parentId) metadata.parents = [parentId];

  const resp = await fetchImpl("https://www.googleapis.com/drive/v3/files?fields=id", {
    method: "POST",
    headers: {
      Authorization: `Bearer ${accessToken}`,
      "Content-Type": "application/json",
    },
    body: JSON.stringify(metadata),
  });
  if (!resp.ok) {
    throw new Error(`Google Drive folder creation failed (HTTP ${resp.status})`);
  }
  const data = (await resp.json()) as { id?: string };
  if (!data.id) throw new Error("Google Drive folder creation returned no id");
  return data.id;
}

async function uploadMultipartFile(
  filename: string,
  mimeType: string,
  content: string,
  parentId: string,
  accessToken: string,
  fetchImpl: FetchLike,
): Promise<string> {
  const boundary = `xavier_studio_${Date.now()}`;
  const metaJson = JSON.stringify({ name: filename, mimeType, parents: [parentId] });
  const body =
    `--${boundary}\r\n` +
    `Content-Type: application/json; charset=UTF-8\r\n\r\n` +
    `${metaJson}\r\n` +
    `--${boundary}\r\n` +
    `Content-Type: ${mimeType}\r\n\r\n` +
    `${content}\r\n` +
    `--${boundary}--`;

  const resp = await fetchImpl(
    "https://www.googleapis.com/upload/drive/v3/files?uploadType=multipart&fields=id",
    {
      method: "POST",
      headers: {
        Authorization: `Bearer ${accessToken}`,
        "Content-Type": `multipart/related; boundary=${boundary}`,
      },
      body,
    },
  );
  if (!resp.ok) {
    throw new Error(`Google Drive upload failed for '${filename}' (HTTP ${resp.status})`);
  }
  const data = (await resp.json()) as { id?: string };
  if (!data.id) throw new Error(`Google Drive upload returned no id for '${filename}'`);
  return data.id;
}

/**
 * 1-Click Orchestrator: verifies P3 + OAuth scope -> creates `Xavier-Studio/<runId>` ->
 * uploads sanitized dataset + audit + auto-GPU notebook -> returns official Colab URL.
 */
export async function launchColabTrainingBundle(
  input: ColabBundleUploadInput,
): Promise<ColabLaunchResult> {
  assertMinimalDriveScope(input.auth);
  assertP3GatePassed(input.p3Audit);

  const fetchImpl = input.fetchImpl ?? globalThis.fetch;
  const rootFolderId = await createDriveFolder(
    "Xavier-Studio",
    null,
    input.auth.accessToken,
    fetchImpl,
  );
  const runFolderId = await createDriveFolder(
    input.job.runId,
    rootFolderId,
    input.auth.accessToken,
    fetchImpl,
  );

  const notebookFilename = `xavier_${input.job.expertName}_${input.job.runId}.ipynb`;
  await uploadMultipartFile(
    "train.jsonl",
    "application/x-ndjson",
    input.trainJsonl,
    runFolderId,
    input.auth.accessToken,
    fetchImpl,
  );
  await uploadMultipartFile(
    "p3_audit_report.json",
    "application/json",
    JSON.stringify(input.p3Audit, null, 2),
    runFolderId,
    input.auth.accessToken,
    fetchImpl,
  );
  const notebookFileId = await uploadMultipartFile(
    notebookFilename,
    "application/x-ipynb+json",
    input.notebookJson,
    runFolderId,
    input.auth.accessToken,
    fetchImpl,
  );

  return {
    runId: input.job.runId,
    driveFolderId: runFolderId,
    notebookFileId,
    colabLaunchUrl: buildColabLaunchUrl(notebookFileId),
    uploadedFiles: ["train.jsonl", "p3_audit_report.json", notebookFilename],
  };
}

/** Computes lowercase hex SHA-256 in browser/Node via WebCrypto and verifies against manifest. */
export async function verifyArtifactSha256(
  manifest: ImportedArtifactManifest,
  artifactBytes: Uint8Array,
): Promise<{ valid: boolean; actualSha256: string }> {
  // `.slice()` yields an ArrayBuffer-backed view, which is what `subtle.digest` accepts
  // under the stricter typed-array generics of TypeScript >= 5.7.
  const digestBuf = await globalThis.crypto.subtle.digest("SHA-256", artifactBytes.slice());
  const actualSha256 = Array.from(new Uint8Array(digestBuf))
    .map((b) => b.toString(16).padStart(2, "0"))
    .join("");
  const valid =
    actualSha256 === manifest.sha256_hex.toLowerCase() &&
    artifactBytes.byteLength === manifest.byte_size;
  return { valid, actualSha256 };
}
