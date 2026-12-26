use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkSnapshot {
    pub recall_at_5: f64,
    pub mrr: f64,
    pub ndcg_at_10: f64,
    pub latency_p95_ms: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromotionDecision {
    PromoteCandidate,
    KeepBaseline,
    RejectRegression,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BenchmarkDeltaReport {
    pub recall_at_5_delta: f64,
    pub mrr_delta: f64,
    pub ndcg_at_10_delta: f64,
    pub latency_p95_delta_ms: f64,
    pub decision: PromotionDecision,
    pub reason: String,
}

/// Evaluates whether a newly fine-tuned Colab artifact improves Xavier retrieval without
/// regressing Recall@5 or exceeding latency budgets.
pub fn compare_before_after(
    baseline: BenchmarkSnapshot,
    candidate: BenchmarkSnapshot,
    max_p95_latency_ms: f64,
) -> BenchmarkDeltaReport {
    let recall_delta = candidate.recall_at_5 - baseline.recall_at_5;
    let mrr_delta = candidate.mrr - baseline.mrr;
    let ndcg_delta = candidate.ndcg_at_10 - baseline.ndcg_at_10;
    let lat_delta = candidate.latency_p95_ms - baseline.latency_p95_ms;

    let (decision, reason) = if candidate.recall_at_5 < baseline.recall_at_5 - 0.01 {
        (
            PromotionDecision::RejectRegression,
            "Recall@5 regressed by more than 1 percentage point".to_string(),
        )
    } else if candidate.latency_p95_ms > max_p95_latency_ms {
        (
            PromotionDecision::RejectRegression,
            format!(
                "p95 latency ({:.1} ms) exceeded budget ({:.1} ms)",
                candidate.latency_p95_ms, max_p95_latency_ms
            ),
        )
    } else if recall_delta >= 0.01 || mrr_delta >= 0.015 || ndcg_delta >= 0.015 {
        (
            PromotionDecision::PromoteCandidate,
            "Candidate measurably improved IR accuracy within latency budget".to_string(),
        )
    } else {
        (
            PromotionDecision::KeepBaseline,
            "No statistically meaningful gain over baseline".to_string(),
        )
    };

    BenchmarkDeltaReport {
        recall_at_5_delta: recall_delta,
        mrr_delta,
        ndcg_at_10_delta: ndcg_delta,
        latency_p95_delta_ms: lat_delta,
        decision,
        reason,
    }
}
