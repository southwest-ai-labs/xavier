xavier_test_sandbox::isolate_test_process!();

use std::collections::HashMap;
use std::sync::Arc;

use xavier_ports::{CircuitBreakerConfig, NamedAdapter, PortError, SubsystemHealthState};
use xavier_retrieval::{
    classify_query_intent, extract_query_window, AstNeighbor, CodeGraphLookupPort,
    HybridRetrievalPipeline, LexicalWindowReranker, QueryIntent, RankedHit, RerankerPort,
    RetrievalCandidate, RetrievalConfig,
};

struct FailingOnnxReranker;

impl NamedAdapter for FailingOnnxReranker {
    fn adapter_id(&self) -> &str {
        "onnx-cross-encoder"
    }
}

impl RerankerPort for FailingOnnxReranker {
    fn rerank(&self, _query: &str, _hits: &[RankedHit]) -> Result<Vec<(String, f64)>, PortError> {
        Err(PortError::AdapterUnavailable {
            adapter: "onnx-cross-encoder".to_string(),
            reason: "ORT_DYLIB_PATH not configured".to_string(),
        })
    }
}

struct MockCodeGraph;

impl CodeGraphLookupPort for MockCodeGraph {
    fn neighbors_for_symbols(&self, symbols: &[String], _max: usize) -> Vec<AstNeighbor> {
        if symbols.iter().any(|s| s == "QueryEngine") {
            vec![
                AstNeighbor {
                    symbol_name: "code_graph_db_path".to_string(),
                    target_doc_id: "doc-cg".to_string(),
                    relation: "calls".to_string(),
                },
                AstNeighbor {
                    symbol_name: "ExternalUnindexed".to_string(),
                    target_doc_id: "doc-unhydrated".to_string(),
                    relation: "imports".to_string(),
                },
            ]
        } else {
            Vec::new()
        }
    }
}

#[test]
fn utf8_multibyte_window_extraction_never_panics() {
    let text = "Decisión crítica de arquitectura: ñandú 🚀 verificación de criptografía post-cuántica ML-DSA-65 en español con emojis 🧠🔐 y símbolos largos.";
    let win = extract_query_window(text, "criptografía ML-DSA-65", 45);
    assert!(!win.is_empty());
    assert!(win.contains("criptografía") || win.contains("ML-DSA-65"));
}

#[test]
fn intent_classifier_distinguishes_code_vs_conceptual() {
    assert_eq!(
        classify_query_intent("fix QueryEngine in code-graph/src/query/mod.rs"),
        QueryIntent::CodeOrIdentifier
    );
    assert_eq!(
        classify_query_intent("como funciona la economia dual de reputacion y pagos entre pares"),
        QueryIntent::SemanticConceptual
    );
}

#[test]
fn pipeline_deduplicates_boosts_ast_and_fails_over_reranker_observably() {
    let mut cands = HashMap::new();
    cands.insert(
        "doc-cg".to_string(),
        RetrievalCandidate {
            id: "doc-cg".to_string(),
            path: "code-graph/src/query/mod.rs".to_string(),
            kind: "code".to_string(),
            content: "QueryEngine resolves code_graph_db_path() to <repo>/.xavier/code_graph.db"
                .to_string(),
            dedupe_key: Some("codegraph-main".to_string()),
            updated_at_ms: 1000,
            symbols: vec!["QueryEngine".to_string(), "code_graph_db_path".to_string()],
        },
    );
    cands.insert(
        "doc-cg-dup".to_string(),
        RetrievalCandidate {
            id: "doc-cg-dup".to_string(),
            path: "reports/copy-code-graph.md".to_string(),
            kind: "report".to_string(),
            content: "Duplicate report of QueryEngine".to_string(),
            dedupe_key: Some("codegraph-main".to_string()),
            updated_at_ms: 999,
            symbols: vec![],
        },
    );
    cands.insert(
        "doc-noise".to_string(),
        RetrievalCandidate {
            id: "doc-noise".to_string(),
            path: "docs/unrelated.md".to_string(),
            kind: "note".to_string(),
            content: "General marketing notes without code symbols".to_string(),
            dedupe_key: None,
            updated_at_ms: 900,
            symbols: vec![],
        },
    );

    let pipeline = HybridRetrievalPipeline::new(
        RetrievalConfig::default(),
        CircuitBreakerConfig {
            failure_threshold: 1,
            cooldown_ms: 10_000,
            half_open_success_threshold: 1,
        },
        vec![
            Arc::new(FailingOnnxReranker),
            Arc::new(LexicalWindowReranker::default()),
        ],
    );

    let resp = pipeline
        .execute(
            "QueryEngine code_graph_db_path",
            &cands,
            &["doc-cg".into(), "doc-cg-dup".into(), "doc-noise".into()],
            &["doc-noise".into(), "doc-cg".into()],
            &["doc-cg".into()],
            Some(&MockCodeGraph),
        )
        .expect("pipeline should degrade cleanly to lexical reranker");

    assert_eq!(resp.intent, QueryIntent::CodeOrIdentifier);
    assert!(resp.degraded);
    assert_eq!(resp.reranker_adapter, "lexical-window-deterministic");
    // Duplicate collapsed: only 2 items remain, and doc-cg wins rank 1
    assert_eq!(resp.items.len(), 2);
    assert_eq!(resp.items[0].id, "doc-cg");
    assert_eq!(resp.unhydrated_ast_neighbors.len(), 1);
    assert_eq!(
        resp.unhydrated_ast_neighbors[0].target_doc_id,
        "doc-unhydrated"
    );

    let health = pipeline.health_snapshot();
    assert_eq!(health.state, SubsystemHealthState::Degraded);
    assert_eq!(
        health.active_adapter.as_deref(),
        Some("lexical-window-deterministic")
    );
}

#[test]
fn fingerprint_deduplication_folds_uppercase_accented_spanish_characters() {
    let mut cands = HashMap::new();
    cands.insert(
        "doc-upper".to_string(),
        RetrievalCandidate {
            id: "doc-upper".to_string(),
            path: "notes/decision.md".to_string(),
            kind: "note".to_string(),
            content: "DECISIÓN DE CONFIGURACIÓN: ÁRBOL ÉPICO ÍNDICE ÓPTIMO ÚTIL ÑANDÚ".to_string(),
            dedupe_key: None,
            updated_at_ms: 2000,
            symbols: vec![],
        },
    );
    cands.insert(
        "doc-lower".to_string(),
        RetrievalCandidate {
            id: "doc-lower".to_string(),
            path: "notes/decision.md".to_string(),
            kind: "note".to_string(),
            content: "decisión de configuración: árbol épico índice óptimo útil ñandú".to_string(),
            dedupe_key: None,
            updated_at_ms: 1500,
            symbols: vec![],
        },
    );

    let (_, hits) = xavier_retrieval::fuse_three_way_rrf(
        "decision configuracion",
        &cands,
        &["doc-upper".into(), "doc-lower".into()],
        &[],
        &[],
        5,
    );

    assert_eq!(
        hits.len(),
        1,
        "candidates differing only in uppercase accented characters should deduplicate"
    );
    assert_eq!(hits[0].candidate.id, "doc-upper");
}
