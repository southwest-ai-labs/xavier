//! Context Regeneration — recall@k evaluation harness.
//!
//! Measures retrieval quality (recall@k, MRR, precision@k) against a labelled
//! benchmark set, so the retrieval stack can be auto-tuned toward better recall.
//!
//! The benchmark format mirrors `scripts/benchmarks/datasets/internal_swal_openclaw_memory.json`:
//! a list of cases, each with a `query` and an `expected_path` (ground truth). A
//! result is a hit if its path/identifier matches the expected value.
//!
//! This module is the measurement half of context regeneration. The tuning half
//! lives in `tuner.rs`, which feeds these metrics into the RRF/layer weight knobs.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

/// One synthetic or fixture document to seed into an isolated offline store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalDocument {
    pub path: String,
    pub content: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default)]
    pub metadata: serde_json::Value,
}

/// One labelled evaluation case: a query and the path that SHOULD be retrieved.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalCase {
    pub id: String,
    pub query: String,
    /// Ground-truth identifier (path, title, or content substring) that defines a hit.
    pub expected_path: String,
    /// Optional group/category for per-group reporting and tuning (defaults to "general").
    #[serde(default = "default_category", alias = "group")]
    pub category: String,
}

fn default_category() -> String {
    "general".to_string()
}

/// A loaded benchmark dataset.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvalDataset {
    pub dataset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default)]
    pub documents: Vec<EvalDocument>,
    pub cases: Vec<EvalCase>,
}

impl EvalDataset {
    /// Load a dataset from a JSON file in the benchmark format.
    pub fn load(path: &Path) -> Result<Self, EvalError> {
        let content = std::fs::read_to_string(path)
            .map_err(|e| EvalError::Io(format!("read {}: {}", path.display(), e)))?;
        let raw: serde_json::Value = serde_json::from_str(&content)
            .map_err(|e| EvalError::Parse(format!("parse JSON: {}", e)))?;

        // Accept both the full {dataset, documents, cases} shape and a bare array.
        let dataset_name = raw
            .get("dataset")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        let version = raw
            .get("version")
            .and_then(|v| v.as_str())
            .map(ToString::to_string);
        let documents = raw
            .get("documents")
            .and_then(|d| d.as_array())
            .map(|arr| parse_documents(arr))
            .unwrap_or_default();

        let cases = if let Some(arr) = raw.get("cases").and_then(|c| c.as_array()) {
            parse_cases(arr)
        } else if let Some(arr) = raw.as_array() {
            parse_cases(arr)
        } else {
            return Err(EvalError::Parse(
                "expected 'cases' array or top-level array".to_string(),
            ));
        };

        Ok(Self {
            dataset: dataset_name,
            version,
            documents,
            cases,
        })
    }

    /// Build a synthetic dataset from (query, expected) pairs — useful for tests.
    pub fn from_pairs(name: &str, pairs: &[(&str, &str)]) -> Self {
        let cases = pairs
            .iter()
            .enumerate()
            .map(|(i, (q, e))| EvalCase {
                id: format!("case-{i}"),
                query: q.to_string(),
                expected_path: e.to_string(),
                category: "general".to_string(),
            })
            .collect();
        Self {
            dataset: name.to_string(),
            version: None,
            documents: Vec::new(),
            cases,
        }
    }
}

fn parse_documents(arr: &[serde_json::Value]) -> Vec<EvalDocument> {
    arr.iter()
        .filter_map(|d| {
            let path = d.get("path").and_then(|v| v.as_str())?.to_string();
            let content = d.get("content").and_then(|v| v.as_str())?.to_string();
            let kind = d
                .get("kind")
                .and_then(|v| v.as_str())
                .map(ToString::to_string);
            let mut metadata = d
                .get("metadata")
                .filter(|v| v.is_object())
                .cloned()
                .unwrap_or_else(|| serde_json::json!({}));
            if let Some(obj) = metadata.as_object_mut() {
                for key in ["kind", "evidence_kind", "provenance", "namespace"] {
                    if let Some(val) = d.get(key) {
                        obj.entry(key.to_string()).or_insert_with(|| val.clone());
                    }
                }
            }
            Some(EvalDocument {
                path,
                content,
                kind,
                metadata,
            })
        })
        .collect()
}

fn parse_cases(arr: &[serde_json::Value]) -> Vec<EvalCase> {
    arr.iter()
        .filter_map(|c| {
            Some(EvalCase {
                id: c.get("id").and_then(|v| v.as_str())?.to_string(),
                query: c.get("query").and_then(|v| v.as_str())?.to_string(),
                expected_path: c
                    .get("expected_path")
                    .or_else(|| c.get("expected_substring"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string(),
                category: c
                    .get("group")
                    .or_else(|| c.get("category"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("general")
                    .to_string(),
            })
        })
        .collect()
}

/// The result of a single retrieval attempt for one case.
#[derive(Debug, Clone)]
pub struct CaseResult {
    pub case_id: String,
    pub hit: bool,
    /// Rank of the first hit (1-indexed); None if no hit.
    pub first_hit_rank: Option<usize>,
}

/// Per-group aggregate retrieval metrics including p95 query latency.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GroupMetrics {
    pub group: String,
    pub num_cases: usize,
    pub recall_at_k: f64,
    pub mrr: f64,
    pub hit_rate: f64,
    pub p95_ms: f64,
}

/// Structured offline benchmark report emitted for CLI table and `--json` output.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchmarkReport {
    pub dataset: String,
    pub version: String,
    pub k: usize,
    pub num_documents: usize,
    pub num_cases: usize,
    pub overall: RetrievalMetrics,
    pub groups: Vec<GroupMetrics>,
}

/// Compute nearest-rank p95 latency in milliseconds (0.0 for empty input).
pub fn compute_p95_ms(latencies_ms: &[f64]) -> f64 {
    if latencies_ms.is_empty() {
        return 0.0;
    }
    let mut sorted = latencies_ms.to_vec();
    sorted.sort_by(f64::total_cmp);
    let idx = ((0.95 * sorted.len() as f64).ceil() as usize)
        .saturating_sub(1)
        .min(sorted.len() - 1);
    sorted[idx]
}

/// Aggregate metrics over a set of case results.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalMetrics {
    pub dataset: String,
    pub num_cases: usize,
    /// Fraction of cases where the expected result appeared in the top-k.
    pub recall_at_k: f64,
    /// Mean Reciprocal Rank: averages 1/rank of first hit.
    pub mrr: f64,
    /// Fraction of cases with at least one hit (independent of k).
    pub hit_rate: f64,
    /// The k used for this measurement.
    pub k: usize,
    /// Precision@k: hits / (num_cases * k) — how many of the retrieved slots were correct.
    pub precision_at_k: f64,
    /// Rank deviation σ = sqrt( 1/N * sum( (actual_rank - expected_rank)^2 ) ).
    ///
    /// Evaluates how far actual hit ranks deviate from the expected rank (defaulting to 1).
    /// Unhit queries contribute penalty rank (k + 1). Perfect retrieval yields σ = 0.0.
    #[serde(default)]
    pub sigma: f64,
    /// If this metrics was computed for a specific category group, the category name.
    pub category: Option<String>,
    /// 95th percentile per-query latency in milliseconds.
    #[serde(default)]
    pub p95_ms: f64,
    /// Per-group aggregate metrics (empty when ungrouped).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<GroupMetrics>,
}

impl RetrievalMetrics {
    /// Compute metrics from per-case outcomes.
    pub fn from_results(dataset: &str, results: &[CaseResult], k: usize) -> Self {
        Self::from_results_with_expected(dataset, results, k, &[])
    }

    /// Compute overall and per-group metrics with per-query latencies in milliseconds.
    pub fn from_results_with_groups_and_latencies(
        dataset: &str,
        results: &[CaseResult],
        case_groups: &[String],
        latencies_ms: &[f64],
        k: usize,
    ) -> Self {
        let mut overall = Self::from_results(dataset, results, k);
        overall.p95_ms = compute_p95_ms(latencies_ms);

        let mut grouped: BTreeMap<&str, (Vec<CaseResult>, Vec<f64>)> = BTreeMap::new();
        for (idx, result) in results.iter().enumerate() {
            let group = case_groups
                .get(idx)
                .map(String::as_str)
                .filter(|g| !g.is_empty())
                .unwrap_or("general");
            let entry = grouped.entry(group).or_default();
            entry.0.push(result.clone());
            if let Some(&lat) = latencies_ms.get(idx) {
                entry.1.push(lat);
            }
        }

        overall.groups = grouped
            .into_iter()
            .map(|(group, (group_results, group_latencies))| {
                let m = Self::from_results(dataset, &group_results, k);
                GroupMetrics {
                    group: group.to_string(),
                    num_cases: m.num_cases,
                    recall_at_k: m.recall_at_k,
                    mrr: m.mrr,
                    hit_rate: m.hit_rate,
                    p95_ms: compute_p95_ms(&group_latencies),
                }
            })
            .collect();

        overall
    }

    /// Compute metrics from per-case outcomes with optional per-case expected ranks.
    ///
    /// Rank deviation σ is calculated as:
    ///   σ = sqrt( 1/N * sum( (actual_rank_i - expected_rank_i)^2 ) )
    /// where actual_rank_i is the 1-based rank of the first hit (or k+1 if missed).
    pub fn from_results_with_expected(
        dataset: &str,
        results: &[CaseResult],
        k: usize,
        expected_ranks: &[usize],
    ) -> Self {
        let num = results.len();
        if num == 0 {
            return Self {
                dataset: dataset.to_string(),
                num_cases: 0,
                recall_at_k: 0.0,
                mrr: 0.0,
                hit_rate: 0.0,
                k,
                precision_at_k: 0.0,
                sigma: 0.0,
                category: None,
                p95_ms: 0.0,
                groups: Vec::new(),
            };
        }
        let hits = results.iter().filter(|r| r.hit).count();
        let recall = hits as f64 / num as f64;
        let precision = hits as f64 / (num as f64 * k as f64);
        let mrr = results
            .iter()
            .filter_map(|r| r.first_hit_rank.map(|rank| 1.0 / rank as f64))
            .sum::<f64>()
            / num as f64;

        let sum_sq_diff: f64 = results
            .iter()
            .enumerate()
            .map(|(idx, r)| {
                let exp = expected_ranks.get(idx).copied().unwrap_or(1) as f64;
                let actual = r
                    .first_hit_rank
                    .map(|rank| rank as f64)
                    .unwrap_or((k + 1) as f64);
                let diff = actual - exp;
                diff * diff
            })
            .sum();

        let sigma = (sum_sq_diff / num as f64).sqrt();

        Self {
            dataset: dataset.to_string(),
            num_cases: num,
            recall_at_k: recall,
            mrr,
            hit_rate: recall, // with a single expected_path per case, hit_rate == recall
            k,
            precision_at_k: precision,
            sigma,
            category: None,
            p95_ms: 0.0,
            groups: Vec::new(),
        }
    }
}

/// Seed an isolated temporary `VecSqliteMemoryStore` + `QmdMemory` with `dataset.documents`
/// and evaluate every case through live `search_pipelined` at `limit = k`.
pub async fn run_offline_benchmark(
    dataset: &EvalDataset,
    k: usize,
) -> Result<BenchmarkReport, EvalError> {
    let temp_dir = tempfile::tempdir()
        .map_err(|e| EvalError::Io(format!("create temp benchmark dir: {e}")))?;
    let db_path = temp_dir.path().join("offline_benchmark.db");
    let store = crate::memory::sqlite_vec_store::VecSqliteMemoryStore::new(
        crate::memory::sqlite_vec_store::VecSqliteStoreConfig {
            path: db_path,
            embedding_dimensions: 0,
        },
    )
    .await
    .map_err(|e| EvalError::Runtime(format!("open isolated vec store: {e}")))?;

    let workspace = format!("offline-bench-{}", ulid::Ulid::new());
    let memory = crate::memory::qmd::QmdMemory::new_with_workspace(
        Arc::new(tokio::sync::RwLock::new(Vec::new())),
        workspace,
    );
    memory.set_store(Arc::new(store)).await;

    for doc in &dataset.documents {
        let mut metadata = if doc.metadata.is_object() {
            doc.metadata.clone()
        } else {
            serde_json::json!({})
        };
        if let (Some(kind), Some(obj)) = (doc.kind.as_deref(), metadata.as_object_mut()) {
            obj.entry("kind".to_string())
                .or_insert_with(|| serde_json::Value::String(kind.to_string()));
        }
        crate::memory::qmd::writer::add_document(
            &memory,
            doc.path.clone(),
            doc.content.clone(),
            metadata,
        )
        .await
        .map_err(|e| EvalError::Runtime(format!("seed document '{}': {e}", doc.path)))?;
    }

    let mut case_results = Vec::with_capacity(dataset.cases.len());
    let mut case_groups = Vec::with_capacity(dataset.cases.len());
    let mut latencies_ms = Vec::with_capacity(dataset.cases.len());

    for case in &dataset.cases {
        let started = Instant::now();
        let search =
            crate::memory::hybrid_retrieval::search_pipelined(&memory, &case.query, k, None)
                .await
                .map_err(|e| EvalError::Runtime(format!("search case '{}': {e}", case.id)))?;
        latencies_ms.push(started.elapsed().as_secs_f64() * 1000.0);

        let first_hit_rank = search
            .docs
            .iter()
            .position(|doc| {
                is_hit(&doc.path, &case.expected_path) || is_hit(&doc.content, &case.expected_path)
            })
            .map(|idx| idx + 1);
        case_results.push(CaseResult {
            case_id: case.id.clone(),
            hit: first_hit_rank.is_some(),
            first_hit_rank,
        });
        case_groups.push(case.category.clone());
    }

    let mut overall = RetrievalMetrics::from_results_with_groups_and_latencies(
        &dataset.dataset,
        &case_results,
        &case_groups,
        &latencies_ms,
        k,
    );
    let groups = std::mem::take(&mut overall.groups);

    Ok(BenchmarkReport {
        dataset: dataset.dataset.clone(),
        version: dataset
            .version
            .clone()
            .unwrap_or_else(|| "unversioned".to_string()),
        k,
        num_documents: dataset.documents.len(),
        num_cases: dataset.cases.len(),
        overall,
        groups,
    })
}

/// Error type for evaluation operations.
#[derive(Debug)]
pub enum EvalError {
    Io(String),
    Parse(String),
    Runtime(String),
}

impl std::fmt::Display for EvalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EvalError::Io(m) | EvalError::Parse(m) | EvalError::Runtime(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for EvalError {}

/// Check whether a retrieved result hits the expected ground-truth path.
///
/// A hit is a case-insensitive substring match on path/title/content, so it works
/// regardless of whether the retriever returns a filesystem path, a memory title,
/// or document content.
pub fn is_hit(result_text: &str, expected: &str) -> bool {
    if expected.is_empty() {
        return false;
    }
    result_text
        .to_ascii_lowercase()
        .contains(&expected.to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_hit_case_insensitive_substring() {
        assert!(is_hit("src/repo/xavier/main.rs", "repo/xavier"));
        assert!(is_hit("REPO/XAVIER/schema", "repo/xavier"));
        assert!(!is_hit("src/lib.rs", "repo/xavier"));
        assert!(!is_hit("anything", ""));
    }

    #[test]
    fn test_from_pairs_builds_dataset() {
        let ds = EvalDataset::from_pairs("test", &[("q1", "e1"), ("q2", "e2")]);
        assert_eq!(ds.dataset, "test");
        assert_eq!(ds.cases.len(), 2);
        assert_eq!(ds.cases[0].query, "q1");
        assert_eq!(ds.cases[1].expected_path, "e2");
    }

    #[test]
    fn test_metrics_perfect_recall() {
        let results = vec![
            CaseResult {
                case_id: "a".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
            CaseResult {
                case_id: "b".into(),
                hit: true,
                first_hit_rank: Some(2),
            },
        ];
        let m = RetrievalMetrics::from_results("t", &results, 5);
        assert!((m.recall_at_k - 1.0).abs() < 1e-9);
        assert!((m.mrr - 0.75).abs() < 1e-9); // (1/1 + 1/2) / 2
    }

    #[test]
    fn test_metrics_zero_recall() {
        let results = vec![
            CaseResult {
                case_id: "a".into(),
                hit: false,
                first_hit_rank: None,
            },
            CaseResult {
                case_id: "b".into(),
                hit: false,
                first_hit_rank: None,
            },
        ];
        let m = RetrievalMetrics::from_results("t", &results, 5);
        assert!(m.recall_at_k.abs() < 1e-9);
        assert!(m.mrr.abs() < 1e-9);
    }

    #[test]
    fn test_metrics_partial_recall() {
        let results = vec![
            CaseResult {
                case_id: "a".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
            CaseResult {
                case_id: "b".into(),
                hit: false,
                first_hit_rank: None,
            },
            CaseResult {
                case_id: "c".into(),
                hit: true,
                first_hit_rank: Some(3),
            },
        ];
        let m = RetrievalMetrics::from_results("t", &results, 5);
        assert!((m.recall_at_k - (2.0 / 3.0)).abs() < 1e-9);
        // MRR = (1/1 + 0 + 1/3) / 3
        assert!((m.mrr - (4.0 / 9.0)).abs() < 1e-9);
    }

    #[test]
    fn test_metrics_empty() {
        let m = RetrievalMetrics::from_results("t", &[], 5);
        assert_eq!(m.num_cases, 0);
        assert!(m.recall_at_k.abs() < 1e-9);
    }

    #[test]
    fn test_precision_all_hits_is_one_over_k() {
        // When all cases hit, precision = num_cases / (num_cases * k) = 1/k.
        let results = vec![
            CaseResult {
                case_id: "a".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
            CaseResult {
                case_id: "b".into(),
                hit: true,
                first_hit_rank: Some(2),
            },
        ];
        let m = RetrievalMetrics::from_results("t", &results, 5);
        // precision = 2 / (2 * 5) = 0.2 = 1/k
        assert!((m.precision_at_k - 0.2).abs() < 1e-9);
        // With k=1, precision == recall when all hit
        let m1 = RetrievalMetrics::from_results("t", &results, 1);
        assert!((m1.precision_at_k - 1.0).abs() < 1e-9);
    }

    #[test]
    fn test_precision_partial_recall_less_than_one() {
        // Partial hits: precision < 1/k.
        let results = vec![
            CaseResult {
                case_id: "a".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
            CaseResult {
                case_id: "b".into(),
                hit: false,
                first_hit_rank: None,
            },
            CaseResult {
                case_id: "c".into(),
                hit: true,
                first_hit_rank: Some(3),
            },
        ];
        let m = RetrievalMetrics::from_results("t", &results, 5);
        // precision = 2 / (3 * 5) = 2/15 ≈ 0.1333
        assert!(m.precision_at_k < 1.0);
        assert!((m.precision_at_k - (2.0 / 15.0)).abs() < 1e-9);
    }

    #[test]
    fn test_sigma_rank_deviation_calculation() {
        // Perfect rank 1 retrieval for all expected rank 1 -> sigma = 0.0
        let results = vec![
            CaseResult {
                case_id: "a".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
            CaseResult {
                case_id: "b".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
        ];
        let m = RetrievalMetrics::from_results_with_expected("t", &results, 5, &[1, 1]);
        assert_eq!(m.sigma, 0.0);

        // Actual ranks [2, 1] vs expected [1, 1] -> diffs [1, 0] -> sq_diffs [1, 0] -> mean 0.5 -> sigma = sqrt(0.5) ≈ 0.7071
        let results_dev = vec![
            CaseResult {
                case_id: "a".into(),
                hit: true,
                first_hit_rank: Some(2),
            },
            CaseResult {
                case_id: "b".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
        ];
        let m_dev = RetrievalMetrics::from_results_with_expected("t", &results_dev, 5, &[1, 1]);
        assert!((m_dev.sigma - (0.5_f64).sqrt()).abs() < 1e-6);
    }

    #[test]
    fn test_compute_p95_ms() {
        assert_eq!(compute_p95_ms(&[]), 0.0);
        assert_eq!(compute_p95_ms(&[4.2]), 4.2);
        let samples: Vec<f64> = (1..=20).rev().map(|n| n as f64).collect();
        assert_eq!(compute_p95_ms(&samples), 19.0);
    }

    #[test]
    fn test_grouped_metrics_and_p95_aggregation() {
        let results = vec![
            CaseResult {
                case_id: "en-1".into(),
                hit: true,
                first_hit_rank: Some(1),
            },
            CaseResult {
                case_id: "es-1".into(),
                hit: true,
                first_hit_rank: Some(2),
            },
            CaseResult {
                case_id: "es-2".into(),
                hit: false,
                first_hit_rank: None,
            },
        ];
        let groups = vec!["english".into(), "spanish".into(), "spanish".into()];
        let latencies = vec![1.5, 4.0, 2.0];
        let m = RetrievalMetrics::from_results_with_groups_and_latencies(
            "grouped", &results, &groups, &latencies, 5,
        );
        assert_eq!(m.num_cases, 3);
        assert_eq!(m.p95_ms, 4.0);
        assert_eq!(m.groups.len(), 2);
        assert_eq!(m.groups[0].group, "english");
        assert!((m.groups[0].recall_at_k - 1.0).abs() < 1e-9);
        assert_eq!(m.groups[0].p95_ms, 1.5);
        assert_eq!(m.groups[1].group, "spanish");
        assert!((m.groups[1].recall_at_k - 0.5).abs() < 1e-9);
        assert!((m.groups[1].mrr - 0.25).abs() < 1e-9);
        assert_eq!(m.groups[1].p95_ms, 4.0);
    }

    #[test]
    fn test_load_versioned_dataset_parses_documents_and_groups() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("scripts/benchmarks/datasets/offline_retrieval_v1.json");
        let ds = EvalDataset::load(&path).expect("versioned offline dataset must load");
        assert_eq!(ds.dataset, "offline_retrieval_v1");
        assert_eq!(ds.version.as_deref(), Some("1.0.0"));
        assert!(!ds.documents.is_empty());
        assert_eq!(ds.cases.len(), 12);
        for expected_group in ["english", "spanish", "superseded", "near_duplicate"] {
            assert!(
                ds.cases.iter().any(|c| c.category == expected_group),
                "missing group '{expected_group}'"
            );
        }
    }

    #[tokio::test]
    async fn test_run_offline_benchmark_isolated_temp_dir() {
        let _env = crate::settings::tests::TempEnv::new();
        std::env::set_var("XAVIER_EMBEDDER", "disabled");

        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("scripts/benchmarks/datasets/offline_retrieval_v1.json");
        let ds = EvalDataset::load(&path).expect("load offline dataset");
        let report = run_offline_benchmark(&ds, 5)
            .await
            .expect("offline benchmark should succeed");

        assert_eq!(report.dataset, "offline_retrieval_v1");
        assert_eq!(report.version, "1.0.0");
        assert_eq!(report.num_documents, ds.documents.len());
        assert_eq!(report.num_cases, ds.cases.len());
        assert_eq!(report.groups.len(), 4);
        assert!(report.overall.recall_at_k > 0.0);
        assert!(report.overall.mrr > 0.0);
        assert!(report.overall.p95_ms >= 0.0);
        for g in &report.groups {
            assert!(g.num_cases > 0);
            assert!(g.p95_ms >= 0.0);
        }
    }
}
