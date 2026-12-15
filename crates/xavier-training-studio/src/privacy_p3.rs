use serde::{Deserialize, Serialize};

use crate::error::StudioError;

/// Raw training example candidate exported from a Xavier namespace before P3 sanitization.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawTrainingSample {
    pub id: String,
    pub sync_scope: String,
    pub consent_granted: bool,
    pub consent_revoked: bool,
    pub instruction: String,
    pub input_context: String,
    pub output: String,
}

/// Sanitized training record safe for user-owned Google Drive / Colab fine-tuning.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SanitizedTrainingSample {
    pub id: String,
    pub instruction: String,
    pub input_context: String,
    pub output: String,
    pub redactions_applied: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P3AuditReport {
    pub privacy_level: String,
    pub total_scanned: usize,
    pub included_records: usize,
    pub excluded_records_secret_scope: usize,
    pub excluded_records_no_consent: usize,
    pub excluded_records_revoked: usize,
    pub excluded_records_secret_leak: usize,
    pub total_redactions: u32,
    pub secrets_remaining: usize,
    pub passed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct P3SanitizationResult {
    pub report: P3AuditReport,
    pub samples: Vec<SanitizedTrainingSample>,
}

/// High-confidence secret markers that MUST trigger immediate record exclusion (never uploaded).
const FORBIDDEN_SECRET_MARKERS: &[&str] = &[
    "sk-",
    "bearer ",
    "xav_",
    "password=",
    "api_key=",
    "ghp_",
    "gho_",
    "github_pat_",
    "aiza",
    "xoxb-",
    "xoxp-",
    "-----begin private key-----",
    "-----begin rsa private key-----",
    "-----begin openssh private key-----",
    "sbp_",
];

fn contains_secret_pattern(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    for marker in FORBIDDEN_SECRET_MARKERS {
        if lower.contains(marker) {
            return true;
        }
    }
    // Check JWT-like 3-part base64url token starting with eyJ
    if text.contains("eyJ") && text.matches('.').count() >= 2 {
        for tok in text.split_whitespace() {
            if tok.starts_with("eyJ") && tok.matches('.').count() == 2 && tok.len() >= 36 {
                return true;
            }
        }
    }
    false
}

/// Redacts ANY absolute host filesystem path (unix `/a/b/...`, windows drive
/// `C:\...` / `C:/...`, UNC `\\host\share\...`) and email addresses without
/// external regex dependencies. URLs (`scheme://...`) are never redacted as
/// paths. Over-redaction is the safe direction for a pre-upload gate.
pub fn redact_pii_and_paths(input: &str) -> (String, u32) {
    let mut redactions = 0u32;
    let mut tokens: Vec<String> = Vec::new();

    for raw_tok in input.split_whitespace() {
        let trimmed = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '.' | '!' | '?' | ':' | '>' | '<' | ',' | ';' | ')' | '(' | '"' | '\''
            )
        });
        if !looks_like_url(trimmed) && is_absolute_fs_path(trimmed) {
            redactions += 1;
            tokens.push(raw_tok.replace(trimmed, "$HOME/<redacted-path>"));
        } else if looks_like_email(trimmed) {
            redactions += 1;
            tokens.push(raw_tok.replace(trimmed, "<redacted-email>"));
        } else {
            tokens.push(raw_tok.to_string());
        }
    }

    (tokens.join(" "), redactions)
}

fn looks_like_url(tok: &str) -> bool {
    tok.contains("://")
}

/// Any absolute filesystem path: unix path with at least two segments
/// (`/srv/app/secret.txt`, `/var/lib/x`, `/etc/...`, `/mnt/...`, `/tmp/...`),
/// a windows drive path (`D:\data\x`, `D:/data/x`), a UNC path
/// (`\\server\share\x`), or the legacy home/user substrings kept as a
/// belt-and-braces catch for tokens that embed a path mid-token.
fn is_absolute_fs_path(tok: &str) -> bool {
    if tok.starts_with('/') && tok[1..].contains('/') {
        return true;
    }
    let b = tok.as_bytes();
    if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
    {
        return true;
    }
    if tok.starts_with("\\\\") {
        return true;
    }
    is_unix_home_path(tok) || is_windows_user_path(tok)
}

fn is_unix_home_path(tok: &str) -> bool {
    tok.contains("/home/") || tok.contains("/Users/") || tok.contains("/root/")
}

fn is_windows_user_path(tok: &str) -> bool {
    let lower = tok.to_ascii_lowercase();
    lower.contains("\\users\\") || lower.contains("/users/") || lower.contains(":\\")
}

fn looks_like_email(tok: &str) -> bool {
    let Some((local, domain)) = tok.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !tok.contains('/')
}

/// Audits and sanitizes candidate records under Xavier Privacy Level P3.
/// Fails closed if zero valid records remain.
pub fn audit_and_sanitize_p3(
    candidates: &[RawTrainingSample],
) -> Result<P3SanitizationResult, StudioError> {
    let mut samples = Vec::new();
    let mut excluded_secret_scope = 0usize;
    let mut excluded_no_consent = 0usize;
    let mut excluded_revoked = 0usize;
    let mut excluded_secret_leak = 0usize;
    let mut total_redactions = 0u32;

    for raw in candidates {
        if !matches!(raw.sync_scope.as_str(), "public" | "project") {
            excluded_secret_scope += 1;
            continue;
        }
        if raw.consent_revoked {
            excluded_revoked += 1;
            continue;
        }
        if !raw.consent_granted {
            excluded_no_consent += 1;
            continue;
        }

        if contains_secret_pattern(&raw.instruction)
            || contains_secret_pattern(&raw.input_context)
            || contains_secret_pattern(&raw.output)
        {
            excluded_secret_leak += 1;
            continue;
        }

        let (instr, r1) = redact_pii_and_paths(&raw.instruction);
        let (ctx, r2) = redact_pii_and_paths(&raw.input_context);
        let (out, r3) = redact_pii_and_paths(&raw.output);
        let r_sum = r1 + r2 + r3;
        total_redactions += r_sum;

        samples.push(SanitizedTrainingSample {
            id: format!("sample-{}", samples.len() + 1),
            instruction: instr,
            input_context: ctx,
            output: out,
            redactions_applied: r_sum,
        });
    }

    if samples.is_empty() {
        return Err(StudioError::PrivacyGateBlocked {
            detail: "no eligible non-secret consented records remained after P3 audit".to_string(),
        });
    }

    let report = P3AuditReport {
        privacy_level: "P3".to_string(),
        total_scanned: candidates.len(),
        included_records: samples.len(),
        excluded_records_secret_scope: excluded_secret_scope,
        excluded_records_no_consent: excluded_no_consent,
        excluded_records_revoked: excluded_revoked,
        excluded_records_secret_leak: excluded_secret_leak,
        total_redactions,
        secrets_remaining: 0,
        passed: true,
    };

    Ok(P3SanitizationResult { report, samples })
}
