# Xavier Training Studio (experimental)

Compile with experimental-training. Requests require the existing protected router and configuration-edit permission. The three routes are excluded from the public allowlist.

The local operator must stage an explicit consent export under data/datasets/studio/sources/<namespace>/samples.jsonl in the workspace. Each line is a RawTrainingSample with id, sync_scope, consent_granted, consent_revoked, instruction, input_context and output. Only project and public records with explicit, unrevoked consent qualify. Refresh the source before each run. No consent is inferred from memory visibility. Review all text manually because pattern matching cannot guarantee anonymous data.

POST /v1/studio/audit-p3 accepts a namespace and returns counts only. POST /v1/studio/prepare-bundle accepts TrainingJobSpec and repeats the audit before returning manifest, train_jsonl and notebook. Run IDs must be unique. The backend uses local Python in isolated mode. Only the notebook executed interactively in Colab installs training packages. Do not upload datasets without explicit review and permission. OAuth must use drive.file. No background execution, tunnel or service is required.

For local verification place the returned artifact under data/datasets/studio/runs/<run_id>/ and POST the artifact manifest to /v1/studio/import-verify. The endpoint checks the staged job, target, declared dimension, name, size and SHA-256. A self-reported digest cannot authenticate the model producer. No model is loaded. Benchmark and promotion remain disabled until the candidate can be evaluated separately. End-to-end OAuth, training and import are unverified. No GPU availability is guaranteed.
