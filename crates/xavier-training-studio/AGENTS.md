# AGENTS.md — `crates/xavier-training-studio`

## Propósito y Fronteras (ADR-019 & ADR-033)
- Lógica determinista y auditable de **Xavier Training Studio** (`#![forbid(unsafe_code)]`, 0 I/O de red, 100% compilable offline).
- **Privacy Level P3 Gate (`privacy_p3.rs`):** Ningún dataset sale hacia Google Drive/Colab sin pasar el filtro P3 (bloquea `sync_scope = secret`, excluye registros sin consentimiento o revocados, redacta rutas absolutas `$HOME`/`C:\Users\...`, correos y tokens/claves).
- **Cumplimiento ToS Google Colab (`manifest.rs`):** Fija el contrato de ejecución interactiva iniciada por el dueño de la cuenta con alcance mínimo `https://www.googleapis.com/auth/drive.file` (prohíbe servidores proxy/ngrok o automatización sin interacción).
- **Verificación de Artefactos (`manifest.rs` + `benchmark_delta.rs`):** Todo `.gguf` o `.onnx` re-importado se valida por `SHA-256`, extensión permitida, dimensión (`768d` para embeddings `ADR-042`) y gate de no-regresión antes de promoverlo en Xavier.

## Verificación Obligatoria
```bash
cargo test --offline -p xavier-training-studio
cargo clippy --offline -p xavier-training-studio --all-targets -- -D warnings
```
