//! Repeatable before-and-after benchmark comparing `QmdMemory::all_documents`
//! baselines against borrowed read projections (`QmdMemory::with_documents`)
//! on a 5,000-document corpus with 768-dimensional embeddings.
//!
//! Run with:
//!   cargo bench --bench qmd_read_projections --features ci-safe

use axum::{extract::Query, Extension, Json};
use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use xavier::agents::RuntimeConfig;
use xavier::memory::qmd_memory::{MemoryDocument, NavEntry};
use xavier::server::v1_api::{
    v1_memories_list, v1_memories_prune, v1_memory_recall_stats, V1PaginationParams, V1PruneRequest,
};
use xavier::workspace::{WorkspaceConfig, WorkspaceContext, WorkspaceState};

struct CountingAllocator;

static ALLOC_COUNT: AtomicU64 = AtomicU64::new(0);
static ALLOC_BYTES: AtomicU64 = AtomicU64::new(0);

#[global_allocator]
static GLOBAL: CountingAllocator = CountingAllocator;

// SAFETY: Delegates directly to `std::alloc::System` while recording atomic
// allocation counters.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
        // SAFETY: Forwarding layout directly to the system allocator.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: Forwarding pointer and layout directly to the system allocator.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOC_COUNT.fetch_add(1, Ordering::Relaxed);
        ALLOC_BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
        // SAFETY: Forwarding pointer, layout, and new_size directly to the system allocator.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

fn reset_alloc_counters() {
    ALLOC_COUNT.store(0, Ordering::SeqCst);
    ALLOC_BYTES.store(0, Ordering::SeqCst);
}

fn read_alloc_counters() -> (u64, u64) {
    (
        ALLOC_COUNT.load(Ordering::SeqCst),
        ALLOC_BYTES.load(Ordering::SeqCst),
    )
}

#[derive(Debug)]
struct BenchResult {
    avg_latency: Duration,
    avg_alloc_count: u64,
    avg_alloc_bytes: u64,
}

fn measure<F>(iters: usize, mut f: F) -> BenchResult
where
    F: FnMut(),
{
    // Warmup iteration
    f();

    reset_alloc_counters();
    let start = Instant::now();
    for _ in 0..iters {
        f();
    }
    let elapsed = start.elapsed();
    let (allocs, bytes) = read_alloc_counters();

    BenchResult {
        avg_latency: elapsed / iters as u32,
        avg_alloc_count: allocs / iters as u64,
        avg_alloc_bytes: bytes / iters as u64,
    }
}

/// Baseline implementation mirroring pre-migration `QmdMemory::ls` via `all_documents()`.
async fn baseline_ls(ctx: &WorkspaceContext, path_prefix: &str) -> Vec<NavEntry> {
    let docs = ctx.workspace.memory.all_documents().await;
    let prefix = if path_prefix.is_empty() || path_prefix == "/" {
        String::new()
    } else {
        let mut p = path_prefix.to_string();
        if p.starts_with('/') {
            p.remove(0);
        }
        if !p.is_empty() && !p.ends_with('/') {
            p.push('/');
        }
        p
    };

    let mut entries: HashMap<String, NavEntry> = HashMap::new();
    for doc in docs {
        let doc_path = doc.path.strip_prefix('/').unwrap_or(&doc.path);
        if let Some(remainder) = doc_path.strip_prefix(&prefix) {
            if remainder.is_empty() {
                continue;
            }
            let parts: Vec<&str> = remainder.split('/').collect();
            let name = parts[0];
            let is_dir = parts.len() > 1;
            let is_doc = parts.len() == 1;
            let entry_path = if prefix.is_empty() {
                name.to_string()
            } else {
                format!("{prefix}{name}")
            };
            let entry = entries.entry(name.to_string()).or_insert_with(|| NavEntry {
                name: name.to_string(),
                path: entry_path,
                is_dir: false,
                is_doc: false,
                id: None,
            });
            if is_dir {
                entry.is_dir = true;
            }
            if is_doc {
                entry.is_doc = true;
                entry.id = doc.id.clone();
            }
        }
    }
    let mut result: Vec<NavEntry> = entries.into_values().collect();
    result.sort_by(|a, b| a.name.cmp(&b.name));
    result
}

/// Baseline mirroring pre-migration `v1_memory_recall_stats` via `all_documents()`.
async fn baseline_stats(ctx: &WorkspaceContext) -> (usize, HashMap<String, usize>) {
    let all_docs = ctx.workspace.memory.all_documents().await;
    let primary_docs: Vec<_> = all_docs
        .into_iter()
        .filter(|d| {
            d.metadata
                .get("derived")
                .and_then(|v| v.as_bool())
                .map(|b| !b)
                .unwrap_or(true)
        })
        .collect();
    let mut by_ns: HashMap<String, usize> = HashMap::new();
    for doc in &primary_docs {
        let ns = doc
            .metadata
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("default")
            .to_string();
        *by_ns.entry(ns).or_insert(0) += 1;
    }
    (primary_docs.len(), by_ns)
}

/// Baseline mirroring pre-migration `v1_memories_list` (`limit=20`) via `all_documents()`.
async fn baseline_list_20(ctx: &WorkspaceContext) -> (usize, Vec<String>) {
    let all_docs: Vec<_> = ctx
        .workspace
        .memory
        .all_documents()
        .await
        .into_iter()
        .filter(|d| {
            d.metadata
                .get("derived")
                .and_then(|v| v.as_bool())
                .map(|b| !b)
                .unwrap_or(true)
        })
        .collect();
    let total = all_docs.len();
    let page: Vec<String> = all_docs
        .into_iter()
        .take(20)
        .map(|d| d.id.unwrap_or_default())
        .collect();
    (total, page)
}

/// Baseline mirroring pre-migration `v1_memories_prune` (`dry_run=true`) via `all_documents()`.
async fn baseline_prune_dry_run(ctx: &WorkspaceContext, kind: &str) -> usize {
    let docs = ctx.workspace.memory.all_documents().await;
    let mut matched = Vec::new();
    for doc in docs {
        let doc_kind = doc
            .metadata
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if doc_kind.eq_ignore_ascii_case(kind) {
            matched.push(doc);
        }
    }
    matched.len()
}

fn print_comparison(name: &str, before: &BenchResult, after: &BenchResult) {
    let speedup = before.avg_latency.as_secs_f64() / after.avg_latency.as_secs_f64().max(1e-9);
    let mem_reduction = if before.avg_alloc_bytes > 0 {
        (1.0 - (after.avg_alloc_bytes as f64 / before.avg_alloc_bytes as f64)) * 100.0
    } else {
        0.0
    };
    println!(
        "{name:<28} | before: {:>8.2} ms, {:>10} B ({:>6} allocs) | after: {:>8.2} ms, {:>10} B ({:>6} allocs) | {:>6.1}x faster, {:>5.1}% less alloc",
        before.avg_latency.as_secs_f64() * 1000.0,
        before.avg_alloc_bytes,
        before.avg_alloc_count,
        after.avg_latency.as_secs_f64() * 1000.0,
        after.avg_alloc_bytes,
        after.avg_alloc_count,
        speedup,
        mem_reduction,
    );
}

fn main() {
    const DOC_COUNT: usize = 5_000;
    const EMBEDDING_DIM: usize = 768;
    const ITERS: usize = 10;

    let runtime = Runtime::new().expect("tokio runtime");
    let temp_dir = tempfile::tempdir().expect("tempdir");

    let workspace = runtime.block_on(async {
        WorkspaceState::new(
            WorkspaceConfig {
                id: "bench-projections".to_string(),
                token: "bench-token".to_string(),
                plan: xavier::workspace::PlanTier::Pro,
                memory_backend: xavier::memory::MemoryBackend::Memory,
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
            temp_dir.path().join("threads"),
        )
        .await
        .expect("workspace state")
    });

    let ctx = WorkspaceContext {
        workspace_id: "bench-projections".to_string(),
        workspace: Arc::new(workspace),
    };

    // Populate 5,000 documents with 768-dimensional embeddings.
    let namespaces = ["docs", "notes", "decisions", "incidents", "specs"];
    let kinds = ["fact", "decision", "note", "event"];
    runtime.block_on(async {
        for i in 0..DOC_COUNT {
            let ns = namespaces[i % namespaces.len()];
            let kind = kinds[i % kinds.len()];
            let bucket = i % 50;
            let embedding = vec![(i % 100) as f32 * 0.01; EMBEDDING_DIM];
            let doc = MemoryDocument {
                id: Some(format!("doc-{i:05}")),
                path: format!("{ns}/bucket-{bucket:02}/item-{i:05}"),
                content: format!(
                    "Benchmark document {i} in namespace {ns} with kind {kind} and representative body text."
                ),
                metadata: serde_json::json!({
                    "kind": kind,
                    "source": ns,
                    "index": i,
                }),
                embedding,
                ..Default::default()
            };
            ctx.workspace.memory.add(doc).await.expect("add doc");
        }
    });

    println!(
        "\nQmdMemory Borrowed Read Projections Benchmark ({DOC_COUNT} docs, {EMBEDDING_DIM}-dim embeddings, {ITERS} iters):"
    );
    println!("{}", "-".repeat(145));

    // 1. v1_memory_recall_stats
    let stats_before = measure(ITERS, || {
        let res = runtime.block_on(baseline_stats(&ctx));
        std::hint::black_box(res);
    });
    let stats_after = measure(ITERS, || {
        let res = runtime.block_on(v1_memory_recall_stats(Extension(ctx.clone())));
        std::hint::black_box(res);
    });
    print_comparison("v1_memory_recall_stats", &stats_before, &stats_after);

    // 2. QmdMemory::ls
    let ls_before = measure(ITERS, || {
        let res = runtime.block_on(baseline_ls(&ctx, "docs"));
        std::hint::black_box(res);
    });
    let ls_after = measure(ITERS, || {
        let res = runtime
            .block_on(ctx.workspace.memory.ls("docs"))
            .expect("ls");
        std::hint::black_box(res);
    });
    print_comparison("QmdMemory::ls", &ls_before, &ls_after);

    // 3. v1_memories_list (limit=20)
    let list_before = measure(ITERS, || {
        let res = runtime.block_on(baseline_list_20(&ctx));
        std::hint::black_box(res);
    });
    let list_after = measure(ITERS, || {
        let params = V1PaginationParams {
            limit: Some(20),
            offset: Some(0),
        };
        let res = runtime.block_on(v1_memories_list(
            Extension(ctx.clone()),
            None,
            Query(params),
        ));
        std::hint::black_box(res);
    });
    print_comparison("v1_memories_list (limit=20)", &list_before, &list_after);

    // 4. v1_memories_prune (dry_run=true)
    let prune_before = measure(ITERS, || {
        let res = runtime.block_on(baseline_prune_dry_run(&ctx, "decision"));
        std::hint::black_box(res);
    });
    let prune_after = measure(ITERS, || {
        let payload = V1PruneRequest {
            kind: Some("decision".to_string()),
            path_prefix: None,
            older_than_days: None,
            dry_run: Some(true),
        };
        let res = runtime.block_on(v1_memories_prune(
            Extension(ctx.clone()),
            None,
            Json(payload),
        ));
        std::hint::black_box(res);
    });
    print_comparison("v1_memories_prune (dry_run)", &prune_before, &prune_after);

    println!("{}", "-".repeat(145));
}

// Sandbox HOME/XDG/XAVIER_* dirs before main: benchmarks must never touch the real ~/.xavier.
xavier::isolate_test_process!();
