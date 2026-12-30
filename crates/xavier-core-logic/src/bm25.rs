//! BM25 (Best Matching 25) ranking algorithm implementation.
//!
//! BM25 is a ranking function used by search engines to estimate the relevance
//! of documents to a given search query. Pure, I/O-free logic suitable for WASM.

use crate::types::MemoryDocument;

/// BM25 parameters.
#[derive(Debug, Clone, Copy)]
pub struct Bm25Params {
    /// k1 controls term frequency saturation. Typical value is 1.2 to 2.0.
    pub k1: f32,
    /// b controls document length normalization. Typical value is 0.75.
    pub b: f32,
}

impl Default for Bm25Params {
    fn default() -> Self {
        Self { k1: 1.5, b: 0.75 }
    }
}

/// Computes BM25 scores for a subset of `documents` identified by
/// `candidate_indices`, returning `(score, doc_index)` pairs sorted descending
/// by score without cloning any `MemoryDocument` or building per-document
/// `HashMap`s.
pub fn score_document_indices(
    query: &str,
    documents: &[MemoryDocument],
    candidate_indices: &[usize],
    params: Bm25Params,
) -> Vec<(f32, usize)> {
    if query.is_empty() || documents.is_empty() || candidate_indices.is_empty() {
        return Vec::new();
    }

    let query_lower = query.to_lowercase();
    let mut unique_terms: Vec<&str> = Vec::new();
    let mut query_order = Vec::new();
    for term in query_lower.split_whitespace() {
        if let Some(pos) = unique_terms.iter().position(|&existing| existing == term) {
            query_order.push(pos);
        } else {
            unique_terms.push(term);
            query_order.push(unique_terms.len() - 1);
        }
    }

    if unique_terms.is_empty() {
        return Vec::new();
    }

    let num_terms = unique_terms.len();
    let mut valid_count = 0usize;
    let mut avg_dl = 0.0f32;
    let mut n_qi = vec![0usize; num_terms];
    let mut counts = vec![0u32; num_terms];
    let mut matched_docs: Vec<(usize, f32, Vec<u32>)> = Vec::new();

    for &doc_idx in candidate_indices {
        let Some(doc) = documents.get(doc_idx) else {
            continue;
        };
        valid_count += 1;
        counts.fill(0);
        let mut doc_len = 0u32;
        let mut any_match = false;

        for token in doc.content.split_whitespace() {
            doc_len += 1;
            if token.is_ascii() {
                for (t, &term) in unique_terms.iter().enumerate() {
                    if token.len() == term.len() && token.eq_ignore_ascii_case(term) {
                        counts[t] += 1;
                        any_match = true;
                        break;
                    }
                }
            } else {
                let lowered = token.to_lowercase();
                for (t, &term) in unique_terms.iter().enumerate() {
                    if lowered == term {
                        counts[t] += 1;
                        any_match = true;
                        break;
                    }
                }
            }
        }

        let doc_len_f = doc_len as f32;
        avg_dl += doc_len_f;

        if any_match {
            for (t, &c) in counts.iter().enumerate() {
                if c > 0 {
                    n_qi[t] += 1;
                }
            }
            matched_docs.push((doc_idx, doc_len_f, counts.clone()));
        }
    }

    if matched_docs.is_empty() || avg_dl <= 0.0 {
        return Vec::new();
    }

    let n = valid_count as f32;
    avg_dl /= n;

    let idfs: Vec<f32> = n_qi
        .iter()
        .map(|&df| {
            let df_f = df as f32;
            ((n - df_f + 0.5) / (df_f + 0.5) + 1.0).ln()
        })
        .collect();

    let mut scores = Vec::with_capacity(matched_docs.len());
    for (doc_idx, doc_len, doc_counts) in matched_docs {
        let len_norm = params.k1 * (1.0 - params.b + params.b * (doc_len / avg_dl));
        let mut score = 0.0f32;
        for &t in &query_order {
            let f_qi = doc_counts[t] as f32;
            let tf_component = (f_qi * (params.k1 + 1.0)) / (f_qi + len_norm);
            score += idfs[t] * tf_component;
        }
        if score > 0.0 {
            scores.push((score, doc_idx));
        }
    }

    scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    scores
}

/// Computes the BM25 score for a set of documents and a query.
pub fn score_documents(
    query: &str,
    documents: &[MemoryDocument],
    params: Bm25Params,
) -> Vec<(f32, String)> {
    let all_indices: Vec<usize> = (0..documents.len()).collect();
    score_document_indices(query, documents, &all_indices, params)
        .into_iter()
        .map(|(score, idx)| {
            let doc = &documents[idx];
            (score, doc.id.clone().unwrap_or_else(|| doc.path.clone()))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mock_doc(id: &str, content: &str) -> MemoryDocument {
        MemoryDocument {
            id: Some(id.to_string()),
            path: format!("path/{}", id),
            content: content.to_string(),
            metadata: json!({}),
            content_vector: None,
            embedding: Vec::new(),
            ..Default::default()
        }
    }

    #[test]
    fn test_bm25_basic() {
        let docs = vec![
            mock_doc("1", "the quick brown fox"),
            mock_doc("2", "the lazy dog"),
            mock_doc("3", "the quick dog"),
        ];

        let results = score_documents("quick", &docs, Bm25Params::default());
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].1, "3");
        assert_eq!(results[1].1, "1");
    }

    fn reference_bm25(
        query: &str,
        documents: &[MemoryDocument],
        params: Bm25Params,
    ) -> Vec<(f32, String)> {
        use std::collections::HashMap;

        if query.is_empty() || documents.is_empty() {
            return Vec::new();
        }
        let query_lower = query.to_lowercase();
        let query_terms: Vec<&str> = query_lower.split_whitespace().collect();
        if query_terms.is_empty() {
            return Vec::new();
        }

        let n = documents.len() as f32;
        let mut avg_dl = 0.0f32;
        let mut doc_term_freqs: Vec<(String, f32, HashMap<String, usize>)> =
            Vec::with_capacity(documents.len());
        let mut df: HashMap<String, usize> = HashMap::new();

        for doc in documents {
            let content_lower = doc.content.to_lowercase();
            let tokens: Vec<&str> = content_lower.split_whitespace().collect();
            let doc_len = tokens.len() as f32;
            avg_dl += doc_len;

            let mut tf_map: HashMap<String, usize> = HashMap::new();
            for token in tokens {
                *tf_map.entry(token.to_string()).or_insert(0) += 1;
            }
            for term in tf_map.keys() {
                *df.entry(term.clone()).or_insert(0) += 1;
            }
            let id = doc.id.clone().unwrap_or_else(|| doc.path.clone());
            doc_term_freqs.push((id, doc_len, tf_map));
        }

        if avg_dl <= 0.0 {
            return Vec::new();
        }
        avg_dl /= n;

        let mut scores: Vec<(f32, String)> = Vec::new();
        for (id, doc_len, tf_map) in doc_term_freqs {
            let mut score = 0.0f32;
            for &term in &query_terms {
                let f_qi = *tf_map.get(term).unwrap_or(&0) as f32;
                if f_qi > 0.0 {
                    let n_qi = *df.get(term).unwrap_or(&0) as f32;
                    let idf = ((n - n_qi + 0.5) / (n_qi + 0.5) + 1.0).ln();
                    let len_norm = params.k1 * (1.0 - params.b + params.b * (doc_len / avg_dl));
                    let tf_component = (f_qi * (params.k1 + 1.0)) / (f_qi + len_norm);
                    score += idf * tf_component;
                }
            }
            if score > 0.0 {
                scores.push((score, id));
            }
        }

        scores.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        scores
    }

    #[test]
    fn test_bm25_parity_repeated_terms_case_unicode_and_empty_docs() {
        let docs = vec![
            mock_doc("1", "The QUICK Brown Fox jumps over café"),
            mock_doc("2", ""),
            mock_doc("3", "   \t\n  "),
            mock_doc("4", "CAFÉ résumé über quick QUICK fox"),
            mock_doc("5", "ÜBER naïve dog"),
            mock_doc("6", "plain unrelated text"),
        ];
        let params = Bm25Params::default();

        for query in [
            "quick",
            "QUICK quick brown",
            "café ÜBER",
            "CAFÉ café QUICK fox",
            "résumé",
            "nonexistent",
        ] {
            let expected = reference_bm25(query, &docs, params);
            let actual = score_documents(query, &docs, params);
            assert_eq!(actual.len(), expected.len(), "len mismatch for '{query}'");
            for ((act_score, act_id), (exp_score, exp_id)) in actual.iter().zip(expected.iter()) {
                assert_eq!(act_id, exp_id, "id mismatch for '{query}'");
                assert!(
                    (act_score - exp_score).abs() <= 1e-6,
                    "score mismatch for '{query}' doc {act_id}: actual={act_score} expected={exp_score}"
                );
            }
        }
    }

    #[test]
    fn repeated_terms_preserve_rounding_and_rank() {
        let zero = Bm25Params { k1: 0.0, b: 0.75 };
        assert!(score_documents("a b", &[mock_doc("1", "a")], zero).is_empty());
        let docs = [mock_doc("1", "a b b b"), mock_doc("2", "a a a b")];
        let params = Bm25Params::default();
        assert_eq!(
            score_documents("a a b b", &docs, params),
            reference_bm25("a a b b", &docs, params)
        );
    }

    #[test]
    fn test_bm25_subset_indices_parity() {
        let docs = vec![
            mock_doc("0", "alpha beta gamma"),
            mock_doc("1", "alpha alpha delta"),
            mock_doc("2", "beta epsilon"),
            mock_doc("3", "alpha zeta"),
        ];
        let subset_indices = [1usize, 2, 3];
        let subset_docs: Vec<MemoryDocument> =
            subset_indices.iter().map(|&i| docs[i].clone()).collect();
        let params = Bm25Params::default();

        let expected = reference_bm25("ALPHA alpha beta", &subset_docs, params);
        let actual: Vec<(f32, String)> =
            score_document_indices("ALPHA alpha beta", &docs, &subset_indices, params)
                .into_iter()
                .map(|(score, idx)| (score, docs[idx].id.clone().unwrap()))
                .collect();

        assert_eq!(actual.len(), expected.len());
        for ((act_score, act_id), (exp_score, exp_id)) in actual.iter().zip(expected.iter()) {
            assert_eq!(act_id, exp_id);
            assert!((act_score - exp_score).abs() <= 1e-6);
        }
    }

    #[test]
    fn test_bm25_empty_edge_cases() {
        let docs = vec![mock_doc("1", ""), mock_doc("2", "   ")];
        let params = Bm25Params::default();
        assert!(score_documents("", &docs, params).is_empty());
        assert!(score_documents("   ", &docs, params).is_empty());
        assert!(score_documents("word", &[], params).is_empty());
        assert!(score_documents("word", &docs, params).is_empty());
        assert!(score_document_indices("word", &docs, &[], params).is_empty());
    }
}
