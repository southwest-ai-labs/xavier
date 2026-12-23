//! Xavier v1.4 (`Fase 9`) — Live RAM Semantic Audit, Isolated Quarantine Ledger,
//! and Backup-Gated Database Remediation Engine (`REM-001`..`REM-005`).
//!
//! Security & Reliability Invariants:
//! - Pure Rust core compiles cleanly on `wasm32-unknown-unknown` with default features.
//! - Optional `sqlite` feature uses `rusqlite 0.42` (`bundled`) matching the workspace.
//! - All mutating database operations require a verified [`BackupReceipt`] (`VACUUM INTO`
//!   + `PRAGMA quick_check = ok` + 64-hex SHA-256).
//! - Plaintext records decrypted in RAM are processed in bounded batches and explicitly
//!   cleared at batch boundaries; report excerpts are automatically redacted for secrets.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

/// Idempotent DDL for the isolated side-table that tracks unreadable memories
/// without altering `memory_records` (100% backward compatible with `release/0.2.x`).
pub const QUARANTINE_TABLE_DDL: &str = r#"
CREATE TABLE IF NOT EXISTS memory_quarantine (
    memory_id TEXT PRIMARY KEY,
    space_id TEXT NOT NULL,
    reason TEXT NOT NULL,
    key_fingerprint TEXT,
    detected_at_utc TEXT NOT NULL,
    quarantine_epoch INTEGER NOT NULL DEFAULT 1,
    restorable INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX IF NOT EXISTS idx_memory_quarantine_space
    ON memory_quarantine(space_id);
"#;

/// Reason a memory row failed in-RAM decryption and was placed in quarantine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuarantineReason {
    DekUnwrapFailed,
    PayloadDecryptFailed,
    CorruptEnvelope,
}

impl QuarantineReason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::DekUnwrapFailed => "dek_unwrap_failed",
            Self::PayloadDecryptFailed => "payload_decrypt_failed",
            Self::CorruptEnvelope => "corrupt_envelope",
        }
    }
}

/// Persistent quarantine ledger entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineEntry {
    pub memory_id: String,
    pub space_id: String,
    pub reason: QuarantineReason,
    pub key_fingerprint: Option<String>,
    pub detected_at_utc: String,
    pub quarantine_epoch: u32,
    pub restorable: bool,
}

/// Summary produced by a quarantine scan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuarantineScanReport {
    pub total_scanned: usize,
    pub readable_count: usize,
    pub quarantined_count: usize,
    pub by_space: BTreeMap<String, usize>,
    pub by_reason: BTreeMap<String, usize>,
    pub applied_to_db: bool,
}

/// Explicit quarantine exclusion filter used by backfill, FTS sync, entity linking,
/// code-graph linking, and live semantic auditing.
#[derive(Debug, Clone, Default)]
pub struct QuarantineFilter {
    ids: BTreeSet<String>,
}

impl QuarantineFilter {
    pub fn from_ids<I: IntoIterator<Item = String>>(iter: I) -> Self {
        Self {
            ids: iter.into_iter().collect(),
        }
    }

    pub fn is_quarantined(&self, memory_id: &str) -> bool {
        self.ids.contains(memory_id)
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    /// Standard SQL predicate fragment that excludes quarantined IDs whenever
    /// `memory_quarantine` exists in the database.
    pub fn sql_not_in_quarantine(alias: &str) -> String {
        format!("{alias}.id NOT IN (SELECT memory_id FROM memory_quarantine)")
    }
}

/// Verified pre-remediation snapshot receipt produced by `VACUUM INTO`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupReceipt {
    pub created_at_utc: String,
    pub source_path: String,
    pub backup_path: String,
    pub sha256: String,
    pub bytes: u64,
    pub quick_check_ok: bool,
    pub mode: String,
}

/// Hard safety gate that blocks every write remediation without a valid backup receipt.
pub struct BackupGate;

#[cfg(feature = "sqlite")]
const MAX_RECEIPT_AGE_SECS: i64 = 24 * 60 * 60;
#[cfg(feature = "sqlite")]
const MAX_RECEIPT_FUTURE_SKEW_SECS: i64 = 5 * 60;
#[cfg(feature = "sqlite")]
const HASH_CHUNK_BYTES: usize = 1024 * 1024;

impl BackupGate {
    pub fn validate(receipt: &BackupReceipt) -> Result<(), String> {
        if !receipt.quick_check_ok {
            return Err("BackupGate rejected: PRAGMA quick_check did not pass".to_string());
        }
        if receipt.backup_path.trim().is_empty() {
            return Err("BackupGate rejected: backup_path is empty".to_string());
        }
        let hash = receipt.sha256.trim();
        let valid_hex = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
        if !valid_hex {
            return Err(format!(
                "BackupGate rejected: invalid SHA-256 digest length/format ('{}')",
                hash
            ));
        }
        if receipt.bytes == 0 {
            return Err("BackupGate rejected: backup file size is 0 bytes".to_string());
        }
        Ok(())
    }

    #[cfg(feature = "sqlite")]
    pub fn verify_on_disk(
        receipt: &BackupReceipt,
        expected_source: &std::path::Path,
        now: jiff::Timestamp,
    ) -> Result<(), String> {
        Self::validate(receipt)?;

        // 1. Receipt timestamp freshness (pure in-memory).
        let created_at: jiff::Timestamp = receipt.created_at_utc.trim().parse().map_err(|e| {
            format!(
                "BackupGate rejected: invalid created_at_utc '{}': {e}",
                receipt.created_at_utc
            )
        })?;
        let age = now.duration_since(created_at);
        if age < jiff::SignedDuration::from_secs(-MAX_RECEIPT_FUTURE_SKEW_SECS) {
            return Err(format!(
                "BackupGate rejected: created_at_utc '{}' is more than 5 minutes in the future",
                receipt.created_at_utc
            ));
        }
        if age > jiff::SignedDuration::from_secs(MAX_RECEIPT_AGE_SECS) {
            return Err(format!(
                "BackupGate rejected: created_at_utc '{}' is older than 24 hours",
                receipt.created_at_utc
            ));
        }

        // 2. Backup file existence, regular file check, and byte size.
        let backup_path = std::path::Path::new(receipt.backup_path.trim());
        let meta = std::fs::metadata(backup_path).map_err(|e| {
            format!(
                "BackupGate rejected: backup_path '{}' is not accessible: {e}",
                backup_path.display()
            )
        })?;
        if !meta.is_file() {
            return Err(format!(
                "BackupGate rejected: backup_path '{}' is not a regular file",
                backup_path.display()
            ));
        }
        if meta.len() != receipt.bytes {
            return Err(format!(
                "BackupGate rejected: backup size mismatch (expected {} bytes, found {} bytes)",
                receipt.bytes,
                meta.len()
            ));
        }

        // 3. Canonicalized source match and backup != source.
        if receipt.source_path.trim().is_empty() {
            return Err("BackupGate rejected: source_path is empty".to_string());
        }
        let receipt_source = std::path::Path::new(receipt.source_path.trim());
        let canon_source = std::fs::canonicalize(receipt_source).map_err(|e| {
            format!(
                "BackupGate rejected: cannot canonicalize receipt source_path '{}': {e}",
                receipt_source.display()
            )
        })?;
        let canon_expected = std::fs::canonicalize(expected_source).map_err(|e| {
            format!(
                "BackupGate rejected: cannot canonicalize expected source '{}': {e}",
                expected_source.display()
            )
        })?;
        if canon_source != canon_expected {
            return Err(format!(
                "BackupGate rejected: receipt source '{}' does not match expected source '{}'",
                canon_source.display(),
                canon_expected.display()
            ));
        }
        let canon_backup = std::fs::canonicalize(backup_path).map_err(|e| {
            format!(
                "BackupGate rejected: cannot canonicalize backup_path '{}': {e}",
                backup_path.display()
            )
        })?;
        if canon_backup == canon_source {
            return Err(format!(
                "BackupGate rejected: backup_path '{}' must not be the same file as source",
                canon_backup.display()
            ));
        }

        // 4. Streaming SHA-256 verification in 1 MiB chunks.
        {
            use sha2::{Digest, Sha256};
            use std::fmt::Write as _;
            use std::io::Read as _;

            let mut file = std::fs::File::open(&canon_backup).map_err(|e| {
                format!(
                    "BackupGate rejected: failed to open backup '{}' for hashing: {e}",
                    canon_backup.display()
                )
            })?;
            let mut hasher = Sha256::new();
            let mut buf = vec![0u8; HASH_CHUNK_BYTES];
            loop {
                let n = file.read(&mut buf).map_err(|e| {
                    format!(
                        "BackupGate rejected: failed reading backup '{}' for hashing: {e}",
                        canon_backup.display()
                    )
                })?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
            }
            let digest = hasher.finalize();
            let mut actual_hex = String::with_capacity(64);
            for &byte in &digest[..] {
                let _ = write!(&mut actual_hex, "{byte:02x}");
            }
            if !actual_hex.eq_ignore_ascii_case(receipt.sha256.trim()) {
                return Err(format!(
                    "BackupGate rejected: SHA-256 mismatch (expected {}, computed {})",
                    receipt.sha256.trim(),
                    actual_hex
                ));
            }
        }

        // 5. SQLite read-only PRAGMA quick_check.
        {
            let conn = sqlite_exec::open_readonly(&canon_backup).map_err(|e| {
                format!("BackupGate rejected: backup is not a readable SQLite DB: {e}")
            })?;
            let check: String = conn
                .query_row("PRAGMA quick_check", [], |r| r.get(0))
                .map_err(|e| format!("BackupGate rejected: PRAGMA quick_check failed: {e}"))?;
            if !check.eq_ignore_ascii_case("ok") {
                return Err(format!(
                    "BackupGate rejected: PRAGMA quick_check returned '{check}'"
                ));
            }
        }

        Ok(())
    }
}

/// Raw memory row handed to an in-RAM [`RecordDecryptor`].
#[derive(Debug, Clone)]
pub struct RawMemoryRow {
    pub id: String,
    pub space_id: String,
    pub content: String,
    pub metadata: Option<String>,
    pub encrypted_dek: Option<Vec<u8>>,
    pub created_at: Option<String>,
}

/// Result of attempting in-RAM decryption of a single memory row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecryptOutcome {
    Plaintext {
        content: String,
        metadata: Option<String>,
        /// The row is explicitly public. Only then may anything derived from
        /// its text be written to a table that is not encrypted.
        public: bool,
    },
    Quarantined {
        reason: QuarantineReason,
        key_fingerprint: Option<String>,
    },
}

/// Abstraction over Xavier's `at_rest.rs` decryption layer so core logic remains
/// testable, deterministic, and portable across targets.
pub trait RecordDecryptor {
    fn decrypt_row(&self, row: &RawMemoryRow) -> DecryptOutcome;
}

/// Trivial pass-through decryptor for plaintext fixtures or pre-decrypted buffers.
#[derive(Debug, Default)]
pub struct PlaintextDecryptor;

impl RecordDecryptor for PlaintextDecryptor {
    fn decrypt_row(&self, row: &RawMemoryRow) -> DecryptOutcome {
        if row.content.contains("LOCKED_PLACEHOLDER") || row.content.starts_with("unreadable") {
            return DecryptOutcome::Quarantined {
                reason: QuarantineReason::DekUnwrapFailed,
                key_fingerprint: None,
            };
        }
        DecryptOutcome::Plaintext {
            content: row.content.clone(),
            metadata: row.metadata.clone(),
            public: !row.content.contains("PRIVATE_FIXTURE"),
        }
    }
}

/// Configuration for bounded in-RAM live semantic auditing.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSemanticConfig {
    pub batch_size: usize,
    pub max_excerpt_chars: usize,
    pub redact_secrets: bool,
    pub max_contradictions_reported: usize,
}

impl Default for LiveSemanticConfig {
    fn default() -> Self {
        Self {
            batch_size: 512,
            max_excerpt_chars: 140,
            redact_secrets: true,
            max_contradictions_reported: 250,
        }
    }
}

/// Extracted deterministic claim from a decrypted memory record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticClaim {
    pub memory_id: String,
    pub space_id: String,
    pub subject: String,
    pub value: String,
    pub negated: bool,
    pub excerpt: String,
}

/// Contradiction detected between two readable memories sharing a normalized subject.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SemanticContradiction {
    pub subject: String,
    pub memory_a: String,
    pub value_a: String,
    pub memory_b: String,
    pub value_b: String,
    pub reason: String,
}

/// Complete report emitted by [`LiveSemanticAuditor`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveSemanticAuditReport {
    pub total_records_seen: usize,
    pub skipped_pre_quarantined: usize,
    pub newly_quarantined: usize,
    pub readable_audited: usize,
    pub batches_processed: usize,
    pub claims_extracted: usize,
    pub exact_duplicate_groups: usize,
    pub exact_duplicate_rows: usize,
    pub categories: BTreeMap<String, usize>,
    pub contradictions_count: usize,
    pub contradictions: Vec<SemanticContradiction>,
    pub deterministic_fingerprint: String,
}

/// Deterministic 128-bit FNV-1a hex digest for content clustering & report fingerprinting.
pub fn fnv1a_128_hex(input: &[u8]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for &b in input {
        hash ^= u128::from(b);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("fnv1a128:{hash:032x}")
}

/// Redacts common API tokens, bearer strings, private key headers, and emails
/// before an excerpt is serialized into an audit report.
pub fn redact_sensitive_excerpt(text: &str, max_chars: usize) -> String {
    let mut tokens = Vec::new();
    for raw_tok in text.split_whitespace() {
        let lower = raw_tok.to_ascii_lowercase();
        let is_secret = lower.starts_with("sk-")
            || lower.starts_with("ghp_")
            || lower.starts_with("gho_")
            || lower.starts_with("xai-")
            || lower.starts_with("akia")
            || lower.starts_with("bearer")
            || lower.contains("-----begin")
            || lower.contains("password=")
            || lower.contains("secret=")
            || lower.contains("token=")
            || (raw_tok.contains('@') && raw_tok.contains('.'))
            || (raw_tok.len() >= 32
                && raw_tok
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        if is_secret {
            tokens.push("[REDACTED]".to_string());
        } else {
            tokens.push(raw_tok.to_string());
        }
    }
    let joined = tokens.join(" ");
    let mut out: String = joined.chars().take(max_chars).collect();
    if joined.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

fn classify_organic_category(text: &str) -> &'static str {
    let lower = text.to_ascii_lowercase();
    if lower.contains("cargo")
        || lower.contains("rust")
        || lower.contains("sqlite")
        || lower.contains("fn ")
        || lower.contains("struct ")
        || lower.contains("commit")
        || lower.contains("pull request")
    {
        "engineering_code"
    } else if lower.contains("adr-")
        || lower.contains("rfc-")
        || lower.contains("spec-")
        || lower.contains("arquitectura")
        || lower.contains("architecture")
    {
        "architecture_decision"
    } else if lower.contains("precio")
        || lower.contains("factura")
        || lower.contains("cop")
        || lower.contains("usd")
        || lower.contains("wompi")
        || lower.contains("cliente")
    {
        "business_finance"
    } else if lower.contains("seguridad")
        || lower.contains("cifrado")
        || lower.contains("clave")
        || lower.contains("cuarentena")
        || lower.contains("dlp")
    {
        "security_governance"
    } else {
        "general_knowledge"
    }
}

fn extract_claims_from_plaintext(
    memory_id: &str,
    space_id: &str,
    text: &str,
    cfg: &LiveSemanticConfig,
) -> Vec<SemanticClaim> {
    let mut claims = Vec::new();
    let excerpt = if cfg.redact_secrets {
        redact_sensitive_excerpt(text, cfg.max_excerpt_chars)
    } else {
        text.chars().take(cfg.max_excerpt_chars).collect()
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.len() < 8 {
            continue;
        }
        // Match structured key=value or key: value assertions deterministically.
        let sep = if let Some(idx) = trimmed.find(": ") {
            Some((idx, 2))
        } else {
            trimmed.find('=').map(|idx| (idx, 1))
        };

        if let Some((idx, sep_len)) = sep {
            let subj_raw = trimmed[..idx].trim();
            let val_raw = trimmed[idx + sep_len..].trim();
            if subj_raw.len() >= 3
                && subj_raw.len() <= 48
                && !val_raw.is_empty()
                && val_raw.len() <= 120
                && !subj_raw.contains("http")
            {
                let subject = subj_raw
                    .to_ascii_lowercase()
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-' || *c == ' ')
                    .collect::<String>()
                    .trim()
                    .to_string();
                if subject.len() < 3 {
                    continue;
                }
                let val_norm = if cfg.redact_secrets {
                    redact_sensitive_excerpt(val_raw, 96)
                } else {
                    val_raw.to_string()
                };
                let lower_val = val_norm.to_ascii_lowercase();
                let negated = lower_val.starts_with("no ")
                    || lower_val == "false"
                    || lower_val == "disabled"
                    || lower_val.starts_with("not ");
                claims.push(SemanticClaim {
                    memory_id: memory_id.to_string(),
                    space_id: space_id.to_string(),
                    subject,
                    value: val_norm,
                    negated,
                    excerpt: excerpt.clone(),
                });
            }
        }
    }
    claims
}

/// Bounded-RAM live semantic auditor.
pub struct LiveSemanticAuditor {
    config: LiveSemanticConfig,
}

impl LiveSemanticAuditor {
    pub fn new(config: LiveSemanticConfig) -> Self {
        Self { config }
    }

    /// Runs live in-RAM decryption & semantic analysis over `rows`, skipping any
    /// IDs present in `quarantine`, returning both the semantic audit report and
    /// any newly discovered quarantine entries.
    pub fn audit_rows<D: RecordDecryptor>(
        &self,
        rows: &[RawMemoryRow],
        decryptor: &D,
        quarantine: &QuarantineFilter,
        detected_at_utc: &str,
    ) -> (LiveSemanticAuditReport, Vec<QuarantineEntry>) {
        let batch_size = self.config.batch_size.max(1);
        let mut skipped_pre_quarantined = 0usize;
        let mut readable_audited = 0usize;
        let mut batches_processed = 0usize;
        let mut newly_quarantined = Vec::new();
        let mut categories: BTreeMap<String, usize> = BTreeMap::new();
        let mut content_hashes: HashMap<String, usize> = HashMap::new();
        let mut claims_by_subject: HashMap<String, SemanticClaim> = HashMap::new();
        let mut contradictions: Vec<SemanticContradiction> = Vec::new();
        let mut claims_extracted = 0usize;

        for chunk in rows.chunks(batch_size) {
            batches_processed += 1;
            let mut batch_plaintexts: Vec<(String, String, String)> =
                Vec::with_capacity(chunk.len());

            for row in chunk {
                if quarantine.is_quarantined(&row.id) {
                    skipped_pre_quarantined += 1;
                    continue;
                }
                match decryptor.decrypt_row(row) {
                    DecryptOutcome::Plaintext { content, .. } => {
                        batch_plaintexts.push((row.id.clone(), row.space_id.clone(), content));
                    }
                    DecryptOutcome::Quarantined {
                        reason,
                        key_fingerprint,
                    } => {
                        newly_quarantined.push(QuarantineEntry {
                            memory_id: row.id.clone(),
                            space_id: row.space_id.clone(),
                            reason,
                            key_fingerprint,
                            detected_at_utc: detected_at_utc.to_string(),
                            quarantine_epoch: 1,
                            restorable: true,
                        });
                    }
                }
            }

            for (mem_id, space_id, plaintext) in &batch_plaintexts {
                readable_audited += 1;
                let cat = classify_organic_category(plaintext);
                *categories.entry(cat.to_string()).or_insert(0) += 1;

                let norm = plaintext.trim().to_ascii_lowercase();
                let digest = fnv1a_128_hex(norm.as_bytes());
                *content_hashes.entry(digest).or_insert(0) += 1;

                let extracted =
                    extract_claims_from_plaintext(mem_id, space_id, plaintext, &self.config);
                claims_extracted += extracted.len();
                for claim in extracted {
                    if let Some(prev) = claims_by_subject.get(&claim.subject) {
                        if prev.memory_id != claim.memory_id
                            && !prev.value.eq_ignore_ascii_case(&claim.value)
                            && contradictions.len() < self.config.max_contradictions_reported
                        {
                            let reason = if prev.negated != claim.negated {
                                "polarity_conflict"
                            } else {
                                "value_divergence"
                            };
                            contradictions.push(SemanticContradiction {
                                subject: claim.subject.clone(),
                                memory_a: prev.memory_id.clone(),
                                value_a: prev.value.clone(),
                                memory_b: claim.memory_id.clone(),
                                value_b: claim.value.clone(),
                                reason: reason.to_string(),
                            });
                        }
                    } else {
                        claims_by_subject.insert(claim.subject.clone(), claim);
                    }
                }
            }

            // Explicit RAM scrub at end of every batch.
            for (_, _, content) in &mut batch_plaintexts {
                content.clear();
            }
            batch_plaintexts.clear();
            batch_plaintexts.shrink_to_fit();
        }

        let mut exact_duplicate_groups = 0usize;
        let mut exact_duplicate_rows = 0usize;
        for &count in content_hashes.values() {
            if count > 1 {
                exact_duplicate_groups += 1;
                exact_duplicate_rows += count - 1;
            }
        }

        let fp_payload = format!(
            "total={}|skip={}|newq={}|read={}|claims={}|dupg={}|contr={}",
            rows.len(),
            skipped_pre_quarantined,
            newly_quarantined.len(),
            readable_audited,
            claims_extracted,
            exact_duplicate_groups,
            contradictions.len()
        );

        let report = LiveSemanticAuditReport {
            total_records_seen: rows.len(),
            skipped_pre_quarantined,
            newly_quarantined: newly_quarantined.len(),
            readable_audited,
            batches_processed,
            claims_extracted,
            exact_duplicate_groups,
            exact_duplicate_rows,
            categories,
            contradictions_count: contradictions.len(),
            contradictions,
            deterministic_fingerprint: fnv1a_128_hex(fp_payload.as_bytes()),
        };

        (report, newly_quarantined)
    }
}

/// Identifiers for the 5 controlled remediation actions (`REM-001`..`REM-005`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RemediationStep {
    Rem001FtsSync,
    Rem002EmbeddingReconcile,
    Rem003EntityGraphRebuild,
    Rem004CodeGraphSymbolLinks,
    Rem005ArchiveEmptyStores,
}

impl RemediationStep {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Rem001FtsSync => "REM-001",
            Self::Rem002EmbeddingReconcile => "REM-002",
            Self::Rem003EntityGraphRebuild => "REM-003",
            Self::Rem004CodeGraphSymbolLinks => "REM-004",
            Self::Rem005ArchiveEmptyStores => "REM-005",
        }
    }
}

/// Summary of `embedding_status` vs real vector tables (`REM-002`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmbeddingReconcileSummary {
    pub total_records: usize,
    pub quarantined_rows: usize,
    pub embedded_768: usize,
    pub embedded_legacy: usize,
    pub status_completed: usize,
    pub status_pending: usize,
    pub status_retry: usize,
    pub reconcilable_to_completed: usize,
    pub true_missing_readable: usize,
    pub planned_batches_256: usize,
}

/// Read-only pre-remediation snapshot of live databases.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreRemediationSnapshot {
    pub memory_records_total: usize,
    pub memory_fts_total: usize,
    pub missing_fts_count: usize,
    pub missing_fts_ids: Vec<String>,
    pub quarantine_table_exists: bool,
    pub quarantined_rows: usize,
    pub embedding_summary: EmbeddingReconcileSummary,
    pub entities_total: usize,
    pub memory_entities_total: usize,
    pub relations_total: usize,
    pub code_graph_symbols_total: usize,
    pub code_graph_memory_symbol_links_total: usize,
    pub orphan_empty_stores: Vec<String>,
}

/// Outcome of executing (or dry-running) a single remediation step.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemediationActionResult {
    pub step_code: String,
    pub dry_run: bool,
    pub rows_inspected: usize,
    pub rows_mutated: usize,
    pub rows_skipped_quarantined: usize,
    pub notes: String,
}

/// Lightweight code symbol descriptor loaded from `.xavier/code_graph.db`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SymbolCandidate {
    pub symbol_id: String,
    pub name: String,
    pub file_path: String,
}

/// Deterministic link candidate between a readable memory and a CodeGraph symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MemorySymbolLinkCandidate {
    pub memory_id: String,
    pub symbol_id: String,
    pub matched_token: String,
    pub confidence_bps: u16,
}

/// Matches readable memory text against indexed CodeGraph symbols using exact
/// identifier token boundaries, with an upper cap per memory. Tokens that could
/// be ordinary words are ignored even when a symbol has that name.
pub fn match_memory_to_symbols(
    memory_id: &str,
    plaintext: &str,
    symbol_index: &HashMap<String, Vec<SymbolCandidate>>,
    max_links_per_memory: usize,
) -> Vec<MemorySymbolLinkCandidate> {
    let mut seen_symbols: BTreeSet<String> = BTreeSet::new();
    let mut matches = Vec::new();

    for token in plaintext.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')) {
        // Only shapes that prose does not have: `snake_case` or an inner camelCase hump.
        let looks_code_ident = token.trim_matches('_').contains('_')
            || token
                .as_bytes()
                .windows(2)
                .any(|w| w[0].is_ascii_lowercase() && w[1].is_ascii_uppercase());
        if !(5..=80).contains(&token.len()) || !looks_code_ident {
            continue;
        }
        if let Some(candidates) = symbol_index.get(token) {
            // Avoid generic symbol names appearing in > 2 files.
            if candidates.len() > 2 {
                continue;
            }
            for cand in candidates {
                if seen_symbols.insert(cand.symbol_id.clone()) {
                    let confidence_bps = if candidates.len() == 1 { 9200 } else { 8200 };
                    matches.push(MemorySymbolLinkCandidate {
                        memory_id: memory_id.to_string(),
                        symbol_id: cand.symbol_id.clone(),
                        matched_token: token.to_string(),
                        confidence_bps,
                    });
                    if matches.len() >= max_links_per_memory {
                        return matches;
                    }
                }
            }
        }
    }

    matches
}

#[cfg(feature = "sqlite")]
pub mod sqlite_exec {
    use super::*;
    use rusqlite::{params, Connection, OpenFlags};
    use std::path::Path;
    use std::time::Duration;

    pub fn open_readonly(path: &Path) -> Result<Connection, String> {
        Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .map_err(|e| format!("open_readonly({}): {e}", path.display()))
    }

    pub fn open_readwrite(path: &Path) -> Result<Connection, String> {
        let conn = Connection::open(path)
            .map_err(|e| format!("open_readwrite({}): {e}", path.display()))?;
        conn.busy_timeout(Duration::from_secs(10))
            .map_err(|e| format!("busy_timeout: {e}"))?;
        Ok(conn)
    }

    fn table_exists(conn: &Connection, table: &str) -> Result<bool, String> {
        let count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type IN ('table','view') AND name = ?1",
                params![table],
                |r| r.get(0),
            )
            .map_err(|e| format!("table_exists({table}): {e}"))?;
        Ok(count > 0)
    }

    fn count_table(conn: &Connection, table: &str) -> Result<usize, String> {
        if !table_exists(conn, table)? {
            return Ok(0);
        }
        let sql = format!("SELECT COUNT(*) FROM \"{table}\"");
        let n: i64 = conn
            .query_row(&sql, [], |r| r.get(0))
            .map_err(|e| format!("count_table({table}): {e}"))?;
        Ok(n.max(0) as usize)
    }

    /// Loads the current persistent quarantine filter (empty if table not created yet).
    pub fn load_quarantine_filter(conn: &Connection) -> Result<QuarantineFilter, String> {
        if !table_exists(conn, "memory_quarantine")? {
            return Ok(QuarantineFilter::default());
        }
        let mut stmt = conn
            .prepare("SELECT memory_id FROM memory_quarantine")
            .map_err(|e| format!("prepare quarantine: {e}"))?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("query quarantine: {e}"))?;
        let mut ids = Vec::new();
        for row in rows {
            ids.push(row.map_err(|e| format!("row quarantine: {e}"))?);
        }
        Ok(QuarantineFilter::from_ids(ids))
    }

    /// Creates `memory_quarantine` (idempotently) and inserts entries under `BackupGate`.
    pub fn apply_quarantine_entries(
        conn: &mut Connection,
        entries: &[QuarantineEntry],
        receipt: &BackupReceipt,
        dry_run: bool,
    ) -> Result<usize, String> {
        if dry_run {
            return Ok(entries.len());
        }
        BackupGate::validate(receipt)?;
        conn.execute_batch(QUARANTINE_TABLE_DDL)
            .map_err(|e| format!("create memory_quarantine: {e}"))?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin quarantine tx: {e}"))?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR REPLACE INTO memory_quarantine \
                     (memory_id, space_id, reason, key_fingerprint, detected_at_utc, quarantine_epoch, restorable) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                )
                .map_err(|e| format!("prepare insert quarantine: {e}"))?;
            let mut status_stmt = tx
                .prepare("UPDATE memory_records SET embedding_status = 'quarantined' WHERE id = ?1")
                .map_err(|e| format!("prepare quarantine status update: {e}"))?;
            for entry in entries {
                stmt.execute(params![
                    entry.memory_id,
                    entry.space_id,
                    entry.reason.as_str(),
                    entry.key_fingerprint,
                    entry.detected_at_utc,
                    entry.quarantine_epoch,
                    if entry.restorable { 1 } else { 0 }
                ])
                .map_err(|e| format!("insert quarantine {}: {e}", entry.memory_id))?;
                status_stmt
                    .execute(params![entry.memory_id])
                    .map_err(|e| format!("mark quarantined {}: {e}", entry.memory_id))?;
                inserted += 1;
            }
        }
        tx.commit()
            .map_err(|e| format!("commit quarantine tx: {e}"))?;
        Ok(inserted)
    }

    /// Restores quarantined memory IDs back to `embedding_status = 'pending'` and removes
    /// them from `memory_quarantine` in a single transaction under `BackupGate`.
    pub fn restore_quarantine_entries(
        conn: &mut Connection,
        ids: &[String],
        receipt: &BackupReceipt,
        dry_run: bool,
    ) -> Result<usize, String> {
        let unique_ids: Vec<&str> = {
            let mut seen = BTreeSet::new();
            ids.iter()
                .map(String::as_str)
                .filter(|id| seen.insert(*id))
                .collect()
        };
        if unique_ids.is_empty() {
            return Ok(0);
        }
        let q_exists = table_exists(conn, "memory_quarantine")?;
        if dry_run {
            let mut count = 0usize;
            for id in &unique_ids {
                let in_table = if q_exists {
                    conn.query_row(
                        "SELECT 1 FROM memory_quarantine WHERE memory_id = ?1",
                        params![id],
                        |_| Ok(()),
                    )
                    .is_ok()
                } else {
                    false
                };
                let has_status = conn
                    .query_row(
                        "SELECT 1 FROM memory_records WHERE id = ?1 AND embedding_status = 'quarantined'",
                        params![id],
                        |_| Ok(()),
                    )
                    .is_ok();
                if in_table || has_status {
                    count += 1;
                }
            }
            return Ok(count);
        }

        BackupGate::validate(receipt)?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("begin restore quarantine tx: {e}"))?;
        let mut restored = 0usize;
        for id in &unique_ids {
            let deleted = if q_exists {
                tx.execute(
                    "DELETE FROM memory_quarantine WHERE memory_id = ?1",
                    params![id],
                )
                .map_err(|e| format!("delete quarantine {id}: {e}"))?
            } else {
                0
            };
            let updated = tx
                .execute(
                    "UPDATE memory_records SET embedding_status = 'pending' WHERE id = ?1 AND embedding_status = 'quarantined'",
                    params![id],
                )
                .map_err(|e| format!("restore memory_records {id}: {e}"))?;
            if deleted > 0 || updated > 0 {
                restored += 1;
            }
        }
        tx.commit()
            .map_err(|e| format!("commit restore quarantine tx: {e}"))?;
        Ok(restored)
    }

    /// Strictly read-only inspection of `vec-store.sqlite3` and `.xavier/code_graph.db`.
    pub fn inspect_pre_remediation(
        vec_store_path: &Path,
        code_graph_path: Option<&Path>,
        data_dir: Option<&Path>,
    ) -> Result<PreRemediationSnapshot, String> {
        let conn = open_readonly(vec_store_path)?;
        let memory_records_total = count_table(&conn, "memory_records")?;
        let memory_fts_total = count_table(&conn, "memory_fts")?;
        let quarantine_table_exists = table_exists(&conn, "memory_quarantine")?;
        let quarantined_rows = if quarantine_table_exists {
            count_table(&conn, "memory_quarantine")?
        } else {
            0
        };

        let mut missing_fts_ids = Vec::new();
        let mut missing_fts_count = 0usize;
        if table_exists(&conn, "memory_records")? && table_exists(&conn, "memory_fts")? {
            let (ids_query, count_query) = if quarantine_table_exists {
                (
                    "SELECT m.id FROM memory_records m \
                     WHERE m.id NOT IN (SELECT memory_id FROM memory_quarantine) \
                     AND m.embedding_status IS NOT 'quarantined' \
                     AND m.id NOT IN (SELECT id FROM memory_fts) \
                     LIMIT 64",
                    "SELECT COUNT(*) FROM memory_records m \
                     WHERE m.id NOT IN (SELECT memory_id FROM memory_quarantine) \
                     AND m.embedding_status IS NOT 'quarantined' \
                     AND m.id NOT IN (SELECT id FROM memory_fts)",
                )
            } else {
                (
                    "SELECT m.id FROM memory_records m \
                     WHERE m.embedding_status IS NOT 'quarantined' \
                     AND m.id NOT IN (SELECT id FROM memory_fts) \
                     LIMIT 64",
                    "SELECT COUNT(*) FROM memory_records m \
                     WHERE m.embedding_status IS NOT 'quarantined' \
                     AND m.id NOT IN (SELECT id FROM memory_fts)",
                )
            };
            if let Ok(mut stmt) = conn.prepare(ids_query) {
                if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                    for id in rows.flatten() {
                        missing_fts_ids.push(id);
                    }
                }
            }
            missing_fts_count = conn
                .query_row(count_query, [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize;
        }

        let embedded_768 = count_table(&conn, "memory_embeddings_768")?;
        let embedded_legacy = count_table(&conn, "memory_embeddings")?;

        let count_status = |st: &str| -> usize {
            conn.query_row(
                "SELECT COUNT(*) FROM memory_records WHERE embedding_status = ?1",
                params![st],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize
        };
        let status_completed = count_status("completed");
        let status_pending = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_records WHERE embedding_status = 'pending' OR embedding_status IS NULL",
                [],
                |r| r.get::<_, i64>(0),
            )
            .unwrap_or(0)
            .max(0) as usize;
        let status_retry = count_status("retry");

        let reconcilable_to_completed = if table_exists(&conn, "memory_embeddings_768")? {
            let sql = if quarantine_table_exists {
                "SELECT COUNT(*) FROM memory_records m \
                 WHERE COALESCE(m.embedding_status, '') != 'completed' \
                 AND m.embedding_status IS NOT 'quarantined' \
                 AND m.id NOT IN (SELECT memory_id FROM memory_quarantine) \
                 AND EXISTS (SELECT 1 FROM memory_embeddings_768 e WHERE e.id = m.id)"
            } else {
                "SELECT COUNT(*) FROM memory_records m \
                 WHERE COALESCE(m.embedding_status, '') != 'completed' \
                 AND m.embedding_status IS NOT 'quarantined' \
                 AND EXISTS (SELECT 1 FROM memory_embeddings_768 e WHERE e.id = m.id)"
            };
            conn.query_row(sql, [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize
        } else {
            0
        };

        let readable_est = memory_records_total.saturating_sub(quarantined_rows);
        let embedded_total = (embedded_768 + embedded_legacy).min(readable_est);
        let true_missing_readable = readable_est.saturating_sub(embedded_total);
        let planned_batches_256 = true_missing_readable.div_ceil(256);

        let entities_total = count_table(&conn, "entities")?;
        let memory_entities_total = count_table(&conn, "memory_entities")?;
        let relations_total = count_table(&conn, "relations")?;

        let (code_graph_symbols_total, code_graph_memory_symbol_links_total) =
            if let Some(cg_path) = code_graph_path {
                if cg_path.exists() {
                    let cg = open_readonly(cg_path)?;
                    (
                        count_table(&cg, "symbols")?,
                        count_table(&cg, "memory_symbol_links")?,
                    )
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };

        let mut orphan_empty_stores = Vec::new();
        if let Some(dir) = data_dir {
            for candidate in ["code_graph.db", "memory-store.sqlite3"] {
                let p = dir.join(candidate);
                if p.exists() && is_sqlite_store_empty(&p).unwrap_or(false) {
                    orphan_empty_stores.push(candidate.to_string());
                }
            }
        }

        Ok(PreRemediationSnapshot {
            memory_records_total,
            memory_fts_total,
            missing_fts_count,
            missing_fts_ids,
            quarantine_table_exists,
            quarantined_rows,
            embedding_summary: EmbeddingReconcileSummary {
                total_records: memory_records_total,
                quarantined_rows,
                embedded_768,
                embedded_legacy,
                status_completed,
                status_pending,
                status_retry,
                reconcilable_to_completed,
                true_missing_readable,
                planned_batches_256,
            },
            entities_total,
            memory_entities_total,
            relations_total,
            code_graph_symbols_total,
            code_graph_memory_symbol_links_total,
            orphan_empty_stores,
        })
    }

    fn is_sqlite_store_empty(path: &Path) -> Result<bool, String> {
        let conn = open_readonly(path)?;
        let mut stmt = conn
            .prepare(
                "SELECT name FROM sqlite_master WHERE type = 'table' \
                 AND name NOT LIKE 'sqlite_%' \
                 AND name NOT LIKE '%_fts%' \
                 AND name NOT IN ('schema_migrations', 'metadata', 'entity_graph_snapshots', 'maintenance_meta')",
            )
            .map_err(|e| format!("inspect empty store: {e}"))?;
        let tables: Vec<String> = stmt
            .query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("query tables: {e}"))?
            .filter_map(Result::ok)
            .collect();
        for t in tables {
            if count_table(&conn, &t)? > 0 {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// `REM-001` (P0): Synchronizes missing readable `memory_records` into `memory_fts`.
    pub fn apply_rem001_fts_sync(
        conn: &mut Connection,
        receipt: &BackupReceipt,
        dry_run: bool,
    ) -> Result<RemediationActionResult, String> {
        let q_exists = table_exists(conn, "memory_quarantine")?;
        let q_count = if q_exists {
            count_table(conn, "memory_quarantine")?
        } else {
            0
        };
        let missing_sql = if q_exists {
            "SELECT m.id, COALESCE(m.path, ''), COALESCE(m.content, ''), \
             length(COALESCE(m.encrypted_dek, X'')) > 0 FROM memory_records m \
             WHERE m.id NOT IN (SELECT memory_id FROM memory_quarantine) \
             AND m.id NOT IN (SELECT id FROM memory_fts)"
        } else {
            "SELECT m.id, COALESCE(m.path, ''), COALESCE(m.content, ''), \
             length(COALESCE(m.encrypted_dek, X'')) > 0 FROM memory_records m \
             WHERE m.id NOT IN (SELECT id FROM memory_fts)"
        };

        let missing: Vec<(String, String, String)> = {
            let mut stmt = conn
                .prepare(missing_sql)
                .map_err(|e| format!("REM-001 prepare: {e}"))?;
            let collected: Vec<_> = stmt
                .query_map([], |r| {
                    let encrypted: bool = r.get(3)?;
                    // Mirror at_rest::fts_rewrite: encrypted rows index path only,
                    // never the ciphertext stored in `content`.
                    let content = if encrypted { String::new() } else { r.get(2)? };
                    Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, content))
                })
                .map_err(|e| format!("REM-001 query: {e}"))?
                .filter_map(Result::ok)
                .collect();
            collected
        };

        if dry_run {
            return Ok(RemediationActionResult {
                step_code: RemediationStep::Rem001FtsSync.code().to_string(),
                dry_run: true,
                rows_inspected: missing.len(),
                rows_mutated: 0,
                rows_skipped_quarantined: q_count,
                notes: format!(
                    "Dry-run: {} readable rows missing from memory_fts",
                    missing.len()
                ),
            });
        }

        BackupGate::validate(receipt)?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("REM-001 begin tx: {e}"))?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT INTO memory_fts (id, path, content, code_tokens) VALUES (?1, ?2, ?3, '')",
                )
                .map_err(|e| format!("REM-001 insert prepare: {e}"))?;
            for (id, path, content) in &missing {
                stmt.execute(params![id, path, content])
                    .map_err(|e| format!("REM-001 insert {id}: {e}"))?;
                inserted += 1;
            }
        }
        tx.commit().map_err(|e| format!("REM-001 commit: {e}"))?;

        Ok(RemediationActionResult {
            step_code: RemediationStep::Rem001FtsSync.code().to_string(),
            dry_run: false,
            rows_inspected: missing.len(),
            rows_mutated: inserted,
            rows_skipped_quarantined: q_count,
            notes: format!("Synchronized {inserted} missing readable rows into memory_fts"),
        })
    }

    /// `REM-002` (P1): Reconciles `embedding_status` against existing vectors and marks
    /// quarantined rows as `'quarantined'` so embedding backfill never spins on locked rows.
    pub fn apply_rem002_embedding_reconcile(
        conn: &mut Connection,
        receipt: &BackupReceipt,
        dry_run: bool,
    ) -> Result<RemediationActionResult, String> {
        let q_exists = table_exists(conn, "memory_quarantine")?;
        let q_count = if q_exists {
            count_table(conn, "memory_quarantine")?
        } else {
            0
        };
        let has_768 = table_exists(conn, "memory_embeddings_768")?;

        let reconcilable: usize = if has_768 {
            let sql = if q_exists {
                "SELECT COUNT(*) FROM memory_records m \
                 WHERE COALESCE(m.embedding_status, '') != 'completed' \
                 AND m.embedding_status IS NOT 'quarantined' \
                 AND m.id NOT IN (SELECT memory_id FROM memory_quarantine) \
                 AND EXISTS (SELECT 1 FROM memory_embeddings_768 e WHERE e.id = m.id)"
            } else {
                "SELECT COUNT(*) FROM memory_records m \
                 WHERE COALESCE(m.embedding_status, '') != 'completed' \
                 AND m.embedding_status IS NOT 'quarantined' \
                 AND EXISTS (SELECT 1 FROM memory_embeddings_768 e WHERE e.id = m.id)"
            };
            conn.query_row(sql, [], |r| r.get::<_, i64>(0))
                .unwrap_or(0)
                .max(0) as usize
        } else {
            0
        };

        if dry_run {
            return Ok(RemediationActionResult {
                step_code: RemediationStep::Rem002EmbeddingReconcile.code().to_string(),
                dry_run: true,
                rows_inspected: reconcilable + q_count,
                rows_mutated: 0,
                rows_skipped_quarantined: q_count,
                notes: format!(
                    "Dry-run: {reconcilable} rows already have 768d vectors and can reconcile to completed; {q_count} quarantined rows excluded from backfill queue"
                ),
            });
        }

        BackupGate::validate(receipt)?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("REM-002 begin tx: {e}"))?;
        let mut mutated = 0usize;
        if has_768 {
            let update_sql = if q_exists {
                "UPDATE memory_records SET embedding_status = 'completed' \
                 WHERE COALESCE(embedding_status, '') != 'completed' \
                 AND embedding_status IS NOT 'quarantined' \
                 AND id NOT IN (SELECT memory_id FROM memory_quarantine) \
                 AND EXISTS (SELECT 1 FROM memory_embeddings_768 e WHERE e.id = memory_records.id)"
            } else {
                "UPDATE memory_records SET embedding_status = 'completed' \
                 WHERE COALESCE(embedding_status, '') != 'completed' \
                 AND embedding_status IS NOT 'quarantined' \
                 AND EXISTS (SELECT 1 FROM memory_embeddings_768 e WHERE e.id = memory_records.id)"
            };
            mutated += tx
                .execute(update_sql, [])
                .map_err(|e| format!("REM-002 update completed: {e}"))?;
        }
        if q_exists {
            mutated += tx
                .execute(
                    "UPDATE memory_records SET embedding_status = 'quarantined' \
                     WHERE id IN (SELECT memory_id FROM memory_quarantine) \
                     AND COALESCE(embedding_status, '') != 'quarantined'",
                    [],
                )
                .map_err(|e| format!("REM-002 mark quarantined: {e}"))?;
        }
        tx.commit().map_err(|e| format!("REM-002 commit: {e}"))?;

        Ok(RemediationActionResult {
            step_code: RemediationStep::Rem002EmbeddingReconcile.code().to_string(),
            dry_run: false,
            rows_inspected: reconcilable + q_count,
            rows_mutated: mutated,
            rows_skipped_quarantined: q_count,
            notes: format!(
                "Reconciled embedding_status on {mutated} rows (quarantined rows excluded from backfill)"
            ),
        })
    }

    /// `REM-003` (P2): Rebuilds `memory_entities` links from public readable memories
    /// against known `entities`, strictly excluding `memory_quarantine`. The table is
    /// in clear, so private memories are never linked (same rule as the write path).
    pub fn apply_rem003_entity_links<D: RecordDecryptor>(
        conn: &mut Connection,
        decryptor: &D,
        receipt: &BackupReceipt,
        dry_run: bool,
        max_links_per_memory: usize,
    ) -> Result<RemediationActionResult, String> {
        let q_filter = load_quarantine_filter(conn)?;
        let entities: Vec<(String, String)> = {
            let mut stmt = conn
                .prepare("SELECT id, name FROM entities WHERE length(name) >= 4")
                .map_err(|e| format!("REM-003 entities: {e}"))?;
            let collected: Vec<_> = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
                .map_err(|e| format!("REM-003 entities query: {e}"))?
                .filter_map(Result::ok)
                .collect();
            collected
        };

        let mut entity_map: HashMap<String, String> = HashMap::with_capacity(entities.len());
        for (eid, name) in entities {
            entity_map.entry(name.to_ascii_lowercase()).or_insert(eid);
        }

        let rows: Vec<RawMemoryRow> = {
            let mut stmt = conn
                .prepare("SELECT id, COALESCE(workspace_id, 'default'), COALESCE(content, '') FROM memory_records")
                .map_err(|e| format!("REM-003 records: {e}"))?;
            let collected: Vec<_> = stmt
                .query_map([], |r| {
                    Ok(RawMemoryRow {
                        id: r.get(0)?,
                        space_id: r.get(1)?,
                        content: r.get(2)?,
                        metadata: None,
                        encrypted_dek: None,
                        created_at: None,
                    })
                })
                .map_err(|e| format!("REM-003 records query: {e}"))?
                .filter_map(Result::ok)
                .collect();
            collected
        };

        let mut pending_links: Vec<(String, String, String)> = Vec::new();
        let mut skipped_q = 0usize;
        let mut skipped_private = 0usize;
        for row in &rows {
            if q_filter.is_quarantined(&row.id) {
                skipped_q += 1;
                continue;
            }
            if let DecryptOutcome::Plaintext {
                content, public, ..
            } = decryptor.decrypt_row(row)
            {
                if !public {
                    skipped_private += 1;
                    continue;
                }
                let mut seen: BTreeSet<String> = BTreeSet::new();
                for token in
                    content.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                {
                    if token.len() < 4 {
                        continue;
                    }
                    if let Some(eid) = entity_map.get(&token.to_ascii_lowercase()) {
                        if seen.insert(eid.clone()) {
                            pending_links.push((row.id.clone(), row.space_id.clone(), eid.clone()));
                            if seen.len() >= max_links_per_memory {
                                break;
                            }
                        }
                    }
                }
            } else {
                skipped_q += 1;
            }
        }

        if dry_run {
            return Ok(RemediationActionResult {
                step_code: RemediationStep::Rem003EntityGraphRebuild.code().to_string(),
                dry_run: true,
                rows_inspected: rows.len(),
                rows_mutated: 0,
                rows_skipped_quarantined: skipped_q,
                notes: format!(
                    "Dry-run: {} memory_entities links ready to upsert across {} public rows ({skipped_private} private rows skipped)",
                    pending_links.len(),
                    rows.len().saturating_sub(skipped_q + skipped_private)
                ),
            });
        }

        BackupGate::validate(receipt)?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("REM-003 begin tx: {e}"))?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR IGNORE INTO memory_entities (id, workspace_id, memory_id, entity_id, relation_type) \
                     VALUES (?1, ?2, ?3, ?4, 'mentions')",
                )
                .map_err(|e| format!("REM-003 insert prepare: {e}"))?;
            for (mid, ws, eid) in &pending_links {
                let link_id = format!("rem003:{mid}:{eid}");
                inserted += stmt
                    .execute(params![link_id, ws, mid, eid])
                    .map_err(|e| format!("REM-003 insert ({mid},{eid}): {e}"))?;
            }
        }
        tx.commit().map_err(|e| format!("REM-003 commit: {e}"))?;

        Ok(RemediationActionResult {
            step_code: RemediationStep::Rem003EntityGraphRebuild.code().to_string(),
            dry_run: false,
            rows_inspected: rows.len(),
            rows_mutated: inserted,
            rows_skipped_quarantined: skipped_q,
            notes: format!(
                "Upserted {inserted} new memory_entities links ({skipped_private} private rows skipped)"
            ),
        })
    }

    /// `code_graph.db` empties `memory_symbol_links` when it opens with more rows.
    const MAX_SYMBOL_LINKS: usize = 100_000;

    /// `REM-004` (P2): Links public readable memories to indexed symbols in
    /// `.xavier/code_graph.db` (`memory_symbol_links`), a table in clear.
    pub fn apply_rem004_code_graph_links<D: RecordDecryptor>(
        vec_conn: &Connection,
        code_graph_conn: &mut Connection,
        decryptor: &D,
        receipt: &BackupReceipt,
        dry_run: bool,
        max_links_per_memory: usize,
    ) -> Result<RemediationActionResult, String> {
        let q_filter = load_quarantine_filter(vec_conn)?;
        let mut symbol_index: HashMap<String, Vec<SymbolCandidate>> = HashMap::new();
        {
            let mut stmt = code_graph_conn
                .prepare("SELECT name, name, COALESCE(file_path, '') FROM symbols WHERE length(name) >= 4")
                .map_err(|e| format!("REM-004 symbols: {e}"))?;
            let rows = stmt
                .query_map([], |r| {
                    Ok(SymbolCandidate {
                        symbol_id: r.get(0)?,
                        name: r.get(1)?,
                        file_path: r.get(2)?,
                    })
                })
                .map_err(|e| format!("REM-004 symbols query: {e}"))?;
            for cand in rows.flatten() {
                symbol_index
                    .entry(cand.name.clone())
                    .or_default()
                    .push(cand);
            }
        }

        let mem_rows: Vec<RawMemoryRow> = {
            let mut stmt = vec_conn
                .prepare("SELECT id, COALESCE(workspace_id, 'default'), COALESCE(content, '') FROM memory_records")
                .map_err(|e| format!("REM-004 memory_records: {e}"))?;
            let collected: Vec<_> = stmt
                .query_map([], |r| {
                    Ok(RawMemoryRow {
                        id: r.get(0)?,
                        space_id: r.get(1)?,
                        content: r.get(2)?,
                        metadata: None,
                        encrypted_dek: None,
                        created_at: None,
                    })
                })
                .map_err(|e| format!("REM-004 memory query: {e}"))?
                .filter_map(Result::ok)
                .collect();
            collected
        };

        let mut all_links = Vec::new();
        let mut skipped_q = 0usize;
        let mut skipped_private = 0usize;
        for row in &mem_rows {
            if q_filter.is_quarantined(&row.id) {
                skipped_q += 1;
                continue;
            }
            if let DecryptOutcome::Plaintext {
                content, public, ..
            } = decryptor.decrypt_row(row)
            {
                if !public {
                    skipped_private += 1;
                    continue;
                }
                let matched =
                    match_memory_to_symbols(&row.id, &content, &symbol_index, max_links_per_memory);
                all_links.extend(matched);
            } else {
                skipped_q += 1;
            }
        }

        if dry_run {
            return Ok(RemediationActionResult {
                step_code: RemediationStep::Rem004CodeGraphSymbolLinks
                    .code()
                    .to_string(),
                dry_run: true,
                rows_inspected: mem_rows.len(),
                rows_mutated: 0,
                rows_skipped_quarantined: skipped_q,
                notes: format!(
                    "Dry-run: {} memory_symbol_links matched across {} unique symbols ({skipped_private} private rows skipped)",
                    all_links.len(),
                    symbol_index.len()
                ),
            });
        }

        if all_links.len() > MAX_SYMBOL_LINKS {
            return Err(format!(
                "REM-004 refused: {} links exceed the {MAX_SYMBOL_LINKS} the code graph keeps; lower --max-links-per-memory",
                all_links.len()
            ));
        }
        BackupGate::validate(receipt)?;
        let tx = code_graph_conn
            .transaction()
            .map_err(|e| format!("REM-004 begin tx: {e}"))?;
        let mut inserted = 0usize;
        {
            let mut stmt = tx
                .prepare(
                    "INSERT OR IGNORE INTO memory_symbol_links (memory_id, symbol_id, confidence) VALUES (?1, ?2, ?3)",
                )
                .map_err(|e| format!("REM-004 insert prepare: {e}"))?;
            for link in &all_links {
                inserted += stmt
                    .execute(params![
                        link.memory_id,
                        link.symbol_id,
                        f64::from(link.confidence_bps) / 10_000.0
                    ])
                    .map_err(|e| format!("REM-004 insert {}: {e}", link.memory_id))?;
            }
        }
        tx.commit().map_err(|e| format!("REM-004 commit: {e}"))?;

        Ok(RemediationActionResult {
            step_code: RemediationStep::Rem004CodeGraphSymbolLinks
                .code()
                .to_string(),
            dry_run: false,
            rows_inspected: mem_rows.len(),
            rows_mutated: inserted,
            rows_skipped_quarantined: skipped_q,
            notes: format!(
                "Inserted {inserted} memory_symbol_links into code_graph.db ({skipped_private} private rows skipped)"
            ),
        })
    }

    /// `REM-005` (P3): Archives verified-empty legacy stores (`code_graph.db`,
    /// `memory-store.sqlite3`) from `data_dir` into `archive_dir` without deletion.
    pub fn apply_rem005_archive_empty_stores(
        data_dir: &Path,
        archive_dir: &Path,
        receipt: &BackupReceipt,
        dry_run: bool,
    ) -> Result<RemediationActionResult, String> {
        let targets = ["code_graph.db", "memory-store.sqlite3"];
        let mut eligible = Vec::new();
        for name in targets {
            let p = data_dir.join(name);
            if p.exists() && is_sqlite_store_empty(&p)? {
                eligible.push(name);
            }
        }

        if dry_run {
            return Ok(RemediationActionResult {
                step_code: RemediationStep::Rem005ArchiveEmptyStores.code().to_string(),
                dry_run: true,
                rows_inspected: targets.len(),
                rows_mutated: 0,
                rows_skipped_quarantined: 0,
                notes: format!("Dry-run: verified-empty stores eligible for archive: {eligible:?}"),
            });
        }

        BackupGate::validate(receipt)?;
        std::fs::create_dir_all(archive_dir)
            .map_err(|e| format!("REM-005 create archive dir: {e}"))?;
        let mut moved = 0usize;
        for name in &eligible {
            let src = data_dir.join(name);
            let dst = archive_dir.join(name);
            std::fs::rename(&src, &dst)
                .map_err(|e| format!("REM-005 archive {}: {e}", src.display()))?;
            moved += 1;
        }

        Ok(RemediationActionResult {
            step_code: RemediationStep::Rem005ArchiveEmptyStores.code().to_string(),
            dry_run: false,
            rows_inspected: targets.len(),
            rows_mutated: moved,
            rows_skipped_quarantined: 0,
            notes: format!(
                "Archived {moved} verified-empty stores into {}",
                archive_dir.display()
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid_receipt() -> BackupReceipt {
        BackupReceipt {
            created_at_utc: "2026-12-20T20:30:00Z".to_string(),
            source_path: "data/vec-store.sqlite3".to_string(),
            backup_path: "backups/vec-store.sqlite3".to_string(),
            sha256: "a".repeat(64),
            bytes: 4096,
            quick_check_ok: true,
            mode: "vacuum_into".to_string(),
        }
    }

    #[test]
    fn quarantine_filter_excludes_unreadable_and_redacts_secrets() {
        let filter = QuarantineFilter::from_ids(vec!["m-bad-1".to_string()]);
        assert!(filter.is_quarantined("m-bad-1"));
        assert!(!filter.is_quarantined("m-ok-1"));
        assert!(QuarantineFilter::sql_not_in_quarantine("m").contains("memory_quarantine"));

        let redacted = redact_sensitive_excerpt(
            "Clave sk-live-9876543210abcdef y correo dev@swal.network en despliegue",
            120,
        );
        assert!(!redacted.contains("sk-live-"));
        assert!(!redacted.contains("dev@swal.network"));
        assert!(redacted.contains("[REDACTED]"));
    }

    #[test]
    fn live_semantic_auditor_extracts_claims_contradictions_and_duplicates_in_ram() {
        let rows = vec![
            RawMemoryRow {
                id: "m1".to_string(),
                space_id: "default".to_string(),
                content: "release_policy: v1-audit only\nArquitectura ADR-055".to_string(),
                metadata: None,
                encrypted_dek: None,
                created_at: None,
            },
            RawMemoryRow {
                id: "m2".to_string(),
                space_id: "default".to_string(),
                content: "release_policy: v1-all unverified\nCargo build".to_string(),
                metadata: None,
                encrypted_dek: None,
                created_at: None,
            },
            RawMemoryRow {
                id: "m3".to_string(),
                space_id: "default".to_string(),
                content: "release_policy: v1-audit only\nArquitectura ADR-055".to_string(),
                metadata: None,
                encrypted_dek: None,
                created_at: None,
            },
            RawMemoryRow {
                id: "m-locked".to_string(),
                space_id: "agent:hermes".to_string(),
                content: "LOCKED_PLACEHOLDER".to_string(),
                metadata: None,
                encrypted_dek: None,
                created_at: None,
            },
            RawMemoryRow {
                id: "m-preq".to_string(),
                space_id: "default".to_string(),
                content: "should be skipped".to_string(),
                metadata: None,
                encrypted_dek: None,
                created_at: None,
            },
        ];

        let filter = QuarantineFilter::from_ids(vec!["m-preq".to_string()]);
        let auditor = LiveSemanticAuditor::new(LiveSemanticConfig {
            batch_size: 2,
            ..LiveSemanticConfig::default()
        });
        let (report, newly_q) =
            auditor.audit_rows(&rows, &PlaintextDecryptor, &filter, "2026-12-20T20:30:00Z");

        assert_eq!(report.total_records_seen, 5);
        assert_eq!(report.skipped_pre_quarantined, 1);
        assert_eq!(report.newly_quarantined, 1);
        assert_eq!(newly_q[0].memory_id, "m-locked");
        assert_eq!(report.readable_audited, 3);
        assert_eq!(report.exact_duplicate_groups, 1);
        assert_eq!(report.exact_duplicate_rows, 1);
        assert_eq!(report.contradictions_count, 1);
        assert_eq!(report.contradictions[0].subject, "release_policy");
        assert!(report.deterministic_fingerprint.starts_with("fnv1a128:"));
    }

    #[test]
    fn backup_gate_rejects_unverified_receipt_and_accepts_valid_sha256() {
        let mut bad = valid_receipt();
        bad.quick_check_ok = false;
        assert!(BackupGate::validate(&bad).is_err());

        let mut bad_hash = valid_receipt();
        bad_hash.sha256 = "short".to_string();
        assert!(BackupGate::validate(&bad_hash).is_err());

        assert!(BackupGate::validate(&valid_receipt()).is_ok());
    }

    #[test]
    fn symbol_matcher_links_identifiers_without_noise() {
        let mut index: HashMap<String, Vec<SymbolCandidate>> = HashMap::new();
        index.insert(
            "decrypt_with_resolved_key".to_string(),
            vec![SymbolCandidate {
                symbol_id: "sym-1".to_string(),
                name: "decrypt_with_resolved_key".to_string(),
                file_path: "src/memory/sqlite_vec_store/at_rest.rs".to_string(),
            }],
        );
        index.insert(
            "config".to_string(),
            vec![SymbolCandidate {
                symbol_id: "sym-noise".to_string(),
                name: "config".to_string(),
                file_path: "src/config.rs".to_string(),
            }],
        );
        let links = match_memory_to_symbols(
            "m-42",
            "Usar decrypt_with_resolved_key para auditar config en RAM (true, self, data)",
            &index,
            8,
        );
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].symbol_id, "sym-1");
        assert_eq!(links[0].confidence_bps, 9200);

        // Ordinary words are prose even when a symbol has that name.
        for word in ["Session", "transfer", "Xavier", "_private"] {
            let index = HashMap::from([(
                word.to_string(),
                vec![SymbolCandidate {
                    symbol_id: word.to_string(),
                    name: word.to_string(),
                    file_path: "src/x.rs".to_string(),
                }],
            )]);
            assert!(
                match_memory_to_symbols("m", &format!("the {word} ended"), &index, 8).is_empty(),
                "{word}"
            );
        }
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn rem001_never_indexes_ciphertext_for_encrypted_rows() {
        let mut conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, path TEXT, content TEXT, encrypted_dek BLOB);
            CREATE TABLE memory_fts (id TEXT, path TEXT, content TEXT, code_tokens TEXT);
            INSERT INTO memory_records VALUES ('enc', 'notes/a', 'deadbeefcafe', X'58524B3100');
            INSERT INTO memory_records VALUES ('plain', 'notes/b', 'hello world', NULL);
            "#,
        )
        .expect("fixture");
        let r = sqlite_exec::apply_rem001_fts_sync(&mut conn, &valid_receipt(), false)
            .expect("REM-001");
        assert_eq!(r.rows_mutated, 2);
        let enc: (String, String) = conn
            .query_row(
                "SELECT path, content FROM memory_fts WHERE id = 'enc'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .expect("enc row");
        assert_eq!(enc, ("notes/a".to_string(), String::new()));
        let plain: String = conn
            .query_row(
                "SELECT content FROM memory_fts WHERE id = 'plain'",
                [],
                |r| r.get(0),
            )
            .expect("plain row");
        assert_eq!(plain, "hello world");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn sqlite_end_to_end_quarantine_and_rem001_to_rem004_on_fixture() {
        use sqlite_exec::*;

        let mut vec_conn = rusqlite::Connection::open_in_memory().expect("open vec fixture");
        vec_conn
            .execute_batch(
                r#"
                CREATE TABLE memory_records (
                    id TEXT PRIMARY KEY,
                    workspace_id TEXT,
                    content TEXT,
                    embedding_status TEXT,
                    path TEXT,
                    encrypted_dek BLOB
                );
                CREATE TABLE memory_fts (
                    id TEXT,
                    path TEXT,
                    content TEXT,
                    code_tokens TEXT
                );
                CREATE TABLE memory_embeddings_768 (
                    id TEXT PRIMARY KEY
                );
                CREATE TABLE entities (
                    id TEXT PRIMARY KEY,
                    name TEXT
                );
                CREATE TABLE memory_entities (
                    id TEXT PRIMARY KEY,
                    workspace_id TEXT NOT NULL,
                    memory_id TEXT NOT NULL,
                    entity_id TEXT NOT NULL,
                    relation_type TEXT
                );
                INSERT INTO memory_records VALUES ('m1', 'default', 'Xavier uses decrypt_with_resolved_key in Rust', 'retry', 'p1', NULL);
                INSERT INTO memory_records VALUES ('m2', 'default', 'Missing from FTS index', 'pending', 'p2', NULL);
                INSERT INTO memory_records VALUES ('m4', 'default', 'PRIVATE_FIXTURE Xavier decrypt_with_resolved_key', 'pending', 'p4', NULL);
                INSERT INTO memory_fts VALUES ('m4', 'p4', '', '');
                INSERT INTO memory_records VALUES ('m3', 'agent:hermes', 'LOCKED_PLACEHOLDER', 'retry', 'p3', NULL);
                INSERT INTO memory_fts VALUES ('m1', 'p1', 'Xavier uses decrypt_with_resolved_key in Rust', '');
                INSERT INTO memory_embeddings_768 VALUES ('m1');
                INSERT INTO entities VALUES ('e1', 'Xavier');
                "#,
            )
            .expect("seed vec fixture");

        let mut cg_conn = rusqlite::Connection::open_in_memory().expect("open cg fixture");
        cg_conn
            .execute_batch(
                r#"
                CREATE TABLE symbols (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, file_path TEXT);
                CREATE TABLE memory_symbol_links (
                    memory_id TEXT,
                    symbol_id TEXT,
                    confidence REAL NOT NULL DEFAULT 1.0,
                    PRIMARY KEY (memory_id, symbol_id)
                );
                INSERT INTO symbols VALUES (1, 'decrypt_with_resolved_key', 'src/memory/sqlite_vec_store/at_rest.rs');
                "#,
            )
            .expect("seed cg fixture");

        let receipt = valid_receipt();
        let q_entries = vec![QuarantineEntry {
            memory_id: "m3".to_string(),
            space_id: "agent:hermes".to_string(),
            reason: QuarantineReason::DekUnwrapFailed,
            key_fingerprint: None,
            detected_at_utc: "2026-12-20T20:30:00Z".to_string(),
            quarantine_epoch: 1,
            restorable: true,
        }];
        let q_ins = apply_quarantine_entries(&mut vec_conn, &q_entries, &receipt, false)
            .expect("apply quarantine");
        assert_eq!(q_ins, 1);
        let m3_status: String = vec_conn
            .query_row(
                "SELECT embedding_status FROM memory_records WHERE id = 'm3'",
                [],
                |r| r.get(0),
            )
            .expect("m3 status");
        assert_eq!(m3_status, "quarantined");

        let r1 = apply_rem001_fts_sync(&mut vec_conn, &receipt, false).expect("REM-001");
        assert_eq!(r1.rows_mutated, 1);
        assert_eq!(r1.rows_skipped_quarantined, 1);

        let r2 = apply_rem002_embedding_reconcile(&mut vec_conn, &receipt, false).expect("REM-002");
        assert_eq!(r2.rows_mutated, 1);

        let r3 = apply_rem003_entity_links(&mut vec_conn, &PlaintextDecryptor, &receipt, false, 16)
            .expect("REM-003");
        assert_eq!(r3.rows_mutated, 1);
        assert_eq!(r3.rows_skipped_quarantined, 1);

        let r4 = apply_rem004_code_graph_links(
            &vec_conn,
            &mut cg_conn,
            &PlaintextDecryptor,
            &receipt,
            false,
            16,
        )
        .expect("REM-004");
        assert_eq!(r4.rows_mutated, 1);
        assert_eq!(r4.rows_skipped_quarantined, 1);
    }

    #[cfg(feature = "sqlite")]
    fn sha256_file_hex(path: &std::path::Path) -> String {
        use sha2::{Digest, Sha256};
        use std::fmt::Write as _;
        let bytes = std::fs::read(path).expect("read file for sha256");
        let digest = Sha256::digest(&bytes);
        let mut out = String::with_capacity(64);
        for &b in &digest[..] {
            let _ = write!(&mut out, "{b:02x}");
        }
        out
    }

    #[cfg(feature = "sqlite")]
    fn make_valid_backup_fixture(
        dir: &std::path::Path,
        now: jiff::Timestamp,
    ) -> (std::path::PathBuf, BackupReceipt) {
        let source = dir.join("vec-store.sqlite3");
        let backup = dir.join("vec-store.backup.sqlite3");
        for p in [&source, &backup] {
            let conn = rusqlite::Connection::open(p).expect("create sqlite fixture");
            conn.execute_batch(
                "CREATE TABLE t (id INTEGER PRIMARY KEY); INSERT INTO t VALUES (1);",
            )
            .expect("seed sqlite fixture");
        }
        let bytes = std::fs::metadata(&backup).expect("backup meta").len();
        let sha256 = sha256_file_hex(&backup);
        let receipt = BackupReceipt {
            created_at_utc: now.to_string(),
            source_path: source.to_string_lossy().into_owned(),
            backup_path: backup.to_string_lossy().into_owned(),
            sha256,
            bytes,
            quick_check_ok: true,
            mode: "vacuum_into".to_string(),
        };
        (source, receipt)
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_valid_receipt_passes() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, receipt) = make_valid_backup_fixture(dir.path(), now);
        assert!(BackupGate::verify_on_disk(&receipt, &source, now).is_ok());
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_missing_backup_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, receipt) = make_valid_backup_fixture(dir.path(), now);
        std::fs::remove_file(&receipt.backup_path).expect("remove backup");
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_sha256_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, mut receipt) = make_valid_backup_fixture(dir.path(), now);
        let flipped = if receipt.sha256.starts_with('0') {
            '1'
        } else {
            '0'
        };
        receipt.sha256.replace_range(0..1, &flipped.to_string());
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_size_mismatch() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, mut receipt) = make_valid_backup_fixture(dir.path(), now);
        receipt.bytes += 1;
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_wrong_source_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (_source, receipt) = make_valid_backup_fixture(dir.path(), now);
        let other_source = dir.path().join("other.sqlite3");
        rusqlite::Connection::open(&other_source).expect("create other source");
        let err = BackupGate::verify_on_disk(&receipt, &other_source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_backup_same_as_source() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, mut receipt) = make_valid_backup_fixture(dir.path(), now);
        receipt.backup_path = source.to_string_lossy().into_owned();
        receipt.bytes = std::fs::metadata(&source).expect("source meta").len();
        receipt.sha256 = sha256_file_hex(&source);
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_stale_receipt_over_24h() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, mut receipt) = make_valid_backup_fixture(dir.path(), now);
        let stale = jiff::Timestamp::from_second(now.as_second() - 25 * 60 * 60).unwrap();
        receipt.created_at_utc = stale.to_string();
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_future_timestamp() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, mut receipt) = make_valid_backup_fixture(dir.path(), now);
        let future = jiff::Timestamp::from_second(now.as_second() + 10 * 60).unwrap();
        receipt.created_at_utc = future.to_string();
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn backup_gate_rejects_non_sqlite_file_with_valid_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let now = jiff::Timestamp::now();
        let (source, mut receipt) = make_valid_backup_fixture(dir.path(), now);
        let fake_backup = dir.path().join("not_sqlite.bin");
        std::fs::write(
            &fake_backup,
            b"plain text, definitely not a sqlite database",
        )
        .unwrap();
        receipt.backup_path = fake_backup.to_string_lossy().into_owned();
        receipt.bytes = std::fs::metadata(&fake_backup).unwrap().len();
        receipt.sha256 = sha256_file_hex(&fake_backup);
        let err = BackupGate::verify_on_disk(&receipt, &source, now).unwrap_err();
        assert!(err.starts_with("BackupGate rejected:"), "{err}");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_missing_fts_count_excludes_quarantined() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vec-store.sqlite3");
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, workspace_id TEXT, content TEXT, embedding_status TEXT, path TEXT);
            CREATE TABLE memory_fts (id TEXT, path TEXT, content TEXT, code_tokens TEXT);
            CREATE TABLE memory_quarantine (memory_id TEXT PRIMARY KEY, space_id TEXT, reason TEXT, detected_at_utc TEXT);
            INSERT INTO memory_records VALUES ('m1', 'ws', 'indexed', 'completed', 'p1');
            INSERT INTO memory_records VALUES ('m2', 'ws', 'missing readable', 'pending', 'p2');
            INSERT INTO memory_records VALUES ('m3', 'ws', 'LOCKED', 'quarantined', 'p3');
            INSERT INTO memory_fts VALUES ('m1', 'p1', 'indexed', '');
            INSERT INTO memory_quarantine VALUES ('m3', 'ws', 'dek_unwrap_failed', '2026-12-22T00:00:00Z');
            "#,
        )
        .expect("seed");
        drop(conn);

        let snap = sqlite_exec::inspect_pre_remediation(&db_path, None, None).expect("inspect");
        assert_eq!(snap.missing_fts_count, 1);
        assert_eq!(snap.missing_fts_ids, vec!["m2".to_string()]);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_status_pending_counts_null() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vec-store.sqlite3");
        let conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, workspace_id TEXT, content TEXT, embedding_status TEXT, path TEXT);
            INSERT INTO memory_records VALUES ('m1', 'ws', 'a', 'pending', 'p1');
            INSERT INTO memory_records VALUES ('m2', 'ws', 'b', NULL, 'p2');
            INSERT INTO memory_records VALUES ('m3', 'ws', 'c', 'completed', 'p3');
            INSERT INTO memory_records VALUES ('m4', 'ws', 'd', 'quarantined', 'p4');
            "#,
        )
        .expect("seed");
        drop(conn);

        let snap = sqlite_exec::inspect_pre_remediation(&db_path, None, None).expect("inspect");
        assert_eq!(snap.embedding_summary.status_pending, 2);
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_rem002_excludes_quarantined_from_reconcilable_and_update() {
        let dir = tempfile::tempdir().expect("tempdir");
        let db_path = dir.path().join("vec-store.sqlite3");
        let mut conn = rusqlite::Connection::open(&db_path).expect("open db");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, workspace_id TEXT, content TEXT, embedding_status TEXT, path TEXT);
            CREATE TABLE memory_embeddings_768 (id TEXT PRIMARY KEY);
            CREATE TABLE memory_quarantine (memory_id TEXT PRIMARY KEY, space_id TEXT, reason TEXT, detected_at_utc TEXT);
            INSERT INTO memory_records VALUES ('m1', 'ws', 'readable', 'pending', 'p1');
            INSERT INTO memory_records VALUES ('m2', 'ws', 'locked', 'quarantined', 'p2');
            INSERT INTO memory_embeddings_768 VALUES ('m1');
            INSERT INTO memory_embeddings_768 VALUES ('m2');
            INSERT INTO memory_quarantine VALUES ('m2', 'ws', 'dek_unwrap_failed', '2026-12-22T00:00:00Z');
            "#,
        )
        .expect("seed");

        let snap = sqlite_exec::inspect_pre_remediation(&db_path, None, None).expect("inspect");
        assert_eq!(snap.embedding_summary.reconcilable_to_completed, 1);

        let dry = sqlite_exec::apply_rem002_embedding_reconcile(&mut conn, &valid_receipt(), true)
            .expect("dry-run");
        assert_eq!(dry.rows_inspected, 2);
        assert!(dry.notes.contains("1 rows already have 768d vectors"));

        let applied =
            sqlite_exec::apply_rem002_embedding_reconcile(&mut conn, &valid_receipt(), false)
                .expect("apply");
        assert_eq!(applied.rows_mutated, 1);
        let m1_status: String = conn
            .query_row(
                "SELECT embedding_status FROM memory_records WHERE id = 'm1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let m2_status: String = conn
            .query_row(
                "SELECT embedding_status FROM memory_records WHERE id = 'm2'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(m1_status, "completed");
        assert_eq!(m2_status, "quarantined");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_restore_quarantine_entries_dry_run_and_apply() {
        let mut conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, embedding_status TEXT, embedding_attempts INTEGER);
            CREATE TABLE memory_quarantine (memory_id TEXT PRIMARY KEY, space_id TEXT, reason TEXT, detected_at_utc TEXT);
            INSERT INTO memory_records VALUES ('m1', 'quarantined', 3);
            INSERT INTO memory_records VALUES ('m2', 'completed', 0);
            INSERT INTO memory_quarantine VALUES ('m1', 'ws', 'dek_unwrap_failed', '2026-12-22T00:00:00Z');
            "#,
        )
        .expect("seed");

        let ids = vec!["m1".to_string(), "m2".to_string()];
        let dry = sqlite_exec::restore_quarantine_entries(&mut conn, &ids, &valid_receipt(), true)
            .expect("dry-run");
        assert_eq!(dry, 1);
        let still_q: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_quarantine WHERE memory_id = 'm1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(still_q, 1, "dry-run must not mutate memory_quarantine");

        let applied =
            sqlite_exec::restore_quarantine_entries(&mut conn, &ids, &valid_receipt(), false)
                .expect("apply");
        assert_eq!(applied, 1);
        let q_after: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM memory_quarantine WHERE memory_id = 'm1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(q_after, 0);
        let (status, attempts): (String, i64) = conn
            .query_row(
                "SELECT embedding_status, embedding_attempts FROM memory_records WHERE id = 'm1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "pending");
        assert_eq!(attempts, 3, "embedding_attempts must remain untouched");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_restore_rejects_invalid_receipt_without_mutating() {
        let mut conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, embedding_status TEXT);
            CREATE TABLE memory_quarantine (memory_id TEXT PRIMARY KEY);
            INSERT INTO memory_records VALUES ('m1', 'quarantined');
            INSERT INTO memory_quarantine VALUES ('m1');
            "#,
        )
        .expect("seed");
        let mut receipt = valid_receipt();
        receipt.quick_check_ok = false;

        let res = sqlite_exec::restore_quarantine_entries(
            &mut conn,
            &["m1".to_string()],
            &receipt,
            false,
        );
        assert!(res.is_err());
        let (status, entries): (String, i64) = conn
            .query_row(
                "SELECT embedding_status, (SELECT COUNT(*) FROM memory_quarantine) \
                 FROM memory_records WHERE id = 'm1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!((status.as_str(), entries), ("quarantined", 1));
    }

    /// One readable row plus `m2`, which has a 768d vector and the given quarantine signals.
    #[cfg(feature = "sqlite")]
    fn rem002_fixture(m2_status: &str, m2_in_table: bool) -> rusqlite::Connection {
        let conn = rusqlite::Connection::open_in_memory().expect("open");
        conn.execute_batch(
            r#"
            CREATE TABLE memory_records (id TEXT PRIMARY KEY, embedding_status TEXT);
            CREATE TABLE memory_embeddings_768 (id TEXT PRIMARY KEY);
            CREATE TABLE memory_quarantine (memory_id TEXT PRIMARY KEY);
            INSERT INTO memory_records VALUES ('m1', 'pending');
            INSERT INTO memory_embeddings_768 VALUES ('m1'), ('m2');
            "#,
        )
        .expect("seed");
        conn.execute("INSERT INTO memory_records VALUES ('m2', ?1)", [m2_status])
            .expect("seed m2");
        if m2_in_table {
            conn.execute("INSERT INTO memory_quarantine VALUES ('m2')", [])
                .expect("seed quarantine");
        }
        conn
    }

    #[cfg(feature = "sqlite")]
    fn status_of(conn: &rusqlite::Connection, id: &str) -> String {
        conn.query_row(
            "SELECT embedding_status FROM memory_records WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .expect("status")
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_rem002_skips_row_quarantined_by_status_only() {
        let mut conn = rem002_fixture("quarantined", false);
        let dry = sqlite_exec::apply_rem002_embedding_reconcile(&mut conn, &valid_receipt(), true)
            .expect("dry-run");
        assert_eq!(dry.rows_inspected, 1);
        let res = sqlite_exec::apply_rem002_embedding_reconcile(&mut conn, &valid_receipt(), false)
            .expect("apply");
        assert_eq!(res.rows_mutated, 1);
        assert_eq!(status_of(&conn, "m1"), "completed");
        assert_eq!(status_of(&conn, "m2"), "quarantined");
    }

    #[cfg(feature = "sqlite")]
    #[test]
    fn remediate_rem002_marks_row_quarantined_by_table_only() {
        let mut conn = rem002_fixture("pending", true);
        let dry = sqlite_exec::apply_rem002_embedding_reconcile(&mut conn, &valid_receipt(), true)
            .expect("dry-run");
        // One reconcilable row plus the quarantined one, never counted twice.
        assert_eq!(dry.rows_inspected, 2);
        // m1 -> completed, m2 -> quarantined; m2 must not pass through completed.
        let res = sqlite_exec::apply_rem002_embedding_reconcile(&mut conn, &valid_receipt(), false)
            .expect("apply");
        assert_eq!(res.rows_mutated, 2);
        assert_eq!(status_of(&conn, "m1"), "completed");
        assert_eq!(status_of(&conn, "m2"), "quarantined");
    }
}
