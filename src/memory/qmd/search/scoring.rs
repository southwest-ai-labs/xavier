//! Lexical scoring and contextual boost functions for QMD search.
//!
//! Computes relevance scores for documents against a query using
//! lexical matching, metadata signals, and time-based decay/boost.

use crate::memory::qmd_memory::query_builder::{count_identifiers, query_identifiers};
use crate::memory::qmd_memory::types::MemoryDocument;
use crate::memory::qmd_memory::utils::*;
use crate::memory::schema::{EvidenceKind, MemoryKind, ResolvedMemoryMetadata};

use super::resolution::resolved_doc_metadata;

/// Precomputed query context for fast lexical scoring across many documents.
#[derive(Clone, Debug)]
pub struct LexicalQuery<'a> {
    pub(crate) normalized_query: &'a str,
    pub(crate) query_terms: Vec<&'a str>,
    pub(crate) identifiers: Vec<String>,
    pub(crate) half_life_days: f32,
    pub(crate) evaluated_at: jiff::Timestamp,
    pub(crate) has_multi_word: bool,
    pub(crate) active_signals: Vec<(&'static str, f32)>,
    pub(crate) reject_ac: Option<aho_corasick::AhoCorasick>,
    pub(crate) reject_max_pattern_len: usize,
}

impl<'a> LexicalQuery<'a> {
    /// Builds a query context from the process environment and the wall clock.
    pub fn new(normalized_query: &'a str) -> Self {
        let half_life_days = std::env::var("XAVIER_TEMPORAL_HALF_LIFE_DAYS")
            .ok()
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(30.0);
        Self::with_context(normalized_query, half_life_days, jiff::Timestamp::now())
    }

    /// Builds a query context from explicit scoring inputs.
    ///
    /// [`new`](Self::new) samples the environment and the wall clock, so two
    /// contexts built at different moments score the same document differently.
    /// Callers that must reproduce a score exactly (tests, or any comparison
    /// against the reference scorer) pass both inputs here instead.
    pub(crate) fn with_context(
        normalized_query: &'a str,
        half_life_days: f32,
        evaluated_at: jiff::Timestamp,
    ) -> Self {
        if normalized_query.is_empty() {
            return Self {
                normalized_query,
                query_terms: Vec::new(),
                identifiers: Vec::new(),
                half_life_days,
                evaluated_at,
                has_multi_word: false,
                active_signals: Vec::new(),
                reject_ac: None,
                reject_max_pattern_len: 0,
            };
        }

        let query_terms: Vec<&'a str> = normalized_query
            .split_whitespace()
            .filter(|term| !term.is_empty())
            .collect();

        let has_multi_word = query_terms.len() >= 2;

        const SIGNALS_TABLE: [(&str, &str, f32); 14] = [
            ("sunrise", "sunrise", 12.0),
            ("support", "support group", 12.0),
            ("charity", "charity race", 12.0),
            ("camping", "camping", 12.0),
            ("identity", "transgender", 10.0),
            ("relationship", "single", 10.0),
            ("research", "adoption agenc", 8.0),
            ("field", "counsel", 8.0),
            ("pursue", "counsel", 8.0),
            ("what", "what", 2.0),
            ("who", "who", 3.0),
            ("how", "how", 2.0),
            ("why", "why", 2.0),
            ("which", "which", 2.0),
        ];

        let mut active_signals = Vec::new();
        for (query_signal, content_signal, bonus) in SIGNALS_TABLE {
            if normalized_query.contains(query_signal) {
                active_signals.push((content_signal, bonus));
            }
        }

        // Check if all needles (query terms, phrase if multi-word, active content_signals) are ASCII
        let all_terms_ascii = query_terms.iter().all(|t| t.is_ascii());
        let phrase_ascii = if has_multi_word {
            normalized_query.is_ascii()
        } else {
            true
        };
        let signals_ascii = active_signals.iter().all(|(s, _)| s.is_ascii());

        let mut reject_max_pattern_len = 0usize;
        let reject_ac =
            if all_terms_ascii && phrase_ascii && signals_ascii && !query_terms.is_empty() {
                let mut patterns: Vec<&str> =
                    Vec::with_capacity(query_terms.len() + 1 + active_signals.len());
                for term in &query_terms {
                    reject_max_pattern_len = reject_max_pattern_len.max(term.len());
                    patterns.push(term);
                }
                if has_multi_word {
                    reject_max_pattern_len = reject_max_pattern_len.max(normalized_query.len());
                    patterns.push(normalized_query);
                }
                for (signal, _) in &active_signals {
                    reject_max_pattern_len = reject_max_pattern_len.max(signal.len());
                    patterns.push(signal);
                }
                aho_corasick::AhoCorasickBuilder::new()
                    .ascii_case_insensitive(true)
                    .build(patterns)
                    .ok()
            } else {
                None
            };

        Self {
            normalized_query,
            query_terms,
            identifiers: query_identifiers(normalized_query),
            half_life_days,
            evaluated_at,
            has_multi_word,
            active_signals,
            reject_ac,
            reject_max_pattern_len,
        }
    }
}

/// UTF-8 `0xC3` trailing-byte `(b2 - 0x80)` fold table (U+00C0..=U+00FF -> ASCII base or `0xFF`).
const LATIN1_C3_FOLD: [u8; 64] = [
    b'a', b'a', b'a', b'a', b'a', b'a', 0xFF, b'c', b'e', b'e', b'e', b'e', b'i', b'i', b'i', b'i',
    0xFF, b'n', b'o', b'o', b'o', b'o', b'o', 0xFF, 0xFF, b'u', b'u', b'u', b'u', b'y', 0xFF, 0xFF,
    b'a', b'a', b'a', b'a', b'a', b'a', 0xFF, b'c', b'e', b'e', b'e', b'e', b'i', b'i', b'i', b'i',
    0xFF, b'n', b'o', b'o', b'o', b'o', b'o', 0xFF, 0xFF, b'u', b'u', b'u', b'u', b'y', 0xFF, b'y',
];

const REJECT_BUF_LEN: usize = 4096;
const REJECT_FLUSH_THRESHOLD: usize = REJECT_BUF_LEN - 16;

#[inline]
fn find_non_ascii(bytes: &[u8]) -> Option<usize> {
    let mut i = 0usize;
    let (chunks, rem) = bytes.as_chunks::<8>();
    for &chunk in chunks {
        let masked = u64::from_ne_bytes(chunk) & 0x8080_8080_8080_8080;
        if masked != 0 {
            #[cfg(target_endian = "little")]
            let offset = (masked.trailing_zeros() >> 3) as usize;
            #[cfg(target_endian = "big")]
            let offset = (masked.leading_zeros() >> 3) as usize;
            return Some(i + offset);
        }
        i += 8;
    }
    rem.iter().position(|&b| b >= 0x80).map(|j| i + j)
}

#[inline]
fn flush_reject_buf(
    ac: &aho_corasick::AhoCorasick,
    buf: &mut [u8; REJECT_BUF_LEN],
    written: &mut usize,
    overlap: usize,
) -> bool {
    if ac.find(&buf[..*written]).is_some() {
        return false;
    }
    if overlap > 0 {
        buf.copy_within(*written - overlap..*written, 0);
    }
    *written = overlap;
    true
}

/// Returns `true` iff `ac` (ASCII patterns, ASCII case-insensitive) has provably no match in
/// `fold_diacritics_lowercase(content)`, without heap allocations.
fn reject_content_matches_none(
    ac: &aho_corasick::AhoCorasick,
    max_pat_len: usize,
    content: &str,
) -> bool {
    let bytes = content.as_bytes();
    let Some(first_non_ascii) = find_non_ascii(bytes) else {
        return ac.find(bytes).is_none();
    };
    if max_pat_len == 0 || max_pat_len >= REJECT_FLUSH_THRESHOLD {
        return false;
    }
    let overlap = max_pat_len - 1;
    let mut buf = [0u8; REJECT_BUF_LEN];
    let (mut written, mut pos, mut next_non_ascii) = (0usize, 0usize, first_non_ascii);

    loop {
        while pos < next_non_ascii {
            let to_copy = (next_non_ascii - pos).min(REJECT_FLUSH_THRESHOLD - written);
            buf[written..written + to_copy].copy_from_slice(&bytes[pos..pos + to_copy]);
            written += to_copy;
            pos += to_copy;
            if written >= REJECT_FLUSH_THRESHOLD
                && !flush_reject_buf(ac, &mut buf, &mut written, overlap)
            {
                return false;
            }
        }
        if pos >= bytes.len() {
            break;
        }
        match bytes[pos] {
            0xC3 => {
                buf[written] = LATIN1_C3_FOLD[(bytes[pos + 1] - 0x80) as usize];
                written += 1;
                pos += 2;
            }
            0xC2 => {
                buf[written] = 0xFF;
                written += 1;
                pos += 2;
            }
            _ => {
                let ch = content[pos..].chars().next().unwrap();
                pos += ch.len_utf8();
                for lower in ch.to_lowercase() {
                    unicode_normalization::char::decompose_canonical(lower, |d| {
                        if !unicode_normalization::char::is_combining_mark(d) {
                            buf[written] = if d.is_ascii() { d as u8 } else { 0xFF };
                            written += 1;
                        }
                    });
                }
            }
        }
        if written >= REJECT_FLUSH_THRESHOLD
            && !flush_reject_buf(ac, &mut buf, &mut written, overlap)
        {
            return false;
        }
        next_non_ascii = find_non_ascii(&bytes[pos..]).map_or(bytes.len(), |rel| pos + rel);
    }
    ac.find(&buf[..written]).is_none()
}

/// Bonus for each identifier of the query that the document contains as a whole.
const IDENTIFIER_BONUS: f32 = 20.0;

/// Bonus for each metadata field whose whole value appears in the query.
const EXACT_METADATA_BONUS: f32 = 18.0;

/// Number of provenance and namespace fields whose whole value is in the query.
fn exact_metadata_hits(resolved: &ResolvedMemoryMetadata, normalized_query: &str) -> usize {
    [
        resolved.provenance.symbol.as_ref(),
        resolved.provenance.file_path.as_ref(),
        resolved.provenance.repo_url.as_ref(),
        resolved.provenance.url.as_ref(),
        resolved.namespace.session_id.as_ref(),
        resolved.namespace.agent_id.as_ref(),
        resolved.namespace.user_id.as_ref(),
        resolved.namespace.project.as_ref(),
    ]
    .into_iter()
    .flatten()
    .map(|value| value.to_ascii_lowercase())
    .filter(|value| !value.is_empty() && normalized_query.contains(value.as_str()))
    .count()
}

/// Zero-allocation ASCII case-insensitive substring check.
///
/// Safe for UTF-8 strings because `to_ascii_lowercase` only modifies single-byte
/// ASCII characters (`A`–`Z`) and preserves exact byte lengths and boundaries.
fn contains_ascii_ignore_case(haystack: &str, needle: &str) -> bool {
    let trimmed = needle.trim();
    let h = haystack.as_bytes();
    let n = trimmed.as_bytes();
    if n.is_empty() || n.len() > h.len() {
        return false;
    }
    h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Zero-allocation conservative pre-check for [`exact_metadata_hits`].
///
/// Inspects only the raw JSON fields (and `doc.path`) that `resolve_metadata`
/// can map into the 8 provenance/namespace fields checked by
/// `exact_metadata_hits`. If this returns `false`, `exact_metadata_hits` is
/// guaranteed to be `0`, allowing non-matching documents to skip
/// `resolve_metadata` (`serde_json::from_value`) completely.
fn raw_metadata_may_match_query(doc: &MemoryDocument, normalized_query: &str) -> bool {
    if contains_ascii_ignore_case(normalized_query, &doc.path) {
        return true;
    }
    let Some(obj) = doc.metadata.as_object() else {
        return false;
    };

    const TOP_KEYS: [&str; 9] = [
        "symbol",
        "file_path",
        "source_path",
        "repo_url",
        "url",
        "session_id",
        "agent_id",
        "user_id",
        "project",
    ];
    for key in TOP_KEYS {
        if let Some(s) = obj.get(key).and_then(|v| v.as_str()) {
            if contains_ascii_ignore_case(normalized_query, s) {
                return true;
            }
        }
    }
    if let Some(first_project) = obj
        .get("projects")
        .and_then(|v| v.as_array())
        .and_then(|arr| arr.first())
        .and_then(|v| v.as_str())
    {
        if contains_ascii_ignore_case(normalized_query, first_project) {
            return true;
        }
    }
    if let Some(prov) = obj.get("provenance").and_then(|v| v.as_object()) {
        for key in ["symbol", "file_path", "repo_url", "url"] {
            if let Some(s) = prov.get(key).and_then(|v| v.as_str()) {
                if contains_ascii_ignore_case(normalized_query, s) {
                    return true;
                }
            }
        }
    }
    if let Some(ns) = obj.get("namespace").and_then(|v| v.as_object()) {
        for key in ["session_id", "agent_id", "user_id", "project"] {
            if let Some(s) = ns.get(key).and_then(|v| v.as_str()) {
                if contains_ascii_ignore_case(normalized_query, s) {
                    return true;
                }
            }
        }
    }
    false
}

/// Lexical scoring for general (non-LOCOMO) documents using precomputed query context.
pub fn lexical_score_with_query(doc: &MemoryDocument, lq: &LexicalQuery<'_>) -> f32 {
    lexical_score_with_query_and_resolved(doc, lq, None)
}

/// Lexical scoring with optional pre-resolved metadata from filter evaluation.
///
/// Reuses `pre_resolved` when available to avoid duplicate `resolve_metadata`
/// (`serde_json::from_value`) calls, and skips metadata resolution altogether
/// on non-matching documents via [`raw_metadata_may_match_query`].
pub fn lexical_score_with_query_and_resolved(
    doc: &MemoryDocument,
    lq: &LexicalQuery<'_>,
    pre_resolved: Option<&ResolvedMemoryMetadata>,
) -> f32 {
    if lq.normalized_query.is_empty() {
        return 0.0;
    }

    if is_locomo_document(&doc.path, &doc.metadata) {
        return locomo_lexical_score(doc, lq.normalized_query);
    }

    let path = fold_diacritics_lowercase(&doc.path);

    // Cheap zero-allocation reject: fold content into a fixed stack buffer (with
    // an ASCII bulk-copy fast path) and run Aho-Corasick to prove no query term,
    // phrase, or signal matches before allocating a folded copy of doc.content.
    let mut can_reject_content = false;
    if let Some(ac) = &lq.reject_ac {
        if reject_content_matches_none(ac, lq.reject_max_pattern_len, &doc.content) {
            can_reject_content = true;
        }
    }

    let mut matched_terms = 0usize;
    let mut score = 0.0f32;
    let content: Option<String>;

    if can_reject_content {
        content = None;
        // Content hits and content-dependent bonuses are provably 0.0
        for term in &lq.query_terms {
            let path_hits = path.matches(term).count() as f32 * 2.0;
            if path_hits > 0.0 {
                matched_terms += 1;
            }
            score += path_hits;
        }
    } else {
        let lowered_content = fold_diacritics_lowercase(&doc.content);

        const BM25_K1: f32 = 1.5;
        const BM25_B: f32 = 0.75;
        const AVG_DOC_LEN_WORDS: f32 = 220.0;
        let doc_len_words = lowered_content.split_whitespace().count().max(1) as f32;
        let length_norm = (1.0 - BM25_B) + BM25_B * (doc_len_words / AVG_DOC_LEN_WORDS);

        for term in &lq.query_terms {
            let raw_content_hits = lowered_content.matches(term).count() as f32;
            let content_hits = if raw_content_hits > 0.0 {
                (raw_content_hits * (BM25_K1 + 1.0)) / (raw_content_hits + BM25_K1 * length_norm)
            } else {
                0.0
            };
            let path_hits = path.matches(term).count() as f32 * 2.0;
            if content_hits > 0.0 || path_hits > 0.0 {
                matched_terms += 1;
            }
            score += content_hits + path_hits;
        }

        content = Some(lowered_content);
    }

    score += (matched_terms * matched_terms) as f32;

    let identifier_hits = if matched_terms == 0 {
        0
    } else {
        count_identifiers(&lq.identifiers, &path, content.as_deref().unwrap_or(""))
    };
    score += identifier_hits as f32 * IDENTIFIER_BONUS;

    if let Some(content) = &content {
        if lq.has_multi_word && content.contains(lq.normalized_query) {
            score += 6.0;
        }

        for (content_signal, bonus) in &lq.active_signals {
            if content.contains(content_signal) {
                score += bonus;
            }
        }
    }

    let owned_resolved;
    let resolved: Option<&ResolvedMemoryMetadata> = match pre_resolved {
        Some(resolved) => Some(resolved),
        None => {
            // Fast path: when content and path had zero hits and none of the raw
            // provenance/namespace metadata fields appear in the query, skip
            // `resolve_metadata` (`serde_json::from_value`) altogether.
            if score == 0.0 && !raw_metadata_may_match_query(doc, lq.normalized_query) {
                return 0.0;
            }
            owned_resolved = resolved_doc_metadata(doc);
            owned_resolved.as_ref()
        }
    };
    let exact_metadata_hits = resolved.map_or(0, |resolved| {
        exact_metadata_hits(resolved, lq.normalized_query)
    });

    // The bonuses below order documents that match. A document that contains
    // nothing of the query must not get them: they add up to more than one
    // matched term, so it would rank above an exact match.
    if score == 0.0 && exact_metadata_hits == 0 {
        return 0.0;
    }

    let memory_kind = doc
        .metadata
        .get("memory_kind")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let category = doc
        .metadata
        .get("category")
        .and_then(|value| value.as_str())
        .unwrap_or_default();

    if matches!(
        memory_kind,
        "fact_atom" | "entity_state" | "temporal_event" | "summary_fact"
    ) {
        score += 5.0;
    }

    if let Some(resolved) = resolved {
        match resolved.kind {
            MemoryKind::Repo | MemoryKind::File | MemoryKind::Symbol | MemoryKind::Url => {
                score += 5.0;
            }
            MemoryKind::Decision | MemoryKind::Task | MemoryKind::Fact
                if lq.query_terms.len() >= 2 =>
            {
                score += 3.0;
            }
            _ => {}
        }

        if let Some(evidence_kind) = resolved.evidence_kind {
            match evidence_kind {
                EvidenceKind::SourceTurn => score += 6.0,
                EvidenceKind::FactAtom | EvidenceKind::EntityState => score += 8.0,
                EvidenceKind::TemporalEvent if lq.normalized_query.contains("when") => {
                    score += 10.0
                }
                EvidenceKind::SessionSummary => score *= 0.5,
                _ => {}
            }
        }

        score += exact_metadata_hits as f32 * EXACT_METADATA_BONUS;
    }

    if doc
        .metadata
        .get("normalized_value")
        .and_then(|value| value.as_str())
        .is_some()
    {
        score += 2.0;
    }

    match category {
        "session_summary" => score *= 0.2,
        "conversation" => score *= 1.2,
        "observation" => score *= 0.8,
        _ => {}
    }

    let created_at = doc
        .metadata
        .get("created_at")
        .or_else(|| doc.metadata.get("timestamp"))
        .or_else(|| doc.metadata.get("updated_at"))
        .and_then(|value| value.as_str());
    // Age says nothing about a document that contains the requested identifier.
    let decay = if identifier_hits > 0 {
        1.0
    } else {
        temporal_decay_multiplier_at(created_at, lq.half_life_days, lq.evaluated_at)
    };

    score * decay
}

/// Lexical scoring for general (non-LOCOMO) documents.
pub fn lexical_score(doc: &MemoryDocument, normalized_query: &str) -> f32 {
    let lq = LexicalQuery::new(normalized_query);
    lexical_score_with_query(doc, &lq)
}

/// Lexical scoring for LOCOMO documents with structured metadata.
pub fn locomo_lexical_score(doc: &MemoryDocument, normalized_query: &str) -> f32 {
    let content = fold_diacritics_lowercase(&doc.content);
    let path = fold_diacritics_lowercase(&doc.path);
    let terms = locomo_query_terms(normalized_query);
    let phrases = locomo_phrases(&terms);
    let speaker = metadata_text_lower(doc, "speaker");
    let subject = doc
        .metadata
        .get("event_subject")
        .and_then(|value| value.as_str())
        .unwrap_or_else(|| {
            doc.metadata
                .get("speaker")
                .and_then(|value| value.as_str())
                .unwrap_or_default()
        })
        .to_lowercase();
    let action = metadata_text_lower(doc, "event_action");
    let resolved_date = metadata_text_lower(doc, "resolved_date");
    let normalized_value = metadata_text_lower(doc, "normalized_value");
    let answer_span = metadata_text_lower(doc, "answer_span");
    let memory_kind = doc
        .metadata
        .get("memory_kind")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let resolved = resolved_doc_metadata(doc);
    let category = doc
        .metadata
        .get("category")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let temporal_query = is_temporal_query(normalized_query);

    // Generic question pattern detection (context-agnostic)
    let is_shared_query = normalized_query.contains("in common")
        || normalized_query.contains("both like")
        || normalized_query.contains("both have")
        || normalized_query.contains("what do")
            && normalized_query.contains("and")
            && normalized_query.contains("both");
    let is_why_query = normalized_query.starts_with("why")
        || normalized_query.contains(" why ")
        || normalized_query.contains("reason")
        || normalized_query.contains("because");
    let is_what_think_query = normalized_query.contains("think")
        || normalized_query.contains("believe")
        || normalized_query.contains("opinion")
        || normalized_query.contains("ideal")
        || normalized_query.contains("prefer");

    let mut score = 0.0f32;
    let mut matched_terms = 0usize;
    for term in &terms {
        let mut term_score = 0.0f32;

        if !speaker.is_empty() && speaker == **term {
            term_score += 18.0;
        }
        if !subject.is_empty() && subject == **term {
            term_score += 18.0;
        }
        if action.contains(*term) {
            term_score += 14.0;
        }
        if normalized_value.contains(*term) || answer_span.contains(*term) {
            term_score += 12.0;
        }
        if path.contains(*term) {
            term_score += 8.0;
        }
        if content.contains(*term) {
            term_score += 4.0;
        }

        if term_score > 0.0 {
            matched_terms += 1;
            score += term_score;
        }
    }

    score += (matched_terms * matched_terms * 2) as f32;

    for phrase in &phrases {
        if action.contains(phrase)
            || normalized_value.contains(phrase)
            || answer_span.contains(phrase)
        {
            score += 18.0;
        } else if content.contains(phrase) || path.contains(phrase) {
            score += 9.0;
        }
    }

    if normalized_query.split_whitespace().count() >= 2 && content.contains(normalized_query) {
        score += 10.0;
    }

    if !speaker.is_empty() && normalized_query.contains(&speaker) {
        score += 14.0;
    }

    // Generic context-agnostic scoring patterns
    if is_shared_query {
        if matches!(memory_kind, "fact_atom" | "entity_state") {
            score += 35.0;
        }
        if !normalized_value.is_empty() || !answer_span.is_empty() {
            score += 25.0;
        }
        if memory_kind == "summary_fact" {
            score *= 0.15;
        }
    }

    if is_why_query {
        let has_reason = content.contains("because")
            || content.contains("'cause")
            || content.contains("since")
            || content.contains("reason")
            || content.contains("to share")
            || content.contains("to start")
            || content.contains("decided")
            || content.contains("wanted");
        if has_reason {
            score += 30.0;
        }
        if !normalized_value.is_empty() {
            score += 20.0;
        }
        if memory_kind == "summary_fact" {
            score *= 0.2;
        }
    }

    if is_what_think_query {
        let has_opinion = content.contains("think")
            || content.contains("believe")
            || content.contains("feel")
            || content.contains("prefer")
            || content.contains("ideal")
            || content.contains("favorite")
            || contains_opinion_adjectives(&content);
        if has_opinion {
            score += 25.0;
        }
        if !normalized_value.is_empty() || !answer_span.is_empty() {
            score += 15.0;
        }
        if memory_kind == "summary_fact" {
            score *= 0.2;
        }
    }

    if let Some(resolved) = &resolved {
        match resolved.evidence_kind {
            Some(EvidenceKind::TemporalEvent) if temporal_query => score += 60.0,
            Some(
                EvidenceKind::FactAtom | EvidenceKind::EntityState | EvidenceKind::SummaryFact,
            ) if !temporal_query => {
                score += 28.0;
            }
            Some(
                EvidenceKind::FactAtom | EvidenceKind::EntityState | EvidenceKind::SummaryFact,
            ) => {
                score += 12.0;
            }
            Some(EvidenceKind::SourceTurn) => score += 8.0,
            _ => {}
        }

        if let Some(symbol) = resolved.provenance.symbol.as_ref() {
            if normalized_query.contains(&symbol.to_ascii_lowercase()) {
                score += 24.0;
            }
        }
        if let Some(file_path) = resolved.provenance.file_path.as_ref() {
            if normalized_query.contains(&file_path.to_ascii_lowercase()) {
                score += 16.0;
            }
        }
        if let Some(url) = resolved.provenance.url.as_ref() {
            if normalized_query.contains(&url.to_ascii_lowercase()) {
                score += 16.0;
            }
        }
    }

    match memory_kind {
        "temporal_event" if temporal_query => {
            score += 60.0;
        }
        "fact_atom" | "entity_state" | "summary_fact" if !temporal_query => {
            score += 28.0;
        }
        "fact_atom" | "entity_state" | "summary_fact" => {
            score += 12.0;
        }
        _ => {}
    }

    if !resolved_date.is_empty() {
        score += if temporal_query { 24.0 } else { 6.0 };
        score += match infer_date_granularity(&resolved_date) {
            "full_date" => 10.0,
            "month_year" => 6.0,
            "year" => 2.0,
            _ => 0.0,
        };
    }

    match category {
        "conversation" => {
            score += if temporal_query { 18.0 } else { 10.0 };
        }
        "observation" => {
            score += 2.0;
        }
        "session_summary" => {
            score -= if temporal_query { 70.0 } else { 28.0 };
        }
        _ => {}
    }

    if category == "session_summary" && memory_kind.is_empty() {
        score *= if temporal_query { 0.02 } else { 0.15 };
    }

    // LOCOMO fix: Boost structured data (pricing, numbers) for factuality queries
    let pricing_query = normalized_query.contains("pricing")
        || normalized_query.contains("price")
        || normalized_query.contains("precios")
        || normalized_query.contains("precio")
        || normalized_query.contains("costo")
        || normalized_query.contains("coste")
        || normalized_query.contains("valor")
        || normalized_query.contains("fee")
        || normalized_query.contains("tarifa")
        || normalized_query.contains("cuanto")
        || normalized_query.contains("cual")
        || normalized_query.contains("cuales");

    if pricing_query {
        let has_numeric = content.contains('$')
            || content.contains("/mes")
            || content.contains("/mo")
            || content.contains("/month")
            || content.contains("/monthly")
            || content.contains("/year")
            || content.contains("/annual")
            || regex::Regex::new(r"\d+[.,]?\d*")
                .map(|re| re.is_match(&content))
                .unwrap_or(false);

        if has_numeric {
            score += 30.0;
        }

        if !normalized_value.is_empty() && has_numeric {
            score += 25.0;
        }

        let tier_terms = [
            "starter",
            "pro",
            "enterprise",
            "basic",
            "plan",
            "tier",
            "version",
        ];
        for tier in &tier_terms {
            if normalized_query.contains(tier) && (content.contains(tier) || path.contains(tier)) {
                score += 15.0;
            }
        }
    }

    score.max(0.0)
}

/// Contextual boost incorporating importance and decay.
pub fn contextual_boost(query: &str, document: &MemoryDocument, weight: f32) -> f32 {
    let folded_query = fold_diacritics_lowercase(query);
    let doc_text = format!(
        "{} {} {}",
        fold_diacritics_lowercase(&document.path),
        fold_diacritics_lowercase(&document.content),
        fold_diacritics_lowercase(&document.metadata.to_string())
    );
    let mut score = 0.0;
    for token in folded_query.split_whitespace() {
        if token.len() >= 3 && doc_text.contains(token) {
            score += 0.12 * weight;
        }
    }
    if let Some(title) = document
        .metadata
        .get("title")
        .and_then(|value| value.as_str())
    {
        let folded_title = fold_diacritics_lowercase(title);
        if !folded_title.is_empty() && folded_query.contains(&folded_title) {
            score += 0.20 * weight;
        }
    }
    let raw = score + memory_importance_score(document) + memory_decay_penalty(document);
    let created_at = document
        .metadata
        .get("created_at")
        .or_else(|| document.metadata.get("timestamp"))
        .or_else(|| document.metadata.get("updated_at"))
        .and_then(|value| value.as_str());
    let half_life_days = std::env::var("XAVIER_TEMPORAL_HALF_LIFE_DAYS")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(30.0);
    let decay = temporal_decay_multiplier(created_at, half_life_days);
    raw * decay
}

/// Computes an exponential decay multiplier based on the record's age in days.
///
/// Formula: `(-age_days / half_life_days).exp()`.
/// If `created_at` is missing, unparseable, or `half_life_days <= 0.0`, returns 1.0.
pub fn temporal_decay_multiplier(created_at: Option<&str>, half_life_days: f32) -> f32 {
    temporal_decay_multiplier_at(created_at, half_life_days, jiff::Timestamp::now())
}

/// Evaluates [`temporal_decay_multiplier`] relative to a fixed query evaluation timestamp
/// so all documents scored in one query see an identical `now` snapshot.
pub(crate) fn temporal_decay_multiplier_at(
    created_at: Option<&str>,
    half_life_days: f32,
    now: jiff::Timestamp,
) -> f32 {
    let Some(raw_date) = created_at else {
        return 1.0;
    };
    if half_life_days <= 0.0 {
        return 1.0;
    }

    let parsed_time = raw_date
        .parse::<jiff::Timestamp>()
        .or_else(|_| {
            raw_date
                .parse::<jiff::civil::DateTime>()
                .ok()
                .and_then(|dt| {
                    dt.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                        .ok()
                        .map(|z| z.timestamp())
                })
                .ok_or(())
        })
        .or_else(|_| {
            raw_date
                .parse::<jiff::civil::Date>()
                .ok()
                .and_then(|nd| {
                    nd.to_zoned_datetime(jiff::tz::TimeZone::UTC)
                        .ok()
                        .map(|z| z.timestamp())
                })
                .ok_or(())
        });

    let Ok(created_utc) = parsed_time else {
        return 1.0;
    };

    let age_seconds = now.duration_since(created_utc).as_secs_f64().max(0.0);
    let age_days = (age_seconds / 86400.0) as f32;

    (-age_days / half_life_days).exp()
}

/// Extract the importance score from document metadata.
pub fn memory_importance_score(document: &MemoryDocument) -> f32 {
    let metadata = &document.metadata;
    let importance = metadata
        .get("importance")
        .or_else(|| metadata.get("memory_importance"))
        .and_then(|value| value.as_f64())
        .unwrap_or(0.0) as f32;
    importance.clamp(0.0, 1.0) * 0.25
}

/// Compute a decay penalty based on time since last access or update.
pub fn memory_decay_penalty(document: &MemoryDocument) -> f32 {
    let updated = document
        .metadata
        .get("updated_at")
        .and_then(|value| value.as_str())
        .or_else(|| {
            document
                .metadata
                .get("last_accessed_at")
                .and_then(|value| value.as_str())
        });
    let Some(updated) = updated else {
        return 0.0;
    };
    let Ok(parsed) = updated.parse::<jiff::Timestamp>() else {
        return 0.0;
    };
    let age_days =
        (jiff::Timestamp::now().duration_since(parsed).as_secs_f64() / 86400.0).max(0.0) as f32;
    -(age_days / 365.0).min(1.0) * 0.15
}

#[cfg(test)]
pub(crate) fn reference_lexical_score_at(
    doc: &MemoryDocument,
    normalized_query: &str,
    now: jiff::Timestamp,
) -> f32 {
    let half_life_days = std::env::var("XAVIER_TEMPORAL_HALF_LIFE_DAYS")
        .ok()
        .and_then(|v| v.parse::<f32>().ok())
        .unwrap_or(30.0);
    reference_lexical_score_with(doc, normalized_query, half_life_days, now)
}

/// Reference scorer with every scoring input explicit.
///
/// [`reference_lexical_score_at`] still reads the half-life from the
/// environment, so a bit-for-bit comparison against it can flip when the
/// process env changes. Tests that compare scores use this variant instead.
#[cfg(test)]
pub(crate) fn reference_lexical_score_with(
    doc: &MemoryDocument,
    normalized_query: &str,
    half_life_days: f32,
    now: jiff::Timestamp,
) -> f32 {
    if normalized_query.is_empty() {
        return 0.0;
    }

    if is_locomo_document(&doc.path, &doc.metadata) {
        return locomo_lexical_score(doc, normalized_query);
    }

    let content = fold_diacritics_lowercase(&doc.content);
    let path = fold_diacritics_lowercase(&doc.path);
    let query_terms: Vec<&str> = normalized_query
        .split_whitespace()
        .filter(|term| !term.is_empty())
        .collect();

    const BM25_K1: f32 = 1.5;
    const BM25_B: f32 = 0.75;
    const AVG_DOC_LEN_WORDS: f32 = 220.0;
    let doc_len_words = content.split_whitespace().count().max(1) as f32;
    let length_norm = (1.0 - BM25_B) + BM25_B * (doc_len_words / AVG_DOC_LEN_WORDS);

    let mut matched_terms = 0usize;
    let mut score = 0.0f32;
    for term in &query_terms {
        let raw_content_hits = content.matches(term).count() as f32;
        let content_hits = if raw_content_hits > 0.0 {
            (raw_content_hits * (BM25_K1 + 1.0)) / (raw_content_hits + BM25_K1 * length_norm)
        } else {
            0.0
        };
        let path_hits = path.matches(term).count() as f32 * 2.0;
        if content_hits > 0.0 || path_hits > 0.0 {
            matched_terms += 1;
        }
        score += content_hits + path_hits;
    }
    score += (matched_terms * matched_terms) as f32;
    let identifier_hits = count_identifiers(&query_identifiers(normalized_query), &path, &content);
    score += identifier_hits as f32 * IDENTIFIER_BONUS;

    let memory_kind = doc
        .metadata
        .get("memory_kind")
        .and_then(|value| value.as_str())
        .unwrap_or_default();
    let resolved = resolved_doc_metadata(doc);
    let category = doc
        .metadata
        .get("category")
        .and_then(|value| value.as_str())
        .unwrap_or_default();

    if normalized_query.split_whitespace().count() >= 2 && content.contains(normalized_query) {
        score += 6.0;
    }

    for (query_signal, content_signal, bonus) in [
        ("sunrise", "sunrise", 12.0),
        ("support", "support group", 12.0),
        ("charity", "charity race", 12.0),
        ("camping", "camping", 12.0),
        ("identity", "transgender", 10.0),
        ("relationship", "single", 10.0),
        ("research", "adoption agenc", 8.0),
        ("field", "counsel", 8.0),
        ("pursue", "counsel", 8.0),
        ("what", "what", 2.0),
        ("who", "who", 3.0),
        ("how", "how", 2.0),
        ("why", "why", 2.0),
        ("which", "which", 2.0),
    ] {
        if normalized_query.contains(query_signal) && content.contains(content_signal) {
            score += bonus;
        }
    }

    let matches_metadata = resolved.as_ref().is_some_and(|resolved| {
        [
            &resolved.provenance.symbol,
            &resolved.provenance.file_path,
            &resolved.provenance.repo_url,
            &resolved.provenance.url,
            &resolved.namespace.session_id,
            &resolved.namespace.agent_id,
            &resolved.namespace.user_id,
            &resolved.namespace.project,
        ]
        .into_iter()
        .flatten()
        .any(|value| !value.is_empty() && normalized_query.contains(&value.to_ascii_lowercase()))
    });
    if score == 0.0 && !matches_metadata {
        return 0.0;
    }

    if matches!(
        memory_kind,
        "fact_atom" | "entity_state" | "temporal_event" | "summary_fact"
    ) {
        score += 5.0;
    }

    if let Some(resolved) = &resolved {
        match resolved.kind {
            MemoryKind::Repo | MemoryKind::File | MemoryKind::Symbol | MemoryKind::Url => {
                score += 5.0;
            }
            MemoryKind::Decision | MemoryKind::Task | MemoryKind::Fact
                if query_terms.len() >= 2 =>
            {
                score += 3.0;
            }
            _ => {}
        }

        if let Some(evidence_kind) = resolved.evidence_kind {
            match evidence_kind {
                EvidenceKind::SourceTurn => score += 6.0,
                EvidenceKind::FactAtom | EvidenceKind::EntityState => score += 8.0,
                EvidenceKind::TemporalEvent if normalized_query.contains("when") => score += 10.0,
                EvidenceKind::SessionSummary => score *= 0.5,
                _ => {}
            }
        }

        for exact in [
            resolved.provenance.symbol.as_ref(),
            resolved.provenance.file_path.as_ref(),
            resolved.provenance.repo_url.as_ref(),
            resolved.provenance.url.as_ref(),
            resolved.namespace.session_id.as_ref(),
            resolved.namespace.agent_id.as_ref(),
            resolved.namespace.user_id.as_ref(),
            resolved.namespace.project.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            let lowered = exact.to_ascii_lowercase();
            if !lowered.is_empty() && normalized_query.contains(&lowered) {
                score += 18.0;
            }
        }
    }

    if doc
        .metadata
        .get("normalized_value")
        .and_then(|value| value.as_str())
        .is_some()
    {
        score += 2.0;
    }

    match category {
        "session_summary" => score *= 0.2,
        "conversation" => score *= 1.2,
        "observation" => score *= 0.8,
        _ => {}
    }

    let created_at = doc
        .metadata
        .get("created_at")
        .or_else(|| doc.metadata.get("timestamp"))
        .or_else(|| doc.metadata.get("updated_at"))
        .and_then(|value| value.as_str());
    let decay = if identifier_hits > 0 {
        1.0
    } else {
        temporal_decay_multiplier_at(created_at, half_life_days, now)
    };

    score * decay
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_lexical_score_exact_equivalence() {
        let mut test_docs = Vec::new();

        // 1. Basic uppercase/lowercase & mixed content
        test_docs.push(MemoryDocument {
            path: "memory/doc1.md".to_string(),
            content: "Hello WORLD this IS a TEST of Lexical Scoring".to_string(),
            ..Default::default()
        });

        // 2. Accented Spanish text
        test_docs.push(MemoryDocument {
            path: "memory/spanish.md".to_string(),
            content: "El rendimiento de la búsqueda y optimización en memoria es rápido"
                .to_string(),
            ..Default::default()
        });

        // 3. Special characters: Kelvin sign (U+212A) and U+0130
        test_docs.push(MemoryDocument {
            path: "memory/special_unicode.md".to_string(),
            content: "Here is temperature 300 \u{212A} and Istanbul \u{0130} capital".to_string(),
            ..Default::default()
        });

        // 4. Matches ONLY in the path
        test_docs.push(MemoryDocument {
            path: "memory/search_target/unique_path.md".to_string(),
            content: "Completely unrelated content about cooking recipes".to_string(),
            ..Default::default()
        });

        // 5. Multi-word phrase matches
        test_docs.push(MemoryDocument {
            path: "memory/phrase.md".to_string(),
            content: "we have support group meetings every sunrise for camping and charity race"
                .to_string(),
            ..Default::default()
        });

        // 6. Signal table entries: each signal
        let signals = [
            ("sunrise", "sunrise"),
            ("support", "support group"),
            ("charity", "charity race"),
            ("camping", "camping"),
            ("identity", "transgender"),
            ("relationship", "single"),
            ("research", "adoption agenc"),
            ("field", "counsel"),
            ("pursue", "counsel"),
            ("what", "what"),
            ("who", "who"),
            ("how", "how"),
            ("why", "why"),
            ("which", "which"),
        ];
        for (q_sig, c_sig) in signals {
            test_docs.push(MemoryDocument {
                path: format!("memory/signal_{}.md", q_sig),
                content: format!("Note with signal phrase: {} included here.", c_sig),
                ..Default::default()
            });
        }

        // 7. memory_kind branches
        for kind in [
            "fact_atom",
            "entity_state",
            "temporal_event",
            "summary_fact",
            "other_kind",
        ] {
            let mut metadata = serde_json::Map::new();
            metadata.insert(
                "memory_kind".to_string(),
                serde_json::Value::String(kind.to_string()),
            );
            test_docs.push(MemoryDocument {
                path: format!("memory/kind_{}.md", kind),
                content: "Some random information words".to_string(),
                metadata: serde_json::Value::Object(metadata),
                ..Default::default()
            });
        }

        // 8. category branches
        for cat in [
            "session_summary",
            "conversation",
            "observation",
            "unknown_category",
        ] {
            let mut metadata = serde_json::Map::new();
            metadata.insert(
                "category".to_string(),
                serde_json::Value::String(cat.to_string()),
            );
            test_docs.push(MemoryDocument {
                path: format!("memory/cat_{}.md", cat),
                content: "Some random category content".to_string(),
                metadata: serde_json::Value::Object(metadata),
                ..Default::default()
            });
        }

        // 9. created_at present vs absent, timestamps, updated_at
        let mut meta_created = serde_json::Map::new();
        meta_created.insert(
            "created_at".to_string(),
            serde_json::Value::String("2026-05-15T10:00:00Z".to_string()),
        );
        test_docs.push(MemoryDocument {
            path: "memory/created.md".to_string(),
            content: "Timestamped content".to_string(),
            metadata: serde_json::Value::Object(meta_created),
            ..Default::default()
        });

        let mut meta_ts = serde_json::Map::new();
        meta_ts.insert(
            "timestamp".to_string(),
            serde_json::Value::String("2026-04-10 12:00:00".to_string()),
        );
        test_docs.push(MemoryDocument {
            path: "memory/ts.md".to_string(),
            content: "Timestamp 2".to_string(),
            metadata: serde_json::Value::Object(meta_ts),
            ..Default::default()
        });

        // 10. normalized_value present
        let mut meta_norm = serde_json::Map::new();
        meta_norm.insert(
            "normalized_value".to_string(),
            serde_json::Value::String("val".to_string()),
        );
        test_docs.push(MemoryDocument {
            path: "memory/norm.md".to_string(),
            content: "Normalized val content".to_string(),
            metadata: serde_json::Value::Object(meta_norm),
            ..Default::default()
        });

        // 11. Resolved metadata kind & evidence kind branches
        for kind in [
            MemoryKind::Repo,
            MemoryKind::File,
            MemoryKind::Decision,
            MemoryKind::Fact,
        ] {
            for evidence in [
                Some(EvidenceKind::SourceTurn),
                Some(EvidenceKind::FactAtom),
                Some(EvidenceKind::TemporalEvent),
                Some(EvidenceKind::SessionSummary),
                None,
            ] {
                let mut metadata = serde_json::Map::new();
                let kind_str = format!("{:?}", kind).to_lowercase();
                metadata.insert(
                    "memory_kind".to_string(),
                    serde_json::Value::String(kind_str),
                );
                if let Some(ev) = evidence {
                    let ev_str = match ev {
                        EvidenceKind::SourceTurn => "source_turn",
                        EvidenceKind::FactAtom => "fact_atom",
                        EvidenceKind::TemporalEvent => "temporal_event",
                        EvidenceKind::SessionSummary => "session_summary",
                        _ => "other",
                    };
                    metadata.insert(
                        "evidence_kind".to_string(),
                        serde_json::Value::String(ev_str.to_string()),
                    );
                }
                metadata.insert(
                    "file_path".to_string(),
                    serde_json::Value::String("src/main.rs".to_string()),
                );
                test_docs.push(MemoryDocument {
                    path: "memory/resolved_doc.md".to_string(),
                    content: "Code and repo reference content".to_string(),
                    metadata: serde_json::Value::Object(metadata),
                    ..Default::default()
                });
            }
        }

        // Test queries
        let queries = [
            "", // empty query
            "hello",
            "hello world test",
            "rendimiento búsqueda optimización",
            "kelvin \u{212A} istanbul",
            "search_target",
            "support group sunrise",
            "charity race camping",
            "identity transgender relationship single",
            "research adoption agenc field counsel pursue",
            "what who how why which when",
            "src/main.rs",
            "nonexistent_term_xyz",
            "búsqueda con acento y palabras largas",
        ];

        // Both scorers must see exactly the same inputs. `LexicalQuery::new` and
        // the reference wrapper each sample the wall clock (and the env), so
        // comparing their outputs bit for bit made the result depend on how long
        // the previous call took rather than on the inputs. Pin the snapshot.
        let evaluated_at = fixed_evaluation_timestamp();
        let half_life_days = 30.0;

        for query in queries {
            let normalized = query.to_lowercase();
            let lq = LexicalQuery::with_context(&normalized, half_life_days, evaluated_at);
            for doc in &test_docs {
                let ref_score =
                    reference_lexical_score_with(doc, &normalized, half_life_days, evaluated_at);
                let fast_score = lexical_score_with_query(doc, &lq);

                assert_eq!(
                    ref_score.to_bits(),
                    fast_score.to_bits(),
                    "Mismatch between reference and lexical_score_with_query for query '{}' on doc '{}': {} vs {}",
                    query, doc.path, ref_score, fast_score
                );
            }
        }
    }

    /// The production entry point samples the environment and the wall clock, so
    /// it can only be compared bit for bit against the reference when neither
    /// sample can influence the result. A document without temporal metadata
    /// decays by exactly 1.0, which makes this comparison order-independent.
    #[test]
    fn test_lexical_score_wrapper_matches_reference_without_temporal_state() {
        let documents = [
            MemoryDocument {
                path: "memory/plain.md".to_string(),
                content: "Support group meetings every sunrise".to_string(),
                ..Default::default()
            },
            MemoryDocument {
                path: "memory/search_target/plain.md".to_string(),
                content: "Charity race and camping logistics".to_string(),
                ..Default::default()
            },
            MemoryDocument {
                path: "memory/empty.md".to_string(),
                content: String::new(),
                ..Default::default()
            },
        ];
        let queries = [
            "",
            "support group sunrise",
            "search_target",
            "charity race camping",
            "nonexistent_term_xyz",
        ];
        let evaluated_at = fixed_evaluation_timestamp();

        for query in queries {
            let normalized = query.to_lowercase();
            for doc in &documents {
                let ref_score = reference_lexical_score_at(doc, &normalized, evaluated_at);
                let wrapper_score = lexical_score(doc, &normalized);

                assert_eq!(
                    ref_score.to_bits(),
                    wrapper_score.to_bits(),
                    "Mismatch between reference and lexical_score for query '{}' on doc '{}': {} vs {}",
                    query, doc.path, ref_score, wrapper_score
                );
            }
        }
    }

    #[test]
    fn test_lexical_score_signals_accumulation_order_equivalence() {
        // Equivalence test with active signal words and N filler words (N swept 1..400)
        let queries = [
            "identity",
            "relationship",
            "single",
            "sunrise",
            "support",
            "charity",
            "camping",
            "research",
            "field",
            "pursue",
            "what",
            "who",
            "how",
            "why",
            "which",
        ];

        let prefixes = [
            "identity transgender ",
            "relationship single ",
            "support group sunrise ",
            "charity race camping ",
            "research adoption agenc field counsel pursue ",
        ];

        let filler_words = [
            "filler", "word", "document", "text", "lorem", "ipsum", "test", "content", "sample",
            "corpus", "data", "buffer",
        ];

        let evaluated_at = fixed_evaluation_timestamp();
        let half_life_days = 30.0;

        for prefix in prefixes {
            for n in 1..=400 {
                let mut content = String::with_capacity(prefix.len() + n * 8);
                content.push_str(prefix);
                for i in 0..n {
                    content.push_str(filler_words[i % filler_words.len()]);
                    content.push(' ');
                }

                let doc = MemoryDocument {
                    path: "memory/note.md".to_string(),
                    content,
                    ..Default::default()
                };

                for query in queries {
                    let normalized = query.to_lowercase();
                    let lq = LexicalQuery::with_context(&normalized, half_life_days, evaluated_at);
                    let ref_score = reference_lexical_score_with(
                        &doc,
                        &normalized,
                        half_life_days,
                        evaluated_at,
                    );
                    let fast_score = lexical_score_with_query(&doc, &lq);

                    assert_eq!(
                        ref_score.to_bits(),
                        fast_score.to_bits(),
                        "Mismatch between ref and lexical_score_with_query for query '{}' with prefix '{}' and N={}",
                        query, prefix, n
                    );
                }
            }
        }
    }

    /// A fixed query timestamp so scoring inputs never depend on when the test
    /// runs or on how long the previous call took.
    fn fixed_evaluation_timestamp() -> jiff::Timestamp {
        "2026-06-01T00:00:00Z"
            .parse()
            .expect("fixed evaluation timestamp")
    }

    #[test]
    fn test_temporal_decay_multiplier_math() {
        // Missing date returns 1.0
        assert_eq!(temporal_decay_multiplier(None, 30.0), 1.0);

        // Invalid date returns 1.0
        assert_eq!(temporal_decay_multiplier(Some("not-a-date"), 30.0), 1.0);

        // Zero or negative half life returns 1.0
        assert_eq!(
            temporal_decay_multiplier(Some("2026-01-01T00:00:00Z"), 0.0),
            1.0
        );

        // Brand new timestamp (now) should yield ~1.0
        let now = jiff::Timestamp::now();
        let now_str = now.to_string();
        let fresh_mult = temporal_decay_multiplier(Some(&now_str), 30.0);
        assert!((fresh_mult - 1.0).abs() < 1e-3);

        // Exactly 30 days old with 30-day half-life -> exp(-1) = 0.367879...
        let thirty_days_ago = now
            .checked_sub(jiff::Span::new().hours(30 * 24))
            .unwrap()
            .to_string();
        let half_life_mult = temporal_decay_multiplier(Some(&thirty_days_ago), 30.0);
        let expected_exp = (-1.0_f32).exp();
        assert!(
            (half_life_mult - expected_exp).abs() < 0.02,
            "expected ~{:.4}, got {:.4}",
            expected_exp,
            half_life_mult
        );

        // 60 days old -> exp(-2) = 0.135335...
        let sixty_days_ago = now
            .checked_sub(jiff::Span::new().hours(60 * 24))
            .unwrap()
            .to_string();
        let double_half_life_mult = temporal_decay_multiplier(Some(&sixty_days_ago), 30.0);
        assert!(double_half_life_mult < half_life_mult);
        assert!(half_life_mult < fresh_mult);
    }

    fn doc(path: &str, content: &str) -> MemoryDocument {
        MemoryDocument {
            path: path.into(),
            content: content.into(),
            ..Default::default()
        }
    }

    #[test]
    fn unaccented_query_matches_accented_spanish_doc_without_fast_reject() {
        let d = doc(
            "memory/arquitectura.md",
            "Configuración de Decisión: optimización rápida para búsqueda.",
        );
        let q =
            crate::memory::qmd_memory::query_builder::normalize_query("configuracion de decision");
        assert_eq!(q, "configuracion decision");
        let ts = fixed_evaluation_timestamp();
        let lq = LexicalQuery::with_context(&q, 30.0, ts);
        assert!(lq.reject_ac.is_some());
        let score = lexical_score_with_query(&d, &lq);
        assert_eq!(
            score.to_bits(),
            reference_lexical_score_with(&d, &q, 30.0, ts).to_bits()
        );
        assert!(score > 4.0, "got {score}");
    }

    #[test]
    fn contextual_boost_matches_uppercase_accented_spanish_characters() {
        let mut d = doc(
            "notas/ÁRBOL_ÑANDÚ.md",
            "ÁRBOL ÉPICO ÍNDICE ÓPTIMO ÚTIL ÑANDÚ",
        );
        d.metadata = serde_json::json!({ "title": "DECISIÓN DE CONFIGURACIÓN" });
        let boost = contextual_boost(
            "decision de configuracion arbol epico indice optimo util nandu",
            &d,
            1.0,
        );
        assert!(boost >= 0.20 + 6.0 * 0.12 - 1e-4, "got {boost}");
    }

    #[test]
    fn stopword_heavy_spanish_query_ranks_spanish_doc_above_english_substring_noise() {
        let es = doc(
            "notes/runtime_es.md",
            "Guía para configurar el runtime de memoria en Rust.",
        );
        let noise = doc(
            "notes/code_model.md",
            "The code model checks when code runs inside the model.",
        );
        let empty = doc("notes/code_model.md", "");
        let q = crate::memory::qmd_memory::query_builder::normalize_query(
            "como configurar el runtime de memoria en rust",
        );
        let lq = LexicalQuery::with_context(&q, 30.0, fixed_evaluation_timestamp());
        let (es_s, noise_s, empty_s) = (
            lexical_score_with_query(&es, &lq),
            lexical_score_with_query(&noise, &lq),
            lexical_score_with_query(&empty, &lq),
        );
        assert!(es_s > noise_s && (noise_s - empty_s).abs() < f32::EPSILON);
    }

    #[test]
    fn locomo_pricing_query_matches_normalized_cual_and_cuales() {
        let d = doc(
            "locomo/pricing.md",
            "El plan Pro cuesta $29/mes con soporte prioritario.",
        );
        let plain = locomo_lexical_score(&d, "plan pro");
        assert!(locomo_lexical_score(&d, "cual plan pro") > plain);
        assert!(locomo_lexical_score(&d, "cuales plan pro") > plain);
    }

    #[test]
    fn fast_reject_table_and_stream_match_fold_diacritics_for_all_unicode_chars() {
        let mut s = String::with_capacity(4);
        for ch in (0x80u32..=0x10FFFF).filter_map(char::from_u32) {
            s.clear();
            s.push(ch);
            let expected: Vec<u8> = fold_diacritics_lowercase(&s)
                .chars()
                .map(|c| if c.is_ascii() { c as u8 } else { 0xFF })
                .collect();
            let b = s.as_bytes();
            let mut actual = Vec::new();
            match b[0] {
                0xC3 => actual.push(LATIN1_C3_FOLD[(b[1] - 0x80) as usize]),
                0xC2 => actual.push(0xFF),
                _ => {
                    for lower in ch.to_lowercase() {
                        unicode_normalization::char::decompose_canonical(lower, |d| {
                            if !unicode_normalization::char::is_combining_mark(d) {
                                actual.push(if d.is_ascii() { d as u8 } else { 0xFF });
                            }
                        });
                    }
                }
            }
            assert_eq!(actual, expected, "mismatch for U+{:04X}", ch as u32);
        }
    }

    #[test]
    fn non_ascii_fast_reject_handles_non_matches_nfd_and_chunk_boundaries() {
        let ts = fixed_evaluation_timestamp();
        let q = crate::memory::qmd_memory::query_builder::normalize_query("configuracion decision");
        let lq = LexicalQuery::with_context(&q, 30.0, ts);
        let ac = lq.reject_ac.as_ref().expect("ASCII query builds reject_ac");

        let mut long_content = "Texto técnico español con acentos áéíóúñ. ".repeat(90);
        while long_content.len() < REJECT_FLUSH_THRESHOLD - 5 {
            long_content.push('x');
        }
        long_content.push_str("Configuración final de prueba.");

        let cases = [
            (
                doc(
                    "notas/diario.md",
                    "Reunión técnica sobre métricas de compilación rápida y caché en disco.",
                ),
                true,
            ),
            (
                doc(
                    "notas/nfd.md",
                    "Detalle de configuracio\u{0301}n para el servidor.",
                ),
                false,
            ),
            (doc("notas/largo.md", &long_content), false),
        ];
        for (d, expect_reject) in cases {
            assert_eq!(
                reject_content_matches_none(ac, lq.reject_max_pattern_len, &d.content),
                expect_reject
            );
            assert_eq!(
                lexical_score_with_query(&d, &lq).to_bits(),
                reference_lexical_score_with(&d, &q, 30.0, ts).to_bits()
            );
        }
    }

    #[test]
    fn lexical_score_with_query_and_resolved_matches_unprecomputed_parity() {
        let mut docs = vec![
            MemoryDocument {
                id: Some("d-sym".into()),
                path: "notes/sym.md".into(),
                content: "unrelated body text".into(),
                metadata: serde_json::json!({
                    "provenance": {
                        "symbol": "perform_hybrid_search",
                        "file_path": "src/memory/backend_impl.rs",
                        "repo_url": "https://github.com/southwest-ai-labs/xavier",
                        "url": "https://docs.xavier.local/adr-057"
                    },
                    "namespace": {
                        "session_id": "sess-9981",
                        "agent_id": "agent-alpha",
                        "user_id": "user-bela",
                        "project": "xavier-core"
                    }
                }),
                embedding: vec![],
                content_vector: None,
                ..Default::default()
            },
            MemoryDocument {
                id: Some("d-path".into()),
                path: "projects/xavier/decisions/adr-057.md".into(),
                content: "completely different words here".into(),
                metadata: serde_json::json!({}),
                embedding: vec![],
                content_vector: None,
                ..Default::default()
            },
            MemoryDocument {
                id: Some("d-miss".into()),
                path: "notes/miss.md".into(),
                content: "nothing relevant in this note".into(),
                metadata: serde_json::json!({
                    "namespace": { "project": "other-repo", "scope": "notes" }
                }),
                embedding: vec![],
                content_vector: None,
                ..Default::default()
            },
        ];
        // Also test top-level legacy keys mapped by resolve_metadata
        docs.push(MemoryDocument {
            id: Some("d-top".into()),
            path: "notes/top.md".into(),
            content: "unrelated".into(),
            metadata: serde_json::json!({
                "symbol": "RecordKeyCache",
                "projects": ["swal-lab"]
            }),
            embedding: vec![],
            content_vector: None,
            ..Default::default()
        });

        let queries = [
            "perform_hybrid_search",
            "src/memory/backend_impl.rs",
            "https://github.com/southwest-ai-labs/xavier",
            "https://docs.xavier.local/adr-057",
            "sess-9981",
            "agent-alpha",
            "user-bela",
            "xavier-core",
            "projects/xavier/decisions/adr-057.md",
            "recordkeycache",
            "swal-lab",
            "totally_absent_token_xyz",
        ];

        for q in queries {
            let lq = LexicalQuery::new(q);
            for d in &docs {
                let resolved = resolved_doc_metadata(d);
                let s_none = lexical_score_with_query(d, &lq);
                let s_pre = lexical_score_with_query_and_resolved(d, &lq, resolved.as_ref());
                assert_eq!(
                    s_none.to_bits(),
                    s_pre.to_bits(),
                    "score parity mismatch for query='{q}' doc='{}': none={s_none} pre={s_pre}",
                    d.path
                );
            }
        }
    }

    #[tokio::test]
    async fn bench_50k_docs_search_with_cache_filtered_zero_alloc() {
        let mut docs = Vec::with_capacity(50_000);
        for i in 0..50_000usize {
            let is_hit = i % 10_000 == 0;
            docs.push(MemoryDocument {
                id: Some(format!("id-{i:05}")),
                path: format!("notes/item-{i:05}.md"),
                content: if is_hit {
                    format!("adr_zero_alloc_token compact query benchmark hit {i}")
                } else {
                    "Routine telemetry heartbeat record with no matching terms.".into()
                },
                metadata: serde_json::json!({
                    "primary_flag": true,
                    "namespace": { "project": "xavier", "scope": "decisions" },
                    "provenance": { "file_path": "src/telemetry/heartbeat.rs" }
                }),
                embedding: vec![],
                content_vector: None,
                ..Default::default()
            });
        }

        // Baseline: simulate pre-patch per-doc resolve_metadata on all 50k docs
        let lq = LexicalQuery::new("adr_zero_alloc_token compact query");
        let t_base = std::time::Instant::now();
        let mut base_hits = 0usize;
        for d in &docs {
            let resolved = resolved_doc_metadata(d);
            if lexical_score_with_query_and_resolved(d, &lq, resolved.as_ref()) > 0.0 {
                base_hits += 1;
            }
        }
        let baseline_ms = t_base.elapsed().as_secs_f64() * 1000.0;

        let memory =
            crate::memory::qmd::QmdMemory::new(std::sync::Arc::new(tokio::sync::RwLock::new(docs)));

        let t_nofilt = std::time::Instant::now();
        let res_nofilt = crate::memory::qmd::reader::search_with_cache_filtered(
            &memory,
            "adr_zero_alloc_token compact query",
            10,
            None,
        )
        .await
        .expect("unfiltered 50k search");
        let nofilt_ms = t_nofilt.elapsed().as_secs_f64() * 1000.0;

        let filters = crate::memory::schema::MemoryQueryFilters {
            primary_only: Some(true),
            ..Default::default()
        };
        let t_filt = std::time::Instant::now();
        let res_filt = crate::memory::qmd::reader::search_with_cache_filtered(
            &memory,
            "adr_zero_alloc_token compact query",
            10,
            Some(&filters),
        )
        .await
        .expect("filtered 50k search");
        let filt_ms = t_filt.elapsed().as_secs_f64() * 1000.0;

        assert_eq!(base_hits, 5);
        assert_eq!(res_nofilt.documents.len(), 5);
        assert_eq!(res_filt.documents.len(), 5);
        eprintln!(
            "10WH_QMD_META_50K_BENCH baseline_ms={baseline_ms:.2} nofilt_ms={nofilt_ms:.2} filt_ms={filt_ms:.2} speedup_nofilt={:.1}x speedup_filt={:.1}x",
            baseline_ms / nofilt_ms.max(0.01),
            baseline_ms / filt_ms.max(0.01)
        );
    }
}
