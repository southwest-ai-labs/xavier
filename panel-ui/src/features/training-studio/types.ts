export const REQUIRED_DRIVE_OAUTH_SCOPE = "https://www.googleapis.com/auth/drive.file" as const;

export type TrainingTarget = "slm_lora_gguf" | "custom_embedding_onnx";

export type GpuTierProfile = "auto_detect" | "t4" | "l4" | "a100";

export interface P3AuditSummary {
  readonly privacy_level: "P3";
  readonly total_scanned: number;
  readonly included_records: number;
  readonly excluded_records_secret_scope: number;
  readonly excluded_records_no_consent: number;
  readonly excluded_records_revoked: number;
  readonly excluded_records_secret_leak: number;
  readonly total_redactions: number;
  readonly secrets_remaining: number;
  readonly passed: boolean;
}

export interface StudioJobDraft {
  readonly runId: string;
  readonly namespace: string;
  readonly target: TrainingTarget;
  readonly baseModel: string;
  readonly expertName: string;
  readonly gpuProfile: GpuTierProfile;
  readonly epochs: number;
  readonly learningRate: number;
  readonly loraRank: number;
  readonly embeddingDim: number;
}

export interface ColabLaunchResult {
  readonly runId: string;
  readonly driveFolderId: string;
  readonly notebookFileId: string;
  readonly colabLaunchUrl: string;
  readonly uploadedFiles: readonly string[];
}

export interface ImportedArtifactManifest {
  readonly run_id: string;
  readonly target: TrainingTarget;
  readonly filename: string;
  readonly sha256_hex: string;
  readonly byte_size: number;
  readonly embedding_dim: number | null;
  readonly gpu_detected: string;
  readonly final_train_loss: number;
}

export interface BenchmarkSnapshotView {
  readonly recall_at_5: number;
  readonly mrr: number;
  readonly ndcg_at_10: number;
  readonly latency_p95_ms: number;
}

export interface BenchmarkDeltaView {
  readonly baseline: BenchmarkSnapshotView;
  readonly candidate: BenchmarkSnapshotView;
  readonly decision: "promote_candidate" | "keep_baseline" | "reject_regression";
  readonly reason: string;
}
