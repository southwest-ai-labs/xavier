//! QMD query builder
//!
//! Provides the implementation and data structures for this module's
//! responsibilities within the Xavier cognitive memory system.
use crate::memory::qmd_memory::config::{MAX_EXPANSIONS, SYNONYM_MAP};
use crate::memory::qmd_memory::types::{MemoryDocument, QueryBundle};
use crate::memory::qmd_memory::utils::fold_diacritics_lowercase;
use std::collections::HashMap;

/// Words that carry no signal in a query (English and diacritic-folded Spanish).
fn is_stop_word(token: &str) -> bool {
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

/// Shortest part of an identifier that is searched on its own.
const MIN_IDENTIFIER_PART_CHARS: usize = 3;

/// Most parts searched for one identifier, so that a long URL or path does not
/// outweigh the other words of the query.
const MAX_IDENTIFIER_PARTS: usize = 6;

/// Search terms for one whitespace-separated token.
///
/// A plain word gives its cleaned form. An identifier with separators inside
/// (`swal-core`, `MAX_LEN`, `src/lib.rs`, `1.4.1`) gives its literal form first,
/// because documents contain it literally and removing the separators would
/// search for text that exists nowhere, and then its longer parts.
fn token_terms(token: &str) -> Vec<String> {
    let literal = fold_diacritics_lowercase(token.trim_matches(|c: char| !c.is_alphanumeric()));
    // An apostrophe belongs to the word ("don't"), it does not separate parts.
    let is_separator = |c: char| !c.is_alphanumeric() && c != '\'' && c != '\u{2019}';
    if !literal.contains(is_separator) {
        return vec![normalize_token(token)];
    }
    let mut terms = vec![literal.clone()];
    for part in literal.split(is_separator).map(normalize_token) {
        if terms.len() > MAX_IDENTIFIER_PARTS {
            break;
        }
        if part.chars().count() >= MIN_IDENTIFIER_PART_CHARS && !terms.contains(&part) {
            terms.push(part);
        }
    }
    terms
}

/// Shortest token that counts as an identifier.
const MIN_IDENTIFIER_CHARS: usize = 4;

/// Whether a trimmed token names one specific thing (`handle_tool_call`,
/// `src/lib.rs`, `1.4.1`, a commit hash) instead of being a word. Hyphenated
/// words such as `long-term` are not identifiers.
fn is_identifier(token: &str) -> bool {
    if token.chars().count() < MIN_IDENTIFIER_CHARS || token.contains(['\'', '\u{2019}']) {
        return false;
    }
    let has_digit = token.chars().any(|c| c.is_ascii_digit());
    let has_other = token.chars().any(|c| !c.is_ascii_digit());
    let separators = token.chars().filter(|c| !c.is_alphanumeric()).count();
    (has_digit && has_other) || token.contains(['_', '.', ':', '@', '#']) || separators >= 2
}

/// Identifiers in a query, in diacritic-folded lowercase. Accepts the text as
/// the caller wrote it or already normalized: the parts of an identifier are
/// not listed again.
pub fn query_identifiers(query_text: &str) -> Vec<String> {
    let mut identifiers: Vec<String> = Vec::new();
    for token in query_text.split_whitespace() {
        let token = fold_diacritics_lowercase(token.trim_matches(|c: char| !c.is_alphanumeric()));
        if is_identifier(&token) && !identifiers.iter().any(|known| known.contains(&token)) {
            identifiers.push(token);
        }
    }
    identifiers
}

/// Whether `text` (lowercase) contains `identifier` as a whole: `1.4.1` is not
/// in `11.4.10`.
fn contains_whole(text: &str, identifier: &str) -> bool {
    text.match_indices(identifier).any(|(start, found)| {
        let before = text[..start].chars().next_back();
        let after = text[start + found.len()..].chars().next();
        !before.is_some_and(char::is_alphanumeric) && !after.is_some_and(char::is_alphanumeric)
    })
}

/// Number of `identifiers` present as a whole in the path or in the content,
/// both in lowercase.
pub fn count_identifiers(identifiers: &[String], path: &str, content: &str) -> usize {
    identifiers
        .iter()
        .filter(|identifier| {
            contains_whole(content, identifier) || contains_whole(path, identifier)
        })
        .count()
}

/// Move the documents that contain the identifiers of the query to the front.
///
/// Rank fusion only knows positions, and embeddings do not represent codes, so
/// the one document with the requested identifier could end up below documents
/// that are only similar. The order is otherwise unchanged.
pub fn promote_identifier_matches<T>(
    query_text: &str,
    items: &mut [T],
    document: impl Fn(&T) -> &MemoryDocument,
) {
    let identifiers = query_identifiers(query_text);
    if identifiers.is_empty() {
        return;
    }
    items.sort_by_cached_key(|item| {
        let doc = document(item);
        std::cmp::Reverse(count_identifiers(
            &identifiers,
            &fold_diacritics_lowercase(&doc.path),
            &fold_diacritics_lowercase(&doc.content),
        ))
    });
}

/// Normalize a query by folding case/diacritics, removing stop words, and cleaning tokens.
/// Identifiers keep their literal form (see [`token_terms`]).
pub fn normalize_query(query_text: &str) -> String {
    query_text
        .split_whitespace()
        .flat_map(token_terms)
        .filter(|token| !token.is_empty() && !is_stop_word(token))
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
    raw > 4
        || query_text
            .split_whitespace()
            .map(normalize_token)
            .any(|token| token.is_empty() || is_stop_word(&token))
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
            let cleaned = token_terms(token).swap_remove(0);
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
        .filter(|token| !is_stop_word(token) && !matches!(token.as_str(), "would" | "could"))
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
        assert_eq!(
            bundle.variants[0],
            "telecommcpregistry handle_tool_call handle tool call"
        );
        assert!(bundle.variants.contains(
            &"telecommcpregistry handle_tool_call handle tool call handle_tool_call".to_string()
        ));
    }

    #[test]
    fn identifiers_keep_their_literal_form() {
        for (query, expected) in [
            (
                "blivet-narwhal-4482",
                "blivet-narwhal-4482 blivet narwhal 4482",
            ),
            ("Where is `MAX_LEN`?", "is max_len max len"),
            ("src/memory/lib.rs", "src/memory/lib.rs src memory lib"),
            ("version 1.4.1,", "version 1.4.1"),
            ("don't stop", "dont stop"),
            ("Hello, world!", "hello world"),
            ("-- ?!", ""),
        ] {
            assert_eq!(normalize_query(query), expected, "query: {query}");
        }
    }

    #[test]
    fn a_long_identifier_gives_a_bounded_number_of_terms() {
        let query = (0..50)
            .map(|i| format!("part{i}"))
            .collect::<Vec<_>>()
            .join("/");
        assert_eq!(
            normalize_query(&query).split_whitespace().count(),
            MAX_IDENTIFIER_PARTS + 1
        );
    }

    #[test]
    fn identifiers_are_told_apart_from_words() {
        for (query, expected) in [
            ("where is handle_tool_call used", vec!["handle_tool_call"]),
            (
                "release 1.4.1, commit 2ee188f45",
                vec!["1.4.1", "2ee188f45"],
            ),
            ("src/memory/lib.rs", vec!["src/memory/lib.rs"]),
            ("a long-term plan and/or 2026 don't", vec![]),
        ] {
            assert_eq!(query_identifiers(query), expected, "query: {query}");
            let normalized = normalize_query(query);
            assert_eq!(query_identifiers(&normalized), expected, "{normalized}");
        }
    }

    #[test]
    fn identifiers_match_only_as_a_whole() {
        let identifiers = vec!["1.4.1".to_string()];
        assert_eq!(count_identifiers(&identifiers, "", "released 1.4.1."), 1);
        assert_eq!(count_identifiers(&identifiers, "notes/1.4.1", ""), 1);
        assert_eq!(count_identifiers(&identifiers, "", "released 11.4.10"), 0);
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
