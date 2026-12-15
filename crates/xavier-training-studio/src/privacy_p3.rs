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
/// `C:\...` / `C:/...`, UNC `\\host\share\...`), local-scheme URLs such as
/// `file://...`, and email addresses without external regex dependencies.
/// Absolute paths are detected even when embedded inside a larger token
/// (`config=/srv/x`, `--file=/etc/y`, `"path":"/srv/x"`) and quoted paths
/// containing spaces (`"/srv/my data/x.json"`) are replaced as a whole.
/// Only known network URL schemes (`http`, `https`, `ws`, `ftp`, ...) are
/// preserved as non-paths; everything else fails closed.
///
/// Fail-closed trade-off: when a quoted span has an ambiguous trailing
/// backslash before a closing quote (Windows path ending in `\` vs. an escaped
/// quote) and the span contains a path, the gate redacts through the end of
/// the line, discarding benign text that may follow on the same line. That
/// over-redaction is deliberate: keeping any suffix risks leaking a second
/// path (absolute or relative) that shares the line with an ambiguous quote.
/// Over-redaction is the safe direction for a pre-upload gate.
pub fn redact_pii_and_paths(input: &str) -> (String, u32) {
    let mut out = String::with_capacity(input.len());
    let mut redactions = 0u32;
    let chars: Vec<char> = input.chars().collect();
    let (next_close, next_ambiguous_close) = compute_next_closes(&chars);
    let next_line_break = compute_next_line_breaks(&chars);
    let next_path_start = compute_next_path_starts(&chars);
    let mut i = 0usize;

    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            out.push(c);
            i += 1;
            continue;
        }
        if quote_kind(c).is_some() && is_quote_boundary(&chars, i) {
            if let Some((close_char, close, ambiguous)) = quote_span_end(
                &chars,
                i,
                &next_close,
                &next_ambiguous_close,
                &next_path_start,
            ) {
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
                if ambiguous {
                    // Ambiguous trailing backslash before the quote (e.g. a
                    // Windows path ending in `\`): fail closed on the rest of
                    // the line so no suffix (absolute or relative) survives.
                    i = next_line_break[close + 1];
                } else {
                    i = close + 1;
                }
                continue;
            }
            // Unclosed/mismatched opening quote: if a path starts later on the
            // same line, fail closed by redacting from that path start to the
            // end of the line (or end of input).
            let line_end = next_line_break[i + 1];
            let path_start = next_path_start[i + 1];
            if path_start != NO_INDEX && path_start < line_end {
                out.extend(&chars[i..path_start]);
                out.push_str("$HOME/<redacted-path>");
                redactions += 1;
                i = line_end;
                continue;
            }
            out.push(c);
            i += 1;
            continue;
        }
        let start = i;
        while i < chars.len() && !chars[i].is_whitespace() && !is_quote_opener(&chars, i) {
            i += 1;
        }
        if i == start {
            // Degenerate delimiter at the end of a token: copy it as a plain char.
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

const NO_INDEX: usize = usize::MAX;
const QUOTE_KINDS: usize = 5;
const NO_CLOSE: usize = usize::MAX;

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
                    | ')'
                    | '['
                    | ']'
                    | '{'
                    | '}'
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

/// Quote kind index for opening/closing Unicode and ASCII quote characters.
fn quote_kind(c: char) -> Option<usize> {
    match c {
        '"' => Some(0),
        '\'' => Some(1),
        '“' | '”' => Some(2),
        '‘' | '’' => Some(3),
        '«' | '»' => Some(4),
        _ => None,
    }
}

/// Closing delimiter for a quote kind.
fn quote_close_char(kind: usize) -> char {
    match kind {
        0 => '"',
        1 => '\'',
        2 => '”',
        3 => '’',
        _ => '»',
    }
}

/// Precomputes, for every position and quote kind, the next closing quote
/// strictly to the right in one right-to-left linear pass. Also records
/// "ambiguous" closes: escaped quotes followed by a token boundary, which for
/// a quoted path are more likely a Windows trailing backslash + closing quote
/// than an embedded escaped quote.
fn compute_next_closes(chars: &[char]) -> (Vec<[usize; QUOTE_KINDS]>, Vec<[usize; QUOTE_KINDS]>) {
    let mut escaped = vec![false; chars.len()];
    let mut backslashes = 0usize;
    for (i, &c) in chars.iter().enumerate() {
        if c == '\\' {
            backslashes += 1;
            continue;
        }
        if backslashes % 2 == 1 && quote_kind(c).is_some() {
            escaped[i] = true;
        }
        backslashes = 0;
    }
    let mut next_close = vec![[NO_CLOSE; QUOTE_KINDS]; chars.len()];
    let mut next_ambiguous = vec![[NO_CLOSE; QUOTE_KINDS]; chars.len()];
    let mut nearest = [NO_CLOSE; QUOTE_KINDS];
    let mut nearest_ambiguous = [NO_CLOSE; QUOTE_KINDS];
    for i in (0..chars.len()).rev() {
        next_close[i] = nearest;
        next_ambiguous[i] = nearest_ambiguous;
        if let Some(kind) = quote_kind(chars[i]) {
            if chars[i] == quote_close_char(kind) {
                if !escaped[i] {
                    nearest[kind] = i;
                } else if i + 1 >= chars.len() || is_path_boundary(chars[i + 1]) {
                    nearest_ambiguous[kind] = i;
                }
            }
        }
    }
    (next_close, next_ambiguous)
}

fn is_quote_opener(chars: &[char], i: usize) -> bool {
    quote_kind(chars[i]).is_some() && is_quote_boundary(chars, i)
}

/// If a complete quote span starts at `i`, returns its closing char, index and
/// whether the close was an ambiguous trailing-backslash quote on a path.
fn quote_span_end(
    chars: &[char],
    i: usize,
    next_close: &[[usize; QUOTE_KINDS]],
    next_ambiguous: &[[usize; QUOTE_KINDS]],
    next_path_start: &[usize],
) -> Option<(char, usize, bool)> {
    let kind = quote_kind(chars[i])?;
    if !is_quote_boundary(chars, i) {
        return None;
    }
    let close = next_close[i][kind];
    let path_start = next_path_start[i + 1];
    // A quoted span whose content contains a path (possibly prefixed, e.g.
    // `"file=C:\Users\alice\"` or after whitespace): look up the next escaped
    // quote at a token boundary at or after the first path position inside the
    // span (bounded by the normal close). Treat it as a Windows path ending in
    // a backslash and close the span there. Starting at the path position
    // ignores earlier escaped-quote candidates before the path.
    if path_start != NO_INDEX && (close == NO_CLOSE || path_start < close) {
        let ambiguous = next_ambiguous[path_start][kind];
        if ambiguous != NO_CLOSE && (close == NO_CLOSE || ambiguous < close) {
            return Some((quote_close_char(kind), ambiguous, true));
        }
    }
    if close == NO_CLOSE {
        return None;
    }
    Some((quote_close_char(kind), close, false))
}

fn compute_next_line_breaks(chars: &[char]) -> Vec<usize> {
    let len = chars.len();
    let mut next = vec![len; len + 1];
    for i in (0..len).rev() {
        next[i] = if matches!(chars[i], '\n' | '\r') {
            i
        } else {
            next[i + 1]
        };
    }
    next
}

fn compute_next_path_starts(chars: &[char]) -> Vec<usize> {
    let len = chars.len();
    let mut next = vec![NO_INDEX; len + 1];
    for i in (0..len).rev() {
        next[i] = if path_starts_at(chars, i) {
            i
        } else {
            next[i + 1]
        };
    }
    next
}

fn is_scheme_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')
}

/// Network URL schemes that are preserved as non-filesystem references.
/// Every other `scheme://...` (including `file://`) is treated as a local
/// path and redacted.
const NETWORK_URL_SCHEMES: &[&str] = &[
    "http", "https", "ws", "wss", "ftp", "ftps", "sftp", "ssh", "git+ssh", "ssh+git", "git", "svn",
    "svn+ssh", "smb", "smtp", "smtps", "imap", "imaps", "pop", "pop3", "ldap", "ldaps", "telnet",
    "rtsp", "rtmp", "nntp", "gopher", "irc", "ircs",
];

fn is_network_url_scheme(scheme: &str) -> bool {
    NETWORK_URL_SCHEMES
        .iter()
        .any(|known| scheme.eq_ignore_ascii_case(known))
}

const SCHEME_NONE: u8 = 0;
const SCHEME_NETWORK_URL: u8 = 1;
const SCHEME_LOCAL_PATH: u8 = 2;

/// Precomputes scheme starts in one linear pass. A failed scheme scan can
/// skip the whole scanned run because every inner position ends at the same
/// blocker and therefore cannot start a scheme either; this removes the
/// quadratic suffix rescanning on inputs such as `a-a-a-...`.
fn compute_scheme_starts(chars: &[char]) -> Vec<u8> {
    let len = chars.len();
    let mut starts = vec![SCHEME_NONE; len];
    let mut i = 0usize;
    while i < len {
        let candidate =
            chars[i].is_ascii_alphabetic() && (i == 0 || !chars[i - 1].is_ascii_alphabetic());
        if !candidate {
            i += 1;
            continue;
        }
        let mut j = i + 1;
        while j < len && is_scheme_char(chars[j]) {
            j += 1;
        }
        if j + 2 < len && chars[j] == ':' && chars[j + 1] == '/' && chars[j + 2] == '/' {
            let scheme: String = chars[i..j].iter().collect();
            starts[i] = if is_network_url_scheme(&scheme) {
                SCHEME_NETWORK_URL
            } else {
                SCHEME_LOCAL_PATH
            };
        }
        i = j.max(i + 1);
    }
    starts
}

fn redact_paths_in_chunk(chunk: &str) -> (String, u32) {
    let chars: Vec<char> = chunk.chars().collect();
    let scheme_starts = compute_scheme_starts(&chars);
    let mut out = String::with_capacity(chunk.len());
    let mut redactions = 0u32;
    let mut i = 0usize;
    while i < chars.len() {
        if scheme_starts[i] == SCHEME_NETWORK_URL {
            let end = url_end(&chars, i);
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if scheme_starts[i] == SCHEME_LOCAL_PATH || path_starts_at(&chars, i) {
            let end = if scheme_starts[i] == SCHEME_LOCAL_PATH {
                url_end(&chars, i)
            } else {
                path_end(&chars, i)
            };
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
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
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
    // Home-relative paths and bare home tokens: `~/x`, `~user/x` (also
    // backslash spelling), and `~` at EOF or followed by a separator.
    if c == '~' && boundary {
        if i + 1 >= len {
            return true;
        }
        let next = chars[i + 1];
        if next == '/' || next == '\\' || next == '~' || is_path_boundary(next) {
            return true;
        }
        let mut j = i + 1;
        while j < len && (chars[j].is_ascii_alphanumeric() || matches!(chars[j], '_' | '-' | '.')) {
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
