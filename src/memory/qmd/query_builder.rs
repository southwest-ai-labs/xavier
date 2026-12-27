//! QMD query builder
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::memory::qmd_memory::config::{MAX_EXPANSIONS, SYNONYM_MAP};
use crate::memory::qmd_memory::types::QueryBundle;
use crate::memory::qmd_memory::utils::fold_diacritics_lowercase;
use std::collections::HashMap;

/// Returns true if a diacritic-folded lowercase token is a common English or
/// Spanish stopword that should be excluded from lexical query scoring.
fn is_query_stopword(token: &str) -> bool {
    matches!(
        token,
        // English stopwords
        "when"
            | "what"
            | "where"
            | "which"
            | "who"
            | "how"
            | "why"
            | "did"
            | "does"
            | "was"
            | "were"
            | "the"
            | "and"
            | "for"
            | "with"
            | "about"
            | "into"
            | "from"
            | "that"
            | "this"
            | "your"
            | "have"
            | "had"
            // Spanish stopwords (diacritic-folded, curated to avoid English
            // content words and short technical identifiers)
            | "el"
            | "la"
            | "los"
            | "las"
            | "un"
            | "una"
            | "unos"
            | "unas"
            | "del"
            | "al"
            | "de"
            | "en"
            | "por"
            | "para"
            | "con"
            | "sobre"
            | "entre"
            | "desde"
            | "hasta"
            | "hacia"
            | "pero"
            | "porque"
            | "sino"
            | "aunque"
            | "y"
            | "que"
            | "como"
            | "cual"
            | "cuales"
            | "donde"
            | "cuando"
            | "quien"
            | "quienes"
            | "cuanto"
            | "cuanta"
            | "cuantos"
            | "cuantas"
            | "es"
            | "fue"
            | "fueron"
            | "esta"
            | "estan"
            | "estaba"
            | "este"
            | "estos"
            | "estas"
            | "ese"
            | "esa"
            | "esos"
            | "esas"
            | "esto"
            | "eso"
            | "tambien"
            | "muy"
            | "aqui"
            | "alli"
            | "ahora"
            | "despues"
            | "antes"
            | "todo"
            | "todos"
            | "todas"
            | "otro"
            | "otra"
            | "otros"
            | "otras"
            | "cualquier"
            | "algun"
            | "alguna"
            | "algunos"
            | "algunas"
            | "cada"
            | "mismo"
            | "misma"
            | "puedo"
            | "puede"
            | "pueden"
            | "tiene"
            | "tienen"
            | "hacer"
            | "hace"
            | "se"
            | "nos"
            | "les"
            | "sus"
            | "lo"
            | "le"
            | "cuyo"
            | "cuya"
    )
}

/// Normalize a query by folding case/diacritics, removing stop words, and cleaning tokens.
pub fn normalize_query(query_text: &str) -> String {
    query_text
        .split_whitespace()
        .map(normalize_token)
        .filter(|token| !token.is_empty() && !is_query_stopword(token))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Clean a single token to diacritic-folded lowercase alphanumeric.
pub fn normalize_token(token: &str) -> String {
    fold_diacritics_lowercase(token)
        .chars()
        .filter(|char| char.is_alphanumeric())
        .collect()
}

/// Natural-language question heuristic: stop words were stripped or the query is long.
/// Keyword/identifier queries are short and keep every token.
fn is_natural_language_query(query_text: &str) -> bool {
    let raw = query_text.split_whitespace().count();
    raw > 4 || normalize_query(query_text).split_whitespace().count() < raw
}

/// Build a QueryBundle with expanded variants and weights.
pub fn build_query_bundle_internal(query_text: &str) -> QueryBundle {
    let normalized_query = normalize_query(query_text);
    let mut variants = vec![normalized_query.clone()];
    let mut weights = HashMap::from([(normalized_query.clone(), 1.0)]);

    let tokens = normalized_query
        .split_whitespace()
        .map(|value| value.to_string())
        .collect::<Vec<_>>();

    for token in tokens.into_iter().take(MAX_EXPANSIONS) {
        if let Some(synonyms) = SYNONYM_MAP.get(token.as_str()) {
            for synonym in synonyms.iter().take(2) {
                let expanded = if normalized_query.is_empty() {
                    (*synonym).to_string()
                } else {
                    format!("{normalized_query} {synonym}")
                };
                if weights.contains_key(&expanded) {
                    continue;
                }
                variants.push(expanded.clone());
                weights.insert(expanded, 0.85);
            }
        }
    }

    if variants.len() == 1 && !is_natural_language_query(query_text) {
        for token in query_text.split_whitespace().take(MAX_EXPANSIONS) {
            let cleaned = normalize_token(token);
            if cleaned.len() < 3 || cleaned == normalized_query {
                continue;
            }
            if let std::collections::hash_map::Entry::Vacant(entry) =
                weights.entry(format!("{normalized_query} {cleaned}"))
            {
                let expanded = entry.key().clone();
                variants.push(expanded.clone());
                entry.insert(0.8);
            }
        }
    }

    variants.truncate(5);

    QueryBundle {
        normalized_query,
        variants,
        weights,
    }
}

/// Extract candidate terms from text for multi-hop expansion.
pub fn extract_candidate_terms_internal(text: &str) -> Vec<String> {
    text.split_whitespace()
        .map(normalize_token)
        .filter(|token| token.len() >= 4)
        .filter(|token| !is_query_stopword(token) && !matches!(token.as_str(), "would" | "could"))
        .collect()
}

#[cfg(test)]
mod latency_regression {
    use super::*;

    #[test]
    fn natural_language_does_not_repeat_existing_terms_as_variants() {
        let bundle =
            build_query_bundle_internal("como configurar el runtime de memoria cognitiva en rust");
        assert_eq!(
            bundle.variants,
            ["configurar runtime memoria cognitiva rust"]
        );
    }

    #[test]
    fn synonym_expansion_still_adds_new_terms() {
        let bundle = build_query_bundle_internal("fast runtime");
        assert_eq!(
            bundle.variants,
            ["fast runtime", "fast runtime quick", "fast runtime speed"]
        );
    }

    #[test]
    fn natural_language_question_keeps_reduced_variant_set() {
        let bundle = build_query_bundle_internal("what does the registry handle");
        assert_eq!(bundle.variants, ["registry handle"]);
    }

    #[test]
    fn keyword_query_gets_token_append_variants() {
        let bundle = build_query_bundle_internal("TelecomMcpRegistry handle_tool_call");
        assert_eq!(bundle.variants.len(), 3);
        assert_eq!(bundle.variants[0], "telecommcpregistry handletoolcall");
        assert!(bundle
            .variants
            .contains(&"telecommcpregistry handletoolcall handletoolcall".to_string()));
    }

    #[test]
    fn spanish_diacritics_and_uppercase_accents_fold_consistently() {
        assert_eq!(normalize_token("Configuración"), "configuracion");
        assert_eq!(normalize_token("DECISIÓN"), "decision");
        assert_eq!(normalize_token("ÁÉÍÓÚÑÜ"), "aeiounu");
        assert_eq!(
            normalize_query("¿Cuál es la Configuración de Decisión?"),
            "configuracion decision"
        );
    }

    #[test]
    fn spanish_stopwords_filtered_without_dropping_english_or_identifiers() {
        assert_eq!(
            normalize_query("por para que como cual de la el en rust code when model"),
            "rust code model"
        );
        assert_eq!(
            normalize_query("sin son era dos ver sol red"),
            "sin son era dos ver sol red"
        );
        let extracted = extract_candidate_terms_internal(
            "Como configurar para cual donde memoria cognitiva porque desde rust",
        );
        assert_eq!(
            extracted,
            vec!["configurar", "memoria", "cognitiva", "rust"]
        );
    }
}
