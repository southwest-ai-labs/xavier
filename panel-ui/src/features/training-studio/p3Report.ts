/**
 * p3Report.ts — Fail-closed parser for the Rust P3 audit report.
 *
 * `POST /v1/studio/audit-p3 { namespace }` returns the `P3AuditReport` serialized by
 * `crates/xavier-training-studio/src/privacy_p3.rs`:
 *
 *   { privacy_level, total_scanned, included_records, excluded_records_secret_scope,
 *     excluded_records_no_consent, excluded_records_revoked, excluded_records_secret_leak,
 *     total_redactions, secrets_remaining, passed }
 *
 * Nothing is defaulted or invented here: a field that is missing, negative, fractional
 * or inconsistent rejects the whole report. A rejected report can never unlock an
 * upload, so a malformed (or HTML/proxy) response cannot be read as "audit passed".
 */

import type { P3AuditSummary } from "./types.js";

export class P3ReportError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "P3ReportError";
  }
}

function readCount(source: Record<string, unknown>, field: string): number {
  const value = source[field];
  if (typeof value !== "number" || !Number.isInteger(value) || value < 0) {
    throw new P3ReportError(
      `Reporte P3 inválido: '${field}' debe ser un entero >= 0 (recibido: ${JSON.stringify(value)}).`,
    );
  }
  return value;
}

/**
 * Validates an untrusted payload into a `P3AuditSummary`.
 * @throws P3ReportError when the payload is not a coherent P3 report.
 */
export function parseP3AuditReport(raw: unknown): P3AuditSummary {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    throw new P3ReportError(
      "Reporte P3 inválido: se esperaba un objeto JSON de privacy_p3.rs.",
    );
  }
  const source = raw as Record<string, unknown>;

  if (source.privacy_level !== "P3") {
    throw new P3ReportError(
      `Reporte P3 inválido: privacy_level debe ser "P3" (recibido: ${JSON.stringify(source.privacy_level)}).`,
    );
  }
  if (typeof source.passed !== "boolean") {
    throw new P3ReportError(
      `Reporte P3 inválido: 'passed' debe ser booleano (recibido: ${JSON.stringify(source.passed)}).`,
    );
  }

  const report: P3AuditSummary = {
    privacy_level: "P3",
    total_scanned: readCount(source, "total_scanned"),
    included_records: readCount(source, "included_records"),
    excluded_records_secret_scope: readCount(source, "excluded_records_secret_scope"),
    excluded_records_no_consent: readCount(source, "excluded_records_no_consent"),
    excluded_records_revoked: readCount(source, "excluded_records_revoked"),
    excluded_records_secret_leak: readCount(source, "excluded_records_secret_leak"),
    total_redactions: readCount(source, "total_redactions"),
    secrets_remaining: readCount(source, "secrets_remaining"),
    passed: source.passed,
  };

  const accounted =
    report.included_records +
    report.excluded_records_secret_scope +
    report.excluded_records_no_consent +
    report.excluded_records_revoked +
    report.excluded_records_secret_leak;
  if (accounted > report.total_scanned) {
    throw new P3ReportError(
      `Reporte P3 inconsistente: incluidos + excluidos (${accounted}) supera total_scanned (${report.total_scanned}).`,
    );
  }
  if (report.included_records > report.total_scanned) {
    throw new P3ReportError(
      "Reporte P3 inconsistente: included_records supera total_scanned.",
    );
  }
  if (report.passed && report.included_records === 0) {
    throw new P3ReportError(
      "Reporte P3 inconsistente: 'passed' con 0 registros incluidos (privacy_p3.rs falla cerrado).",
    );
  }
  if (report.passed && report.secrets_remaining > 0) {
    throw new P3ReportError(
      "Reporte P3 inconsistente: 'passed' con secrets_remaining > 0.",
    );
  }

  return report;
}

/**
 * Single source of truth for "may this report unlock a Google Drive upload?".
 * Mirrors `assertP3GatePassed` in `colabDriveClient.ts`.
 */
export function isP3GateReady(report: P3AuditSummary | null): boolean {
  if (report === null) return false;
  return (
    report.passed && report.secrets_remaining === 0 && report.included_records > 0
  );
}
