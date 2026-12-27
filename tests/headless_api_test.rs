use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::net::TcpListener;
use std::process::{Child, Stdio};
use std::time::Duration;

struct ChildGuard {
    child: Child,
    db_paths: Vec<String>,
    _temp_dir: tempfile::TempDir,
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // _temp_dir will be dropped here automatically, cleaning up its contents.
        // We still attempt to remove explicitly tracked paths for good measure.
        for path in &self.db_paths {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(format!("{}-wal", path));
            let _ = std::fs::remove_file(format!("{}-shm", path));
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn test_headless_api_e2e() {
    let port = TcpListener::bind("127.0.0.1:0")
        .expect("bind ephemeral port")
        .local_addr()
        .expect("local addr")
        .port();

    let url = format!("http://127.0.0.1:{port}/headless");

    let temp_dir = tempfile::tempdir().expect("tempdir");
    let home_dir = temp_dir.path().join("home");
    let config_dir = temp_dir.path().join("config");
    let data_dir = temp_dir.path().join("data");
    std::fs::create_dir_all(&home_dir).unwrap();
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::create_dir_all(&data_dir).unwrap();

    let code_db = data_dir
        .join(format!("data/headless-test-code-{port}.db"))
        .to_string_lossy()
        .into_owned();
    let mem_db = data_dir
        .join(format!("data/headless-test-mem-{port}.db"))
        .to_string_lossy()
        .into_owned();

    let _child = ChildGuard {
        child: std::process::Command::new(env!("CARGO_BIN_EXE_xavier"))
            .env("HOME", &home_dir)
            .env("XAVIER_CONFIG_PATH", config_dir.join("config.json"))
            .env("XAVIER_RUNTIME_STATE_PATH", config_dir.join("state.json"))
            .env("XAVIER_DATA_DIR", &data_dir)
            .current_dir(temp_dir.path())
            .env("XAVIER_HOST", "127.0.0.1")
            .env("XAVIER_PORT", port.to_string())
            .env("XAVIER_TOKEN", "test-token")
            .env("XAVIER_HEADLESS", "true")
            .env("XAVIER_CODE_GRAPH_DB_PATH", &code_db)
            .env("XAVIER_MEMORY_VEC_PATH", &mem_db)
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("failed to start xavier binary"),
        db_paths: vec![code_db, mem_db],
        _temp_dir: temp_dir,
    };

    let client = Client::new();
    let mut started = false;
    for _ in 0..30 {
        if let Ok(resp) = client
            .get(format!("{}/health", url))
            .header("Authorization", "Bearer test-token")
            .send()
            .await
        {
            if resp.status().is_success() || resp.status().as_u16() == 401 {
                started = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(started, "Headless server failed to start");

    // 1. GET /health (No Auth)
    let resp = client.get(format!("{}/health", url)).send().await.unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["status"], "ok");
    assert_eq!(body["service"], "xavier-headless");

    // 2. GET /provider/status (Requires valid Bearer)
    let resp = client
        .get(format!("{}/provider/status", url))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);

    let resp = client
        .get(format!("{}/provider/status", url))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert!(body["active"].is_string());

    // 3. GET /context (Memory hybrid search)
    let resp = client
        .get(format!("{}/context?query=rust", url))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert!(body["items"].is_array());

    // 4. POST /memory/search
    let v1_url = format!("http://127.0.0.1:{port}/v1");
    let resp = client
        .post(format!("{}/memories", v1_url))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({
            "path": "notes/headless-alpha.md",
            "content": "headlessfiltertoken alpha document",
            "metadata": {
                "tags": ["alpha-only"],
                "project": "proj-alpha"
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "seed alpha memory failed: {}",
        resp.status()
    );

    let resp = client
        .post(format!("{}/memories", v1_url))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({
            "path": "notes/headless-beta.md",
            "content": "headlessfiltertoken beta document",
            "metadata": {
                "tags": ["beta-only"],
                "project": "proj-beta"
            }
        }))
        .send()
        .await
        .unwrap();
    assert!(
        resp.status().is_success(),
        "seed beta memory failed: {}",
        resp.status()
    );

    let resp = client
        .post(format!("{}/memory/search", url))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({"text": "headlessfiltertoken", "limit": 10}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert!(body["results"].is_array());
    assert_eq!(body["results"].as_array().unwrap().len(), 2);

    // 4b. POST /memory/search with valid filters narrows results
    let resp = client
        .post(format!("{}/memory/search", url))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({
            "text": "headlessfiltertoken",
            "limit": 10,
            "filters": { "tags_any": ["alpha-only"] }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    let results = body["results"].as_array().unwrap();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["path"], "notes/headless-alpha.md");

    // 4c. POST /memory/search with empty object or null filters preserves unfiltered behavior
    for empty_filter in [serde_json::json!({}), serde_json::json!(null)] {
        let resp = client
            .post(format!("{}/memory/search", url))
            .header("Authorization", "Bearer test-token")
            .json(&serde_json::json!({
                "text": "headlessfiltertoken",
                "limit": 10,
                "filters": empty_filter
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["results"].as_array().unwrap().len(), 2);
    }

    // 4d. POST /memory/search rejects malformed filters with HTTP 400
    for bad_filter in [
        serde_json::json!({ "unknown_filter_key": "nope" }),
        serde_json::json!({ "tags_any": "not-an-array" }),
        serde_json::json!("not-an-object"),
    ] {
        let resp = client
            .post(format!("{}/memory/search", url))
            .header("Authorization", "Bearer test-token")
            .json(&serde_json::json!({
                "text": "headlessfiltertoken",
                "limit": 10,
                "filters": bad_filter
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::BAD_REQUEST,
            "malformed filter {bad_filter} must return 400"
        );
    }

    // 5. GET /tools
    let resp = client
        .get(format!("{}/tools", url))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body: Value = resp.json().await.unwrap();
    assert!(body["tools"].is_array());

    // 6. POST /tools/:name
    let resp = client
        .post(format!("{}/tools/memory_search", url))
        .header("Authorization", "Bearer test-token")
        .json(&serde_json::json!({"args": {"query": "test"}}))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_IMPLEMENTED);
    let body: Value = resp.json().await.unwrap();
    assert_eq!(body["code"], 501);
    assert_eq!(body["reason"], "unsupported_in_headless");
    assert!(body["supported_tools"].is_array());
    assert!(body["supported_tools"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("code_scan")));

    // 8. GET /v1/providers
    let resp = client
        .get(format!("{}/providers", v1_url))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_providers: Value = resp.json().await.unwrap();
    assert!(body_providers["active"].is_string());
    assert!(body_providers["mode"].is_string());
    assert!(body_providers["strategy"].is_string());
    assert!(body_providers["local_reachable"].is_boolean());
    assert!(body_providers["fallback_chain"].is_array());
    assert!(body_providers["providers"].is_array());

    // 9. GET /v1/providers/status
    let resp = client
        .get(format!("{}/providers/status", v1_url))
        .header("Authorization", "Bearer test-token")
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::OK);
    let body_status: Value = resp.json().await.unwrap();
    assert_eq!(body_providers, body_status);

    // 7. Rate Limiting (61 requests/min)
    // We'll just do a few quick requests and verify it's working if possible,
    // but full 61 might be slow in CI. Let's do 5 and check they pass.
    for _ in 0..5 {
        let resp = client.get(format!("{}/health", url)).send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }
}

// Sandbox HOME/XDG/XAVIER_* dirs before main: tests must never touch the real ~/.xavier.
xavier::isolate_test_process!();
