//! feat-code-graph-index, feat-cg-blast-testgate, feat-cg-budget-query,
//! feat-cg-pagerank-router, feat-cg-incremental-ids, feat-cg-contracts-arch:
//! the code-graph query routes (`/code/blast-radius`, `/code/context`,
//! `/code/hubs`, `/code/situ`, `/code/call-chain`) through the production
//! router, against a fixture repo indexed by `/code/scan` and refreshed by
//! `/code/reindex`.
//!
//! Scans and reindexes write the per-repo graph (`<repo>/.xavier/code_graph.db`).
//! Queries reach that graph when the request carries `repo: {root}` (as the CLI
//! client does); `/code/hubs`, a GET, takes the same scope as `root` query
//! params. Without a scope the shared workspace graph is read.

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use serde_json::{json, Value};
use serial_test::serial;
use std::fs;
use std::path::{Path, PathBuf};
use tower::ServiceExt;

xavier::isolate_test_process!();

#[path = "router_harness/mod.rs"]
mod router_harness;
use router_harness::{jwt, test_app, TestApp};

use xavier::security::auth::UserRole;

const AUTH_RS: &str = "\
pub fn validate_token(token: &str) -> bool {
    !token.is_empty()
}

pub fn issue_session(user: &str) -> bool {
    validate_token(user)
}

pub fn refresh_session(user: &str) -> bool {
    validate_token(user) && issue_session(user)
}
";

const MAIN_RS: &str = "\
fn serve() -> bool {
    refresh_session(\"alice\")
}
";

const AUTH_FLOW_TEST_RS: &str = "\
#[test]
fn refresh_session_accepts_valid_user() {
    assert!(refresh_session(\"alice\"));
}

#[test]
fn validate_token_rejects_empty() {
    assert!(!validate_token(\"\"));
}
";

const REPORT_PY: &str = "\
def render_report(rows):
    return \"\\n\".join(str(r) for r in rows)
";

const ROTATE_RS: &str = "\npub fn rotate_token(old: &str) -> bool {\n    validate_token(old)\n}\n";

fn write_fixture(repo: &Path) {
    for (rel, body) in [
        ("src/auth.rs", AUTH_RS),
        ("src/main.rs", MAIN_RS),
        ("tests/auth_flow.rs", AUTH_FLOW_TEST_RS),
        ("tools/report.py", REPORT_PY),
    ] {
        let path = repo.join(rel);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(path, body).expect("write fixture");
    }
}

/// Sends one request through the production router and returns status + JSON body.
async fn send(
    app: &Router,
    method: Method,
    uri: &str,
    token: Option<&str>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(token) = token {
        req = req.header("authorization", format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => Body::from(value.to_string()),
        None => Body::empty(),
    };
    let res = app
        .clone()
        .oneshot(req.body(body).expect("request"))
        .await
        .expect("response");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024)
        .await
        .expect("body");
    let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, json)
}

/// Repo identity as the CLI client sends it: scopes a query to the scanned repo.
fn repo_scope(repo: &Path) -> Value {
    json!({ "root": repo.to_string_lossy() })
}

/// Initialise `repo` as a git checkout (with an initial commit), mirroring
/// `situ_route_uses_git_diff_in_repo_root_when_files_omitted`. The situ
/// handler validates any supplied repo scope as a real git root even when an
/// explicit `files` list is given, so a scoped fixture must carry `.git`;
/// user.name/user.email are set locally so the commit works on a clean CI
/// runner with no global git identity.
fn init_git_repo(repo: &Path) {
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(repo)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test User"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "initial"]);
}

/// Production router with the fixture repo scanned through `POST /code/scan`.
/// Returns the app guard, the repo root and an admin token.
async fn scanned_app() -> (TestApp, PathBuf, String) {
    let t = test_app().await;
    let repo = t.workspace_dir.join("repo");
    write_fixture(&repo);
    // Git-initialise BEFORE scanning so the per-repo graph is anchored at
    // this repo's own git root (and situ's repo-scope validation passes).
    init_git_repo(&repo);
    let admin = jwt(UserRole::Admin);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/scan",
        Some(&admin),
        Some(json!({ "path": repo.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["indexed_files"], 4, "{body}");
    assert!(body["indexed_symbols"].as_u64().unwrap_or(0) >= 6, "{body}");
    (t, repo, admin)
}

fn depth_of(results: &[Value], symbol: &str) -> Option<u64> {
    results
        .iter()
        .find(|r| r["symbol"] == symbol)
        .and_then(|r| r["depth"].as_u64())
}

#[tokio::test]
#[serial]
async fn scan_route_rejects_viewer_and_paths_outside_workspace() {
    let t = test_app().await;
    let repo = t.workspace_dir.join("repo");
    write_fixture(&repo);

    let readonly = jwt(UserRole::Readonly);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/scan",
        Some(&readonly),
        Some(json!({ "path": repo.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    // A writable directory outside the workspace: if containment failed, the
    // scan would write `.xavier/` here, inside this tempdir.
    let outside = tempfile::tempdir().expect("outside tempdir");
    write_fixture(outside.path());
    let admin = jwt(UserRole::Admin);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/scan",
        Some(&admin),
        Some(json!({ "path": outside.path().to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["status"], "error", "{body}");
    assert_eq!(
        body["message"], "path outside workspace not allowed",
        "{body}"
    );
    assert_eq!(body["indexed_files"], 0, "{body}");
}

#[tokio::test]
#[serial]
async fn reindex_route_makes_new_callers_visible_to_blast_radius() {
    let (t, repo, admin) = scanned_app().await;
    let scope = repo_scope(&repo);

    let (_, before) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        Some(&admin),
        Some(json!({ "name": "validate_token", "depth": 1, "repo": scope })),
    )
    .await;
    let before_results = before["results"].as_array().expect("results").clone();
    assert!(
        depth_of(&before_results, "rotate_token").is_none(),
        "rotate_token must not exist before the edit: {before}"
    );

    let auth_rs = repo.join("src/auth.rs");
    let mut updated = fs::read_to_string(&auth_rs).expect("read");
    updated.push_str(ROTATE_RS);
    // Advance mtime by >1s so incremental reindex detects the file change.
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    fs::write(&auth_rs, updated).expect("write");

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/reindex",
        Some(&admin),
        Some(json!({ "path": repo.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");

    // The new function must be indexed at all, not only linked.
    let (_, indexed) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        Some(&admin),
        Some(json!({ "name": "rotate_token", "depth": 1, "repo": scope })),
    )
    .await;
    assert_eq!(
        indexed["status"], "ok",
        "rotate_token not indexed after reindex: {indexed}"
    );

    let (_, after) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        Some(&admin),
        Some(json!({ "name": "validate_token", "depth": 1, "repo": scope })),
    )
    .await;
    let after_results = after["results"].as_array().expect("results").clone();
    assert_eq!(depth_of(&after_results, "rotate_token"), Some(1), "{after}");
}

#[tokio::test]
#[serial]
async fn blast_radius_route_returns_transitive_callers_with_depth() {
    let (t, repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        Some(&admin),
        Some(json!({ "name": "validate_token", "depth": 3, "repo": repo_scope(&repo) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["name"], "validate_token", "{body}");

    let results = body["results"].as_array().expect("results");
    assert_eq!(depth_of(results, "issue_session"), Some(1), "{body}");
    assert_eq!(depth_of(results, "refresh_session"), Some(1), "{body}");
    assert_eq!(depth_of(results, "serve"), Some(2), "{body}");

    let issue = results
        .iter()
        .find(|r| r["symbol"] == "issue_session")
        .expect("issue_session");
    assert!(
        issue["path"]
            .as_str()
            .unwrap_or("")
            .ends_with("src/auth.rs"),
        "{body}"
    );
    assert_eq!(body["count"].as_u64(), Some(results.len() as u64), "{body}");
}

#[tokio::test]
#[serial]
async fn blast_radius_route_refuses_unknown_symbol_and_requires_auth() {
    let (t, repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        Some(&admin),
        Some(json!({ "name": "no_such_symbol_xyz", "depth": 2, "repo": repo_scope(&repo) })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["status"], "error", "{body}");
    assert!(
        body["message"].as_str().is_some_and(|m| !m.is_empty()),
        "{body}"
    );

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        None,
        Some(json!({ "name": "validate_token", "repo": repo_scope(&repo) })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn call_chain_route_follows_calls_from_entry_point() {
    let (t, repo, admin) = scanned_app().await;
    let scope = repo_scope(&repo);

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/call-chain",
        Some(&admin),
        Some(json!({ "query": "serve", "depth": 3, "limit": 50, "repo": scope })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");

    let edges = body["results"].as_array().expect("results");
    // Symbol fields are stable-id hashes; names survive only in metadata.callee.
    let call = |edge: &Value| {
        edge["metadata"]["callee"]
            .as_str()
            .unwrap_or("")
            .to_string()
    };
    let serve_to_refresh = edges
        .iter()
        .find(|e| call(e) == "refresh_session" && e["file_path"] == "src/main.rs")
        .unwrap_or_else(|| panic!("serve -> refresh_session edge missing: {body}"));
    let refresh_to_validate = edges
        .iter()
        .find(|e| call(e) == "validate_token" && e["from_symbol"] == serve_to_refresh["to_symbol"]);
    assert!(
        refresh_to_validate.is_some(),
        "transitive refresh_session -> validate_token edge missing: {body}"
    );

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/call-chain",
        Some(&admin),
        Some(json!({ "query": "no_such_symbol_xyz", "repo": scope })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 0, "{body}");

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/code/call-chain",
        None,
        Some(json!({ "query": "serve", "repo": scope })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn context_route_requires_auth_and_is_empty_for_unknown_query() {
    let (t, _repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/context",
        Some(&admin),
        Some(json!({ "query": "no_such_symbol_xyz", "limit": 5 })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["count"], 0, "{body}");

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/code/context",
        None,
        Some(json!({ "query": "validate_token" })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn context_route_returns_symbol_with_incoming_references() {
    let (t, repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/context",
        Some(&admin),
        Some(json!({
            "query": "validate_token",
            "limit": 10,
            "budget_tokens": 4000,
            "repo": repo_scope(&repo),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let context = body["context"].as_array().expect("context");
    let entry = context
        .iter()
        .find(|c| c["symbol"] == "validate_token")
        .unwrap_or_else(|| panic!("validate_token missing from context: {body}"));
    assert_eq!(entry["symbol_type"], "Function", "{body}");
    assert!(
        entry["path"]
            .as_str()
            .unwrap_or("")
            .ends_with("src/auth.rs"),
        "{body}"
    );

    let callers: Vec<&str> = entry["references"]
        .as_array()
        .expect("references")
        .iter()
        .filter_map(|r| r["from_symbol"].as_str())
        .collect();
    assert!(
        callers.len() >= 2,
        "expected incoming references for validate_token: {callers:?}"
    );
}

#[tokio::test]
#[serial]
async fn context_route_kind_filter_spans_languages() {
    let (t, repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/context",
        Some(&admin),
        Some(json!({
            "query": "",
            "kind": "fn",
            "limit": 50,
            "budget_tokens": 8000,
            "repo": repo_scope(&repo),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let names: Vec<&str> = body["context"]
        .as_array()
        .expect("context")
        .iter()
        .filter_map(|c| c["symbol"].as_str())
        .collect();
    assert!(names.contains(&"validate_token"), "{body}");
    assert!(
        names.contains(&"render_report"),
        "python function missing: {body}"
    );
}

#[tokio::test]
#[serial]
async fn hubs_route_reports_min_degree_and_requires_auth() {
    let (t, _repo, admin) = scanned_app().await;

    let (status, body) = send(&t.app, Method::GET, "/code/hubs", Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["min_degree"], 3, "{body}");

    let (status, _) = send(&t.app, Method::GET, "/code/hubs", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn hubs_route_ranks_high_degree_symbol_after_scan() {
    let (t, repo, admin) = scanned_app().await;

    let uri = format!("/code/hubs?root={}", repo.to_string_lossy());
    let (status, body) = send(&t.app, Method::GET, &uri, Some(&admin), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let results = body["results"].as_array().expect("results");
    assert!(
        results
            .iter()
            .any(|h| h.to_string().contains("validate_token")),
        "validate_token (three callers) must be a hub: {body}"
    );
}

#[tokio::test]
#[serial]
async fn situ_route_refuses_empty_file_list_and_requires_auth() {
    let (t, _repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/situ",
        Some(&admin),
        Some(json!({ "files": [] })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "refusal", "{body}");
    assert_eq!(body["changed_files"], 0, "{body}");

    let (status, _) = send(
        &t.app,
        Method::POST,
        "/code/situ",
        None,
        Some(json!({ "files": ["src/auth.rs"] })),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
#[serial]
async fn situ_route_maps_changed_file_to_symbols_and_covering_tests() {
    let (t, repo, admin) = scanned_app().await;

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/situ",
        Some(&admin),
        Some(json!({ "files": ["src/auth.rs"], "depth": 2, "repo": repo_scope(&repo) })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");

    let changed: Vec<&str> = body["changed_symbols"]
        .as_array()
        .expect("changed_symbols")
        .iter()
        .filter_map(|s| s["symbol"].as_str())
        .collect();
    for expected in ["validate_token", "issue_session", "refresh_session"] {
        assert!(changed.contains(&expected), "{expected} missing: {body}");
    }
    assert!(
        !changed.contains(&"serve"),
        "serve lives in main.rs: {body}"
    );

    let covering: Vec<&str> = body["covering_tests"]
        .as_array()
        .expect("covering_tests")
        .iter()
        .filter_map(|s| s["symbol"].as_str())
        .collect();
    assert!(
        covering.contains(&"validate_token_rejects_empty")
            || covering.contains(&"refresh_session_accepts_valid_user"),
        "a test in tests/auth_flow.rs must cover src/auth.rs: {body}"
    );
    assert_eq!(body["has_obligation"], false, "{body}");
    assert!(
        !body["untested_reach"].as_array().unwrap().is_empty(),
        "serve in main.rs should be in untested_reach: {body}"
    );
}

#[tokio::test]
#[serial]
async fn explicit_unindexed_repo_scope_returns_error_without_shared_fallback() {
    let (t, _repo, admin) = scanned_app().await;
    // Populate a second, unindexed repo directory.
    let unindexed = t.workspace_dir.join("unindexed_repo");
    fs::create_dir_all(&unindexed).expect("mkdir unindexed");
    // Give unindexed_repo its own .git root so resolve_requested_repo does not
    // walk up to workspace_dir.
    std::process::Command::new("git")
        .args(["init"])
        .current_dir(&unindexed)
        .output()
        .expect("git init");

    let scope = repo_scope(&unindexed);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/blast-radius",
        Some(&admin),
        Some(json!({ "name": "validate_token", "depth": 1, "repo": scope })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["status"], "error", "{body}");

    let (status, body) = send(
        &t.app,
        Method::GET,
        &format!("/code/hubs?root={}", unindexed.to_string_lossy()),
        Some(&admin),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert_eq!(body["status"], "error", "{body}");
}

#[tokio::test]
#[serial]
async fn situ_route_uses_git_diff_in_repo_root_when_files_omitted() {
    let t = test_app().await;
    let repo = t.workspace_dir.join("repo");
    write_fixture(&repo);
    let admin = jwt(UserRole::Admin);

    // Initialize git repo and commit fixture BEFORE scanning so the per-repo
    // graph lives at <repo>/.xavier/code_graph.db.
    let run_git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run_git(&["init"]);
    run_git(&["config", "user.email", "test@example.com"]);
    run_git(&["config", "user.name", "Test User"]);
    run_git(&["add", "."]);
    run_git(&["commit", "-m", "initial"]);

    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/scan",
        Some(&admin),
        Some(json!({ "path": repo.to_string_lossy() })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let auth_rs = repo.join("src/auth.rs");
    let mut updated = fs::read_to_string(&auth_rs).expect("read");
    updated.push_str("\n// dirty\n");
    fs::write(&auth_rs, updated).expect("write");

    let scope = repo_scope(&repo);
    let (status, body) = send(
        &t.app,
        Method::POST,
        "/code/situ",
        Some(&admin),
        Some(json!({ "depth": 2, "repo": scope })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "ok", "{body}");
    assert_eq!(body["changed_files"], 1, "{body}");
    let files = body["files"].as_array().expect("files");
    assert!(
        files.iter().any(|f| f.as_str() == Some("src/auth.rs")),
        "expected src/auth.rs in git diff: {body}"
    );
}
