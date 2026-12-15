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
/// external regex dependencies. Absolute paths are detected even when embedded
/// inside a larger token (`config=/srv/x`, `--file=/etc/y`, `"path":"/srv/x"`)
/// and quoted paths containing spaces (`"/srv/my data/x.json"`) are replaced
/// as a whole. URLs (`scheme://...`) are never redacted as paths.
/// Over-redaction is the safe direction for a pre-upload gate.
pub fn redact_pii_and_paths(input: &str) -> (String, u32) {
    let mut out = String::with_capacity(input.len());
    let mut redactions = 0u32;
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            out.push(c);
            i += 1;
            continue;
        }
        if let Some((close_char, close)) = quote_span_end(&chars, i) {
            let inner: String = chars[i + 1..close].iter().collect();
            let (inner_redacted, _) = redact_paths_in_chunk(&inner);
            let (inner_out, inner_count) = if inner_redacted.contains("<redacted-path>") {
                ("$HOME/<redacted-path>".to_string(), 1)
            } else {
                (inner, 0)
            };
            redactions += inner_count;
            out.push(c);
            out.push_str(&inner_out);
            out.push(close_char);
            i = close + 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && quote_span_end(&chars, i).is_none() {
            i += 1;
        }
        if i == start {
            // Degenerate quote at the end of a token: copy it as a plain char.
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let chunk: String = chars[start..i].iter().collect();
        let (redacted_chunk, chunk_count) = redact_paths_in_chunk(&chunk);
        redactions += chunk_count;
        out.push_str(&redacted_chunk);
    }

    let (out, email_count) = redact_emails(&out);
    (out, redactions + email_count)
}

fn redact_emails(input: &str) -> (String, u32) {
    let mut redactions = 0u32;
    let mut tokens: Vec<String> = Vec::new();
    for raw_tok in input.split_whitespace() {
        let trimmed = raw_tok.trim_matches(|c: char| {
            matches!(
                c,
                '.' | '!' | '?' | ':' | '>' | '<' | ',' | ';' | ')' | '(' | '"' | '\''
            )
        });
        if looks_like_email(trimmed) {
            redactions += 1;
            tokens.push(raw_tok.replace(trimmed, "<redacted-email>"));
        } else {
            tokens.push(raw_tok.to_string());
        }
    }
    (tokens.join(" "), redactions)
}

fn is_quote_boundary(chars: &[char], i: usize) -> bool {
    i == 0 || {
        let prev = chars[i - 1];
        prev.is_whitespace()
            || matches!(
                prev,
                '=' | ':'
                    | ';'
                    | ','
                    | '('
                    | '['
                    | '{'
                    | '<'
                    | '>'
                    | '"'
                    | '\''
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '«'
                    | '»'
            )
    }
}

/// Closing delimiter for an opening quote, including Unicode quotes.
fn closing_quote_for(c: char) -> Option<char> {
    match c {
        '"' => Some('"'),
        '\'' => Some('\''),
        '“' | '”' => Some('”'),
        '‘' | '’' => Some('’'),
        '«' | '»' => Some('»'),
        _ => None,
    }
}

/// If a complete quote span starts at `i`, returns its closing char and index.
fn quote_span_end(chars: &[char], i: usize) -> Option<(char, usize)> {
    let close_char = closing_quote_for(chars[i])?;
    if !is_quote_boundary(chars, i) {
        return None;
    }
    find_closing_quote(chars, i, close_char).map(|close| (close_char, close))
}

fn find_closing_quote(chars: &[char], open: usize, quote: char) -> Option<usize> {
    let mut j = open + 1;
    while j < chars.len() {
        if chars[j] == quote {
            return Some(j);
        }
        j += 1;
    }
    None
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// Precomputes URL scheme starts in one linear pass. A failed scheme scan can
/// skip the whole scanned run because every inner position ends at the same
/// blocker and therefore cannot start a URL either; this removes the quadratic
/// suffix rescanning on inputs such as `a-a-a-...`.
fn compute_url_starts(chars: &[char]) -> Vec<bool> {
    let len = chars.len();
    let mut starts = vec![false; len];
    let mut i = 0usize;
    while i < len {
        let candidate = chars[i].is_ascii_alphabetic()
            && (i == 0 || !chars[i - 1].is_ascii_alphanumeric());
        if !candidate {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < len && is_scheme_char(chars[j]) {
            j += 1;
        }
        if j + 2 < len && chars[j] == ':' && chars[j + 1] == '/' && chars[j + 2] == '/' {
            starts[i] = true;
        }
        i = j.max(i + 1);
    }
    starts
}

fn redact_paths_in_chunk(chunk: &str) -> (String, u32) {
    let chars: Vec<char> = chunk.chars().collect();
    let url_starts = compute_url_starts(&chars);
    let mut out = String::with_capacity(chunk.len());
    let mut redactions = 0u32;
    let mut i = 0usize;
    while i < chars.len() {
        if url_starts[i] {
            let end = url_end(&chars, i);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if path_starts_at(&chars, i) {
            let end = path_end(&chars, i);
            out.push_str("$HOME/<redacted-path>");
            redactions += 1;
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    (out, redactions)
}

fn url_end(chars: &[char], start: usize) -> usize {
    let mut j = start;
    while j < chars.len() {
        let c = chars[j];
        if c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '«'
                    | '»'
                    | '<'
                    | '>'
                    | ')'
                    | ']'
                    | '}'
                    | ','
                    | ';'
            )
        {
            break;
        }
        j += 1;
    }
    j
}

fn is_path_boundary(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '=' | ':'
                | ';'
                | ','
                | '('
                | '['
                | '{'
                | '<'
                | '>'
                | '"'
                | '\''
                | '“'
                | '”'
                | '‘'
                | '’'
                | '«'
                | '»'
        )
}

/// Detects an absolute filesystem path starting at `i`, including paths
/// embedded inside a larger token after a delimiter (`=`, `:`, quotes) or a
/// drive / UNC prefix. Returns false for URL path segments because URLs are
/// skipped by [`url_starts_at`] before this check.
fn path_starts_at(chars: &[char], i: usize) -> bool {
    let len = chars.len();
    let c = chars[i];
    let boundary = i == 0 || is_path_boundary(chars[i - 1]);

    if c == '\\' && i + 1 < len && chars[i + 1] == '\\' {
        return true;
    }
    if c.is_ascii_alphabetic()
        && i + 2 < len
        && chars[i + 1] == ':'
        && (chars[i + 2] == '\\' || chars[i + 2] == '/')
    {
        return true;
    }
    if c == '/' {
        if i + 1 >= len {
            return false;
        }
        let next = chars[i + 1];
        if next.is_whitespace() || next == '/' {
            return false;
        }
        if boundary {
            return true;
        }
        let rest: String = chars[i + 1..].iter().take(6).collect();
        let lower = rest.to_ascii_lowercase();
        if lower.starts_with("home/") || lower.starts_with("users/") || lower.starts_with("root/") {
            return true;
        }
    }
    if c == '\\' {
        let rest: String = chars[i..].iter().take(8).collect();
        if rest.to_ascii_lowercase().starts_with("\\users\\") {
            return true;
        }
    }
    // Home-relative paths: `~/x` and `~user/x` (also backslash spelling).
    if c == '~' && boundary && i + 1 < len {
        if chars[i + 1] == '/' || chars[i + 1] == '\\' {
            return true;
        }
        let mut j = i + 1;
        while j < len
            && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.'))
        {
            j += 1;
        }
        if j > i + 1 && j < len && (chars[j] == '/' || chars[j] == '\\') {
            return true;
        }
    }
    false
}

fn path_end(chars: &[char], start: usize) -> usize {
    let mut j = start;
    while j < chars.len() {
        let c = chars[j];
        if c.is_whitespace()
            || matches!(
                c,
                '"' | '\''
                    | '“'
                    | '”'
                    | '‘'
                    | '’'
                    | '«'
                    | '»'
                    | ')'
                    | ']'
                    | '}'
                    | ','
                    | ';'
                    | '<'
                    | '>'
            )
        {
            break;
        }
        j += 1;
    }
    j.max(start + 1)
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
