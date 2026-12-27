//! Retrieval scoring and ranking algorithms
//!
//! Provides pure, I/O-free scoring logic for working, episodic, and semantic memories.

use crate::types::{ContextZone, EntityRecord, MemoryDocument, ScoredResult, SessionSummary};
use jiff::Timestamp;

pub const EXACT_PHRASE_MATCH_BONUS: f32 = 0.5;
pub const TERM_MATCH_BONUS: f32 = 0.1;
pub const TERM_OCCURRENCE_BONUS: f32 = 0.05;
pub const MAX_TERM_OCCURRENCE_BONUS: f32 = 0.3;
pub const EVENT_PHRASE_MATCH_BONUS: f32 = 0.3;
pub const EVENT_TERM_MATCH_BONUS: f32 = 0.05;

pub const EXACT_ENTITY_MATCH_SCORE: f32 = 1.0;
pub const PARTIAL_ENTITY_MATCH_SCORE: f32 = 0.7;
pub const ENTITY_DESCRIPTION_MATCH_SCORE: f32 = 0.4;
pub const ENTITY_DESCRIPTION_TERM_BONUS: f32 = 0.1;
pub const ENTITY_ALIAS_MATCH_SCORE: f32 = 0.6;
pub const SEMANTIC_CONFIDENCE_MULTIPLIER: f32 = 0.5;

pub const DEFAULT_SUPERSEDED_PENALTY: f32 = 0.35;
pub const DEFAULT_DEPRECATED_PENALTY: f32 = 0.50;
pub const MIN_LIFECYCLE_PENALTY: f32 = 0.01;
pub const ENV_SUPERSEDED_PENALTY: &str = "XAVIER_SUPERSEDED_PENALTY";
pub const ENV_DEPRECATED_PENALTY: &str = "XAVIER_DEPRECATED_PENALTY";
const MAX_FRONTMATTER_LINES: usize = 64;
const MAX_HEADER_NON_EMPTY_LINES: usize = 8;
const MAX_HEADER_SCAN_LINES: usize = 64;

/// Lifecycle status of a memory document used for deterministic retrieval demotion.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LifecycleStatus {
    Active,
    Deprecated,
    Superseded,
}

/// Resolved lifecycle penalty multipliers read once per query (or configured explicitly)
/// and passed into per-document scoring loops.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LifecyclePenalties {
    pub superseded: f32,
    pub deprecated: f32,
}

impl Default for LifecyclePenalties {
    fn default() -> Self {
        Self {
            superseded: DEFAULT_SUPERSEDED_PENALTY,
            deprecated: DEFAULT_DEPRECATED_PENALTY,
        }
    }
}

impl LifecyclePenalties {
    /// Identity multipliers (1.0 for all statuses) used when a downstream stage owns the penalty.
    pub const NONE: Self = Self {
        superseded: 1.0,
        deprecated: 1.0,
    };

    /// Create clamped multipliers from explicit values.
    pub fn new(superseded: f32, deprecated: f32) -> Self {
        Self {
            superseded: clamp_lifecycle_penalty(superseded, DEFAULT_SUPERSEDED_PENALTY),
            deprecated: clamp_lifecycle_penalty(deprecated, DEFAULT_DEPRECATED_PENALTY),
        }
    }

    /// Read `XAVIER_SUPERSEDED_PENALTY` and `XAVIER_DEPRECATED_PENALTY` once per query.
    pub fn from_env() -> Self {
        Self {
            superseded: env_lifecycle_penalty(ENV_SUPERSEDED_PENALTY, DEFAULT_SUPERSEDED_PENALTY),
            deprecated: env_lifecycle_penalty(ENV_DEPRECATED_PENALTY, DEFAULT_DEPRECATED_PENALTY),
        }
    }

    /// Return the multiplier for a detected [`LifecycleStatus`].
    pub fn multiplier_for_status(self, status: LifecycleStatus) -> f32 {
        match status {
            LifecycleStatus::Active => 1.0,
            LifecycleStatus::Deprecated => self.deprecated,
            LifecycleStatus::Superseded => self.superseded,
        }
    }

    /// Compute the lifecycle penalty multiplier for raw content and optional metadata.
    pub fn penalty_for(self, content: &str, metadata: Option<&serde_json::Value>) -> f32 {
        self.multiplier_for_status(detect_lifecycle_status(content, metadata))
    }

    /// Compute the lifecycle penalty multiplier for a [`MemoryDocument`].
    pub fn penalty_for_doc(self, doc: &MemoryDocument) -> f32 {
        self.penalty_for(&doc.content, Some(&doc.metadata))
    }
}

fn clean_token(raw: &str) -> String {
    raw.trim()
        .trim_matches(['"', '\'', '*', '_'])
        .trim()
        .to_ascii_lowercase()
}

fn is_non_empty_superseded_value(raw: &str) -> bool {
    let v = clean_token(raw);
    !v.is_empty() && !matches!(v.as_str(), "null" | "~" | "none" | "false")
}

fn status_from_label(raw: &str) -> LifecycleStatus {
    let v = clean_token(raw);
    if v.contains("superseded") {
        LifecycleStatus::Superseded
    } else if v.contains("deprecated") {
        LifecycleStatus::Deprecated
    } else {
        LifecycleStatus::Active
    }
}

fn merge_status(cur: LifecycleStatus, next: LifecycleStatus) -> LifecycleStatus {
    match (cur, next) {
        (LifecycleStatus::Superseded, _) | (_, LifecycleStatus::Superseded) => {
            LifecycleStatus::Superseded
        }
        (LifecycleStatus::Deprecated, _) | (_, LifecycleStatus::Deprecated) => {
            LifecycleStatus::Deprecated
        }
        _ => LifecycleStatus::Active,
    }
}

fn clamp_lifecycle_penalty(value: f32, default: f32) -> f32 {
    if value.is_finite() {
        value.clamp(MIN_LIFECYCLE_PENALTY, 1.0)
    } else {
        default
    }
}

fn env_lifecycle_penalty(var_name: &str, default: f32) -> f32 {
    std::env::var(var_name)
        .ok()
        .and_then(|raw| raw.trim().parse::<f32>().ok())
        .map(|v| clamp_lifecycle_penalty(v, default))
        .unwrap_or(default)
}

fn parse_kv_status(key: &str, val: &str) -> LifecycleStatus {
    match clean_token(key).as_str() {
        "status" | "lifecycle" | "lifecycle_status" => status_from_label(val),
        "superseded_by" if is_non_empty_superseded_value(val) => LifecycleStatus::Superseded,
        "superseded" if val.trim().eq_ignore_ascii_case("true") => LifecycleStatus::Superseded,
        "deprecated" if val.trim().eq_ignore_ascii_case("true") => LifecycleStatus::Deprecated,
        _ => LifecycleStatus::Active,
    }
}

fn has_superseded_badge(lower: &str) -> bool {
    lower.contains("[superseded]")
        || lower.contains("(superseded)")
        || lower.contains("**superseded")
}

fn has_deprecated_badge(lower: &str) -> bool {
    lower.contains("deprecated / archived")
        || lower.contains("[deprecated]")
        || lower.contains("(deprecated)")
        || lower.contains("**deprecated")
}

fn matches_marker_prefix(line: &str, word: &str) -> bool {
    let Some(rest) = line.strip_prefix(word) else {
        return false;
    };
    let rest = rest.trim_start();
    rest.is_empty()
        || rest.starts_with([':', '-', '—', '–', '/'])
        || (word == "superseded" && rest.starts_with("by"))
}

/// Detect whether a document is `SUPERSEDED`, `DEPRECATED`, or `Active` using only
/// structured metadata, YAML frontmatter, and leading header/banner markers.
/// Body prose mentioning deprecation or superseding is intentionally ignored.
pub fn detect_lifecycle_status(
    content: &str,
    metadata: Option<&serde_json::Value>,
) -> LifecycleStatus {
    let mut status = LifecycleStatus::Active;

    if let Some(meta) = metadata {
        let sup_by = meta.get("superseded_by").is_some_and(|v| match v {
            serde_json::Value::String(s) => is_non_empty_superseded_value(s),
            serde_json::Value::Array(a) => !a.is_empty(),
            serde_json::Value::Bool(b) => *b,
            _ => false,
        });
        if sup_by || meta.get("superseded").and_then(|v| v.as_bool()) == Some(true) {
            return LifecycleStatus::Superseded;
        }
        for key in ["status", "lifecycle_status"] {
            if let Some(val) = meta.get(key).and_then(|v| v.as_str()) {
                status = merge_status(status, status_from_label(val));
            }
        }
        if meta.get("deprecated").and_then(|v| v.as_bool()) == Some(true) {
            status = merge_status(status, LifecycleStatus::Deprecated);
        }
        if status == LifecycleStatus::Superseded {
            return status;
        }
    }

    let stripped = content.trim_start_matches('\u{feff}');
    let mut lines = stripped.lines();
    let mut body_lines = stripped.lines();

    if lines.next().is_some_and(|l| l.trim() == "---") {
        let mut fm_status = LifecycleStatus::Active;
        let mut closed = false;
        for line in lines.by_ref().take(MAX_FRONTMATTER_LINES) {
            if matches!(line.trim(), "---" | "...") {
                closed = true;
                break;
            }
            if let Some((k, v)) = line.split_once(':') {
                fm_status = merge_status(fm_status, parse_kv_status(k, v));
            }
        }
        if closed {
            status = merge_status(status, fm_status);
            if status == LifecycleStatus::Superseded {
                return status;
            }
            body_lines = lines;
        }
    }

    for trimmed in body_lines
        .take(MAX_HEADER_SCAN_LINES)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(MAX_HEADER_NON_EMPTY_LINES)
    {
        let lower = trimmed.to_ascii_lowercase();
        if has_superseded_badge(&lower) {
            return LifecycleStatus::Superseded;
        }
        if has_deprecated_badge(&lower) {
            status = merge_status(status, LifecycleStatus::Deprecated);
        }
        let cleaned = trimmed.trim_start_matches(|c: char| {
            c.is_whitespace() || matches!(c, '>' | '#' | '-' | '*' | '_')
        });
        let cl = cleaned.to_ascii_lowercase();
        if let Some((k, v)) = cleaned.split_once(':') {
            status = merge_status(status, parse_kv_status(k, v));
        }
        if matches_marker_prefix(&cl, "superseded") {
            return LifecycleStatus::Superseded;
        }
        if matches_marker_prefix(&cl, "deprecated") {
            status = merge_status(status, LifecycleStatus::Deprecated);
        }
        if trimmed.starts_with('#') || trimmed.starts_with('>') {
            for tok in trimmed.split(|c: char| !c.is_ascii_alphanumeric()) {
                if tok == "SUPERSEDED" {
                    return LifecycleStatus::Superseded;
                }
                if tok == "DEPRECATED" {
                    status = merge_status(status, LifecycleStatus::Deprecated);
                }
            }
        }
    }

    status
}

/// Pure lifecycle penalty helper using explicit multipliers clamped to `(0.0, 1.0]`.
pub fn lifecycle_penalty_with_multipliers(
    content: &str,
    metadata: Option<&serde_json::Value>,
    superseded_penalty: f32,
    deprecated_penalty: f32,
) -> f32 {
    LifecyclePenalties::new(superseded_penalty, deprecated_penalty).penalty_for(content, metadata)
}

/// Deterministic lifecycle penalty multiplier for a document's content and optional metadata,
/// honoring `XAVIER_SUPERSEDED_PENALTY` and `XAVIER_DEPRECATED_PENALTY` with safe `(0.0, 1.0]` clamping.
pub fn lifecycle_status_penalty(content: &str, metadata: Option<&serde_json::Value>) -> f32 {
    LifecyclePenalties::from_env().penalty_for(content, metadata)
}

/// Deterministic lifecycle penalty multiplier for a [`MemoryDocument`].
pub fn document_lifecycle_penalty(doc: &MemoryDocument) -> f32 {
    LifecyclePenalties::from_env().penalty_for_doc(doc)
}

pub struct WorkingScoringParams<'a> {
    pub query_lower: &'a str,
    pub query_terms: &'a [&'a str],
    pub active_zones: Option<&'a Vec<ContextZone>>,
    pub zone_boost_multiplier: f32,
    pub zone_penalty_multiplier: f32,
    pub now: Timestamp,
    pub recency_weight: f32,
    pub half_life_hours: f32,
    pub lifecycle_penalties: LifecyclePenalties,
}

/// Extract temporal anchor from string representation.
pub fn extract_temporal_anchor(s: &str) -> Option<Timestamp> {
    s.parse::<Timestamp>().ok()
}

/// Calculate recency decay using half life in days.
pub fn recency_decay(updated_at_ms: i64, now: Timestamp, half_life_days: f32) -> f32 {
    let updated_at = Timestamp::from_millisecond(updated_at_ms).unwrap_or(now);
    let elapsed_days = (now.duration_since(updated_at).as_secs_f64() / 86400.0).max(0.0) as f32;
    if half_life_days <= 0.0 {
        return 1.0;
    }
    (-elapsed_days / half_life_days).exp()
}

/// Calculate recency boost factor.
pub fn calculate_recency_boost_factor(
    updated_at_ms: Option<i64>,
    now: Timestamp,
    recency_weight: f32,
    half_life_hours: f32,
) -> f32 {
    if recency_weight <= 0.0 {
        return 1.0;
    }
    let Some(updated_at_ms) = updated_at_ms else {
        return 1.0;
    };
    let updated_at = Timestamp::from_millisecond(updated_at_ms).unwrap_or(now);
    let age_hours = (now.duration_since(updated_at).as_secs_f64() / 3600.0).max(0.0) as f32;
    if half_life_hours <= 0.0 {
        return 1.0 + recency_weight;
    }
    1.0 + (recency_weight * (-age_hours / half_life_hours).exp())
}

/// Score single working document.
pub fn score_single_working(
    doc: &MemoryDocument,
    params: &WorkingScoringParams<'_>,
) -> Option<ScoredResult> {
    let content_lower = doc.content.to_lowercase();
    let mut score = 0.0_f32;
    if content_lower.contains(params.query_lower) {
        score += EXACT_PHRASE_MATCH_BONUS;
    }
    for term in params.query_terms {
        if content_lower.contains(term) {
            score += TERM_MATCH_BONUS;
            let count = content_lower.matches(term).count() as f32;
            score += (count * TERM_OCCURRENCE_BONUS).min(MAX_TERM_OCCURRENCE_BONUS);
        }
    }
    if score > 0.0 {
        let doc_zone = doc
            .metadata
            .get("zone")
            .and_then(|v| v.as_str())
            .map(ContextZone::parse)
            .unwrap_or(ContextZone::Atomic);
        let mut final_score = score.min(1.0);
        if let Some(active) = params.active_zones {
            if active.contains(&doc_zone) {
                final_score *= params.zone_boost_multiplier;
            } else {
                final_score *= params.zone_penalty_multiplier;
            }
        }
        let updated_at_ms = doc
            .metadata
            .get("updated_at")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse::<Timestamp>().ok())
            .map(|dt| dt.as_millisecond());
        let recency = calculate_recency_boost_factor(
            updated_at_ms,
            params.now,
            params.recency_weight,
            params.half_life_hours,
        );
        final_score *= recency;
        final_score *= params.lifecycle_penalties.penalty_for_doc(doc);
        Some(ScoredResult {
            id: doc.id.clone().unwrap_or_default(),
            content: doc.content.clone(),
            score: final_score,
            source: "working".to_string(),
            path: doc.path.clone(),
            updated_at: updated_at_ms,
            zone: Some(doc_zone.as_str().to_string()),
        })
    } else {
        None
    }
}

/// Score single episodic session summary.
pub fn score_single_episodic(
    session: &SessionSummary,
    query_lower: &str,
    query_terms: &[&str],
    now: Timestamp,
    recency_weight: f32,
    half_life_hours: f32,
) -> Option<ScoredResult> {
    let summary_lower = session.summary.to_lowercase();
    let mut score = 0.0_f32;
    if summary_lower.contains(query_lower) {
        score += EXACT_PHRASE_MATCH_BONUS;
    }
    for term in query_terms {
        if summary_lower.contains(term) {
            score += TERM_MATCH_BONUS;
            let count = summary_lower.matches(term).count() as f32;
            score += (count * TERM_OCCURRENCE_BONUS).min(MAX_TERM_OCCURRENCE_BONUS);
        }
    }
    for event in &session.key_events {
        let event_lower = event.description.to_lowercase();
        if event_lower.contains(query_lower) {
            score += EVENT_PHRASE_MATCH_BONUS;
        }
        for term in query_terms {
            if event_lower.contains(term) {
                score += EVENT_TERM_MATCH_BONUS;
            }
        }
    }
    if score > 0.0 {
        let mut final_score = score.min(1.0);
        let updated_at_ms = Some(session.start_time.as_millisecond());
        let recency =
            calculate_recency_boost_factor(updated_at_ms, now, recency_weight, half_life_hours);
        final_score *= recency;
        Some(ScoredResult {
            id: session.session_id.clone(),
            content: session.summary.clone(),
            score: final_score,
            source: "episodic".to_string(),
            path: format!("sessions/{}", session.session_id),
            updated_at: updated_at_ms,
            zone: Some("episodic".to_string()),
        })
    } else {
        None
    }
}

/// Score single semantic entity record.
pub fn score_single_semantic(
    entity: &EntityRecord,
    query_lower: &str,
    now: Timestamp,
    recency_weight: f32,
    half_life_hours: f32,
) -> Option<ScoredResult> {
    let name_lower = entity.name.to_lowercase();
    let normalized_lower = entity.normalized_name.to_lowercase();
    let mut score = 0.0_f32;
    if name_lower == query_lower || normalized_lower == query_lower {
        score = EXACT_ENTITY_MATCH_SCORE;
    } else if name_lower.contains(query_lower) || query_lower.contains(&name_lower) {
        score = PARTIAL_ENTITY_MATCH_SCORE;
    } else if let Some(desc) = &entity.description {
        let desc_lower = desc.to_lowercase();
        if desc_lower.contains(query_lower) {
            score = ENTITY_DESCRIPTION_MATCH_SCORE;
        }
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        for term in &query_terms {
            if desc_lower.contains(term) {
                score += ENTITY_DESCRIPTION_TERM_BONUS;
            }
        }
    } else {
        for alias in &entity.aliases {
            if alias.to_lowercase().contains(query_lower) {
                score = ENTITY_ALIAS_MATCH_SCORE;
                break;
            }
        }
    }
    let mut final_score = (score * SEMANTIC_CONFIDENCE_MULTIPLIER).min(1.0);
    if final_score > 0.0 {
        let updated_at_ms = Some(entity.last_seen.as_millisecond());
        let recency =
            calculate_recency_boost_factor(updated_at_ms, now, recency_weight, half_life_hours);
        final_score *= recency;
        Some(ScoredResult {
            id: entity.id.clone(),
            content: entity.name.clone(),
            score: final_score,
            source: "semantic".to_string(),
            path: format!("entities/{}", entity.id),
            updated_at: updated_at_ms,
            zone: Some("semantic".to_string()),
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::Span;

    #[test]
    fn test_recency_boost_zero_weight_returns_one() {
        let now = Timestamp::now();
        let result = calculate_recency_boost_factor(Some(now.as_millisecond()), now, 0.0, 24.0);
        assert_eq!(result, 1.0);
    }

    #[test]
    fn test_recency_boost_no_timestamp_returns_one() {
        let now = Timestamp::now();
        let result = calculate_recency_boost_factor(None, now, 0.5, 24.0);
        assert_eq!(result, 1.0);
    }

    #[test]
    fn test_recency_boost_fresh_returns_boosted() {
        let now = Timestamp::now();
        let result = calculate_recency_boost_factor(Some(now.as_millisecond()), now, 0.5, 24.0);
        assert!((result - 1.5).abs() < 0.001);
    }

    #[test]
    fn test_recency_boost_old_decays() {
        let now = Timestamp::now();
        let hours_ago = now.checked_sub(Span::new().hours(48)).unwrap();
        let result =
            calculate_recency_boost_factor(Some(hours_ago.as_millisecond()), now, 0.5, 24.0);
        assert!(result > 1.0);
        assert!(result < 1.5);
    }

    #[test]
    fn test_recency_boost_negative_half_life() {
        let now = Timestamp::now();
        let result = calculate_recency_boost_factor(Some(now.as_millisecond()), now, 0.5, -1.0);
        assert!((result - 1.5).abs() < 0.001);
    }

    #[test]
    fn test_recency_boost_future_timestamp_uses_now() {
        let now = Timestamp::now();
        let future = now.checked_add(Span::new().hours(24)).unwrap();
        let result = calculate_recency_boost_factor(Some(future.as_millisecond()), now, 0.5, 24.0);
        assert!((result - 1.5).abs() < 0.001);
    }

    #[test]
    fn test_recency_decay_and_temporal_anchor() {
        let now = Timestamp::now();
        let parsed = extract_temporal_anchor("2026-11-19T12:00:00Z");
        assert!(parsed.is_some());

        let decay = recency_decay(now.as_millisecond(), now, 7.0);
        assert!((decay - 1.0).abs() < 0.001);

        let past = now.checked_sub(Span::new().hours(7 * 24)).unwrap();
        let decay_past = recency_decay(past.as_millisecond(), now, 7.0);
        assert!((decay_past - (-1.0_f32).exp()).abs() < 0.01);
    }

    #[test]
    fn test_lifecycle_status_detection_and_prose_guard() {
        let cases: &[(&str, Option<serde_json::Value>, f32)] = &[
            (
                "body",
                Some(serde_json::json!({"status": "SUPERSEDED"})),
                0.35,
            ),
            (
                "body",
                Some(serde_json::json!({"superseded_by": "new"})),
                0.35,
            ),
            (
                "body",
                Some(serde_json::json!({"status": "deprecated"})),
                0.50,
            ),
            ("---\nstatus: SUPERSEDED\n---\n# Old", None, 0.35),
            (
                "---\ntitle: Note\n---\n\n> [!WARNING]\n> **DEPRECATED / ARCHIVED:** Removed.\n",
                None,
                0.50,
            ),
            (
                "# Old\nSuperseded by rust-build-cache#The one rule\n",
                None,
                0.35,
            ),
            (
                "# Migration Guide\n\nExplains how deprecated endpoints were superseded by v2.",
                Some(serde_json::json!({"status": "active"})),
                1.0,
            ),
        ];
        for (content, meta, expected) in cases {
            assert_eq!(
                lifecycle_penalty_with_multipliers(content, meta.as_ref(), 0.35, 0.50),
                *expected
            );
        }
    }

    #[test]
    fn test_lifecycle_penalty_env_overrides_and_clamping() {
        for (mul, expected) in [
            (0.0, MIN_LIFECYCLE_PENALTY),
            (2.5, 1.0),
            (f32::NAN, DEFAULT_SUPERSEDED_PENALTY),
        ] {
            assert_eq!(
                lifecycle_penalty_with_multipliers("Superseded by v2", None, mul, 0.50),
                expected
            );
        }
        let prev =
            [ENV_SUPERSEDED_PENALTY, ENV_DEPRECATED_PENALTY].map(|k| (k, std::env::var(k).ok()));
        std::env::set_var(ENV_SUPERSEDED_PENALTY, "0.25");
        std::env::set_var(ENV_DEPRECATED_PENALTY, "1.8");
        assert!((lifecycle_status_penalty("Superseded by v2", None) - 0.25).abs() < 1e-6);
        assert!(
            (lifecycle_status_penalty("**DEPRECATED / ARCHIVED:** old", None) - 1.0).abs() < 1e-6
        );
        for (k, v) in prev {
            if let Some(val) = v {
                std::env::set_var(k, val);
            } else {
                std::env::remove_var(k);
            }
        }
    }

    #[test]
    fn test_lifecycle_detection_bounds_unclosed_frontmatter() {
        // An unclosed leading `---` must not scan to the end of a huge document
        // and must ignore markers buried past MAX_FRONTMATTER_LINES.
        let mut content = String::from("---\ntitle: Unclosed\n");
        for i in 0..120 {
            content.push_str(&format!("line_{i}: normal value\n"));
        }
        content.push_str("status: SUPERSEDED\n---\n");
        assert_eq!(
            detect_lifecycle_status(&content, None),
            LifecycleStatus::Active
        );
    }

    #[test]
    fn test_score_single_working_applies_lifecycle_penalty() {
        let params = WorkingScoringParams {
            query_lower: "rust build cache",
            query_terms: &["rust", "build", "cache"],
            active_zones: None,
            zone_boost_multiplier: 1.0,
            zone_penalty_multiplier: 1.0,
            now: Timestamp::now(),
            recency_weight: 0.0,
            half_life_hours: 24.0,
            lifecycle_penalties: LifecyclePenalties::default(),
        };
        let old = MemoryDocument {
            content: "Status: SUPERSEDED\nrust build cache rust build cache".into(),
            metadata: serde_json::json!({"status": "SUPERSEDED"}),
            ..Default::default()
        };
        let active = MemoryDocument {
            content: "rust build cache canonical rule".into(),
            ..Default::default()
        };
        let s_old = score_single_working(&old, &params).unwrap().score;
        let s_new = score_single_working(&active, &params).unwrap().score;
        assert!(
            s_new > s_old,
            "active ({s_new}) must outrank superseded ({s_old})"
        );
    }
}
