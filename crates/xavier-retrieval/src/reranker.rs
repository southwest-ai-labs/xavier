use serde::{Deserialize, Serialize};
use xavier_ports::{NamedAdapter, PortError};

use crate::rrf::RankedHit;

/// Pluggable reranker adapter contract (e.g. ONNX Cross-Encoder, local SLM, or deterministic lexical).
pub trait RerankerPort: NamedAdapter {
    fn rerank(&self, query: &str, hits: &[RankedHit]) -> Result<Vec<(String, f64)>, PortError>;
}

/// UTF-8 safe query-centered snippet extractor (aligned with PR #4304, 240-char default window).
/// Guaranteed NEVER to panic on multibyte characters (Spanish accents, ñ, emojis, CJK).
pub fn extract_query_window(text: &str, query: &str, max_chars: usize) -> String {
    if max_chars == 0 || text.is_empty() {
        return String::new();
    }

    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return text.to_string();
    }

    let lower_text = text.to_lowercase();
    let query_terms: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-')
        .filter(|t| t.chars().count() >= 3)
        .map(|t| t.to_lowercase())
        .collect();

    let mut match_char_idx: Option<usize> = None;
    for term in &query_terms {
        if let Some(byte_pos) = lower_text.find(term.as_str()) {
            let char_pos = lower_text[..byte_pos].chars().count();
            match_char_idx = Some(match match_char_idx {
                Some(prev) => prev.min(char_pos),
                None => char_pos,
            });
        }
    }

    let center = match_char_idx.unwrap_or(0);
    let half = max_chars / 2;
    let start = center.saturating_sub(half);
    let end = (start + max_chars).min(chars.len());
    let adjusted_start = end.saturating_sub(max_chars);

    let mut snippet: String = chars[adjusted_start..end].iter().collect();
    if adjusted_start > 0 {
        snippet = format!("…{snippet}");
    }
    if end < chars.len() {
        snippet.push('…');
    }
    snippet
}

/// Always-available deterministic lexical + exact-phrase + identifier reranker.
/// Serves as the zero-dependency fallback inside `FallbackChain<Box<dyn RerankerPort>>`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LexicalWindowReranker {
    pub adapter_name: String,
}

impl Default for LexicalWindowReranker {
    fn default() -> Self {
        Self {
            adapter_name: "lexical-window-deterministic".to_string(),
        }
    }
}

impl NamedAdapter for LexicalWindowReranker {
    fn adapter_id(&self) -> &str {
        &self.adapter_name
    }
}

impl RerankerPort for LexicalWindowReranker {
    fn rerank(&self, query: &str, hits: &[RankedHit]) -> Result<Vec<(String, f64)>, PortError> {
        let lower_q = query.to_lowercase();
        let terms: Vec<String> = lower_q
            .split(|c: char| !c.is_alphanumeric() && c != '_' && c != '-' && c != '/')
            .filter(|t| t.chars().count() >= 2)
            .map(str::to_string)
            .collect();

        let mut scored = Vec::with_capacity(hits.len());
        for hit in hits {
            let haystack = format!(
                "{} {} {}",
                hit.candidate.path.to_lowercase(),
                hit.candidate.content.to_lowercase(),
                hit.candidate.symbols.join(" ").to_lowercase()
            );

            let matched = terms
                .iter()
                .filter(|t| haystack.contains(t.as_str()))
                .count();
            let coverage = if terms.is_empty() {
                0.0
            } else {
                matched as f64 / terms.len() as f64
            };

            let exact_phrase_bonus =
                if !lower_q.trim().is_empty() && haystack.contains(lower_q.trim()) {
                    0.25
                } else {
                    0.0
                };

            let lifecycle = if hit.candidate.lifecycle_multiplier.is_finite() {
                hit.candidate.lifecycle_multiplier.clamp(0.01, 1.0)
            } else {
                1.0
            };
            let combined =
                ((hit.fused_score * 10.0) + (coverage * 0.65) + exact_phrase_bonus) * lifecycle;
            scored.push((hit.candidate.id.clone(), combined));
        }

        scored.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        Ok(scored)
    }
}
