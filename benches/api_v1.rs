use axum::{extract::Query, Extension, Json};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use std::sync::Arc;
use tokio::runtime::Runtime;
use xavier::agents::RuntimeConfig;
use xavier::server::v1_api::{
    v1_memories_add, v1_memories_graph, v1_memories_list, v1_memories_search, V1AddMemoryRequest,
    V1AddParams, V1PaginationParams, V1SearchRequest,
};
use xavier::workspace::{WorkspaceConfig, WorkspaceContext, WorkspaceState};

fn bench_v1_api(c: &mut Criterion) {
    let runtime = Runtime::new().expect("tokio runtime");

    let temp_dir = std::env::temp_dir().join(format!("xavier-bench-{}", std::process::id()));
    std::fs::create_dir_all(&temp_dir).expect("test assertion");

    let workspace = runtime.block_on(async {
        WorkspaceState::new(
            WorkspaceConfig {
                id: "bench".to_string(),
                token: "bench-token".to_string(),
                plan: xavier::workspace::PlanTier::Pro,
                memory_backend: xavier::memory::MemoryBackend::File,
                storage_limit_bytes: None,
                request_limit: None,
                request_unit_limit: None,
                embedding_provider_mode: xavier::workspace::EmbeddingProviderMode::BringYourOwn,
                managed_google_embeddings: false,
                sync_policy: xavier::workspace::SyncPolicy::LocalOnly,
                protocol: Default::default(),
                dedup: Default::default(),
            },
            RuntimeConfig::default(),
            temp_dir.join("threads"),
        )
        .await
        .expect("test assertion")
    });

    let context = WorkspaceContext {
        workspace_id: "bench".to_string(),
        workspace: Arc::new(workspace),
    };

    // Pre-fill memory with some documents for search and list benchmarks
    runtime.block_on(async {
        for i in 0..100 {
            let _ = context.workspace.memory.add_document(
                format!("bench/doc/{}", i),
                format!("This is benchmark document number {} containing some content for semantic search testing.", i),
                serde_json::json!({"index": i})
            ).await;
        }
    });

    c.bench_function("v1_memories_add", |b| {
        b.iter(|| {
            runtime.block_on(async {
                let payload = V1AddMemoryRequest {
                    messages: None,
                    text: Some("new benchmark memory".to_string()),
                    metadata: None,
                    user_id: Some("bench-user".to_string()),
                    path: None,
                    kind: None,
                    evidence_kind: None,
                    namespace: None,
                    mode: None,
                    provenance: None,
                };
                v1_memories_add(
                    Extension(context.clone()),
                    None,
                    Query(V1AddParams { mode: None }),
                    Json(payload),
                )
                .await
            })
        });
    });

    c.bench_function("v1_memories_list_100", |b| {
        b.iter(|| {
            runtime.block_on(async {
                let params = V1PaginationParams {
                    limit: Some(100),
                    offset: Some(0),
                };
                v1_memories_list(Extension(context.clone()), None, Query(params)).await
            })
        });
    });

    c.bench_function("v1_memories_search", |b| {
        b.iter(|| {
            runtime.block_on(async {
                let payload = V1SearchRequest {
                    query: "benchmark document content".to_string(),
                    limit: Some(5),
                    offset: None,
                    filters: None,
                    active_zones: None,
                    mode: None,
                };
                // F2.2: la búsqueda exige el techo del solicitante; el bench usa el default.
                v1_memories_search(Extension(context.clone()), None, Json(payload)).await
            })
        });
    });

    c.bench_function("sync_export_100_docs", |b| {
        let docs = runtime.block_on(async { context.workspace.memory.all_documents().await });
        b.iter(|| {
            let mut manifest = xavier::sync::chunks::ChunkManifest::default();
            let _ = xavier::sync::chunks::export_to_chunk(&temp_dir, &docs, &mut manifest);
        });
    });

    let mut graph_group = c.benchmark_group("v1_memories_graph");
    graph_group.sample_size(20);
    for &doc_count in &[200usize, 2_000usize] {
        let graph_dir = temp_dir.join(format!("graph-{}", doc_count));
        std::fs::create_dir_all(&graph_dir).expect("create graph bench dir");
        let graph_ws = runtime.block_on(async {
            WorkspaceState::new(
                WorkspaceConfig {
                    id: format!("bench-graph-{}", doc_count),
                    token: "bench-token".to_string(),
                    plan: xavier::workspace::PlanTier::Pro,
                    memory_backend: xavier::memory::MemoryBackend::File,
                    storage_limit_bytes: None,
                    request_limit: None,
                    request_unit_limit: None,
                    embedding_provider_mode: xavier::workspace::EmbeddingProviderMode::BringYourOwn,
                    managed_google_embeddings: false,
                    sync_policy: xavier::workspace::SyncPolicy::LocalOnly,
                    protocol: Default::default(),
                    dedup: Default::default(),
                },
                RuntimeConfig::default(),
                graph_dir.join("threads"),
            )
            .await
            .expect("create graph bench workspace")
        });
        let graph_context = WorkspaceContext {
            workspace_id: format!("bench-graph-{}", doc_count),
            workspace: Arc::new(graph_ws),
        };

        runtime.block_on(async {
            for i in 0..doc_count {
                let t1 = (i + 1) % doc_count;
                let t2 = (i + 7) % doc_count;
                let t3 = ((i + 13) % doc_count) & !1;
                let prefix = if i % 2 == 0 {
                    format!("PrefixTarget-{}", i)
                } else {
                    format!("# Shared Note {}", i)
                };
                let content = format!(
                    "{prefix}: references [[doc title {t1}]], [[GRAPH/DOC/{t2}]], [[PrefixTarget-{t3}]], [[# Shared Note]], and [[missing-{i}]].",
                );
                let _ = graph_context
                    .workspace
                    .memory
                    .add_document(
                        format!("graph/doc/{}", i),
                        content,
                        serde_json::json!({
                            "title": format!("Doc Title {}", i),
                            "index": i
                        }),
                    )
                    .await;
            }
        });

        graph_group.bench_with_input(
            BenchmarkId::from_parameter(doc_count),
            &doc_count,
            |b, _| {
                b.iter(|| {
                    runtime.block_on(async {
                        v1_memories_graph(
                            Extension(graph_context.clone()),
                            Some(Extension(
                                xavier::security::clearance::ClearanceLevel::TopSecret,
                            )),
                        )
                        .await
                    })
                });
            },
        );
    }
    graph_group.finish();
}

criterion_group!(v1_api_benches, bench_v1_api);
criterion_main!(v1_api_benches);

// Sandbox HOME/XDG/XAVIER_* dirs before main: tests must never touch the real ~/.xavier.
xavier::isolate_test_process!();
