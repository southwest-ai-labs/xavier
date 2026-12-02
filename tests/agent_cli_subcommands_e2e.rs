//! Binary-level E2E for `xavier agent scan|index|push|pull`.
//! The real `xavier` binary talks HTTP to a local stub that plays the daemon, so the
//! test pins the endpoint, method, auth header and body each subcommand sends, and how
//! it renders the answer. No network leaves loopback and no real home/XDG state is read.

xavier::isolate_test_process!();

use serde_json::Value;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const SECRET: &str = "agent-cli-fixture-secret";

#[derive(Debug, Clone)]
struct Seen {
    request_line: String,
    token: String,
    body: String,
}

/// Serves `replies` in order, one connection each, and records what the CLI sent.
struct Stub {
    url: String,
    seen: Arc<Mutex<Vec<Seen>>>,
    worker: Option<JoinHandle<()>>,
}

impl Stub {
    fn new(replies: Vec<(u16, &'static str)>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let captured = Arc::clone(&seen);
        let worker = std::thread::spawn(move || {
            for (status, body) in replies {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(10)))
                    .unwrap();
                let mut raw = Vec::new();
                let mut byte = [0u8];
                while !raw.ends_with(b"\r\n\r\n") {
                    if socket.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    raw.push(byte[0]);
                }
                let head = String::from_utf8_lossy(&raw).to_string();
                let header = |name: &str| {
                    head.lines().find_map(|line| {
                        let (k, v) = line.split_once(':')?;
                        k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                    })
                };
                let length: usize = header("content-length")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(0);
                let mut body_bytes = vec![0u8; length];
                socket.read_exact(&mut body_bytes).unwrap();
                captured.lock().unwrap().push(Seen {
                    request_line: head.lines().next().unwrap_or_default().to_string(),
                    token: header("x-xavier-token").unwrap_or_default(),
                    body: String::from_utf8_lossy(&body_bytes).to_string(),
                });
                let _ = write!(
                    socket,
                    "HTTP/1.1 {status} Stub\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            url,
            seen,
            worker: Some(worker),
        }
    }

    fn requests(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl Drop for Stub {
    fn drop(&mut self) {
        if let Some(worker) = self.worker.take() {
            if !worker.is_finished() {
                // Unblock a worker still waiting for a connection the test never made.
                let _ = std::net::TcpStream::connect(self.url.trim_start_matches("http://"));
            }
            let _ = worker.join();
        }
    }
}

struct Sandbox(tempfile::TempDir);

impl Sandbox {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn run(&self, url: &str, args: &[&str]) -> Output {
        let root = self.0.path();
        let mut command = Command::new(env!("CARGO_BIN_EXE_xavier"));
        command.env_clear().current_dir(root).stdin(Stdio::null());
        for (key, suffix) in [
            ("HOME", "home"),
            ("XDG_CONFIG_HOME", "config"),
            ("XDG_DATA_HOME", "share"),
            ("XDG_STATE_HOME", "state"),
            ("XDG_CACHE_HOME", "cache"),
            ("XDG_RUNTIME_DIR", "run"),
            ("XAVIER_CONFIG_PATH", "config.json"),
            ("XAVIER_RUNTIME_STATE_PATH", "runtime.json"),
            ("XAVIER_DATA_DIR", "data"),
            ("XAVIER_STATE_DIR", "state"),
            ("XAVIER_LOG_DIR", "logs"),
        ] {
            command.env(key, root.join(suffix));
        }
        command
            .env("XAVIER_URL", url)
            .env("XAVIER_MCP_PORT", "18124")
            .env("XAVIER_TOKEN", SECRET)
            .env("NO_PROXY", "127.0.0.1")
            .args(args)
            .output()
            .unwrap()
    }
}

fn stdout_json(output: &Output) -> Value {
    assert!(
        output.status.success(),
        "exit {:?}; stderr: {}",
        output.status.code(),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not one JSON document ({e}): {}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

#[test]
fn agent_scan_json_filters_openclaw_agents_by_name() {
    let stub = Stub::new(vec![(
        200,
        r#"{"status":"ok","count":2,"agents":[{"agent_id":"alpha-one"},{"agent_id":"beta-two"}]}"#,
    )]);
    let sandbox = Sandbox::new();
    let out = sandbox.run(&stub.url, &["agent", "scan", "--json", "--agent", "ALPHA"]);
    let doc = stdout_json(&out);

    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].request_line,
        "GET /xavier/openclaw/scan HTTP/1.1"
    );
    assert_eq!(
        requests[0].token, SECRET,
        "CLI must send the configured token"
    );

    assert_eq!(doc["count"], 1, "{doc}");
    assert_eq!(doc["agents"].as_array().unwrap().len(), 1);
    assert_eq!(doc["agents"][0]["agent_id"], "alpha-one");
}

#[test]
fn agent_scan_reports_server_error_without_failing_the_process() {
    let stub = Stub::new(vec![(500, "scanner exploded")]);
    let sandbox = Sandbox::new();
    let out = sandbox.run(&stub.url, &["agent", "scan", "--json"]);
    let doc = stdout_json(&out);
    assert_eq!(doc["status"], "error");
    assert_eq!(doc["message"], "scanner exploded");
}

#[test]
fn agent_index_defaults_to_openclaw_and_sums_per_ide_targets() {
    // Default target: OpenClaw only.
    let stub = Stub::new(vec![(200, r#"{"status":"ok","indexed_count":5}"#)]);
    let sandbox = Sandbox::new();
    let doc = stdout_json(&sandbox.run(&stub.url, &["agent", "index", "--json"]));
    let requests = stub.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].request_line,
        "POST /xavier/openclaw/index HTTP/1.1"
    );
    assert_eq!(requests[0].token, SECRET);
    assert_eq!(doc["status"], "ok");
    assert_eq!(doc["indexed_count"], 5, "{doc}");

    // Explicit IDE targets: codex then opencode, counts summed, one detail row each.
    let stub = Stub::new(vec![
        (200, r#"{"status":"ok","indexed_count":3}"#),
        (200, r#"{"status":"ok","indexed_count":4}"#),
    ]);
    let doc = stdout_json(&sandbox.run(
        &stub.url,
        &["agent", "index", "--json", "--codex", "--opencode"],
    ));
    let lines: Vec<String> = stub
        .requests()
        .into_iter()
        .map(|r| r.request_line)
        .collect();
    assert_eq!(
        lines,
        vec![
            "POST /xavier/codex/index HTTP/1.1".to_string(),
            "POST /xavier/opencode/index HTTP/1.1".to_string(),
        ]
    );
    assert_eq!(doc["indexed_count"], 7, "{doc}");
    assert_eq!(doc["details"].as_array().unwrap().len(), 2);
    assert_eq!(doc["details"][1]["target"], "OpenCode");
}

#[test]
fn agent_index_surfaces_a_failing_target_in_details() {
    let stub = Stub::new(vec![(503, "index unavailable")]);
    let sandbox = Sandbox::new();
    let doc = stdout_json(&sandbox.run(&stub.url, &["agent", "index", "--json", "--antigravity"]));
    assert_eq!(
        stub.requests()[0].request_line,
        "POST /xavier/antigravity/index HTTP/1.1"
    );
    assert_eq!(doc["indexed_count"], 0);
    assert_eq!(doc["details"][0]["status"], "error");
    assert_eq!(doc["details"][0]["message"], "index unavailable");
}

#[test]
fn agent_push_and_pull_send_the_matching_sync_mode() {
    let reply = r#"{"status":"ok","message":"done","stats":{"records":2}}"#;
    let stub = Stub::new(vec![(200, reply), (200, reply)]);
    let sandbox = Sandbox::new();

    let push = stdout_json(&sandbox.run(&stub.url, &["agent", "push", "--json"]));
    let pull = stdout_json(&sandbox.run(&stub.url, &["agent", "pull", "--json"]));
    assert_eq!(push["status"], "ok");
    assert_eq!(pull["stats"]["records"], 2);

    let requests = stub.requests();
    assert_eq!(requests.len(), 2);
    for r in &requests {
        assert_eq!(r.request_line, "POST /xavier/agents/sync HTTP/1.1");
        assert_eq!(r.token, SECRET);
    }
    let push_body: Value = serde_json::from_str(&requests[0].body).unwrap();
    let pull_body: Value = serde_json::from_str(&requests[1].body).unwrap();
    assert_eq!(push_body["mode"], "push");
    assert_eq!(pull_body["mode"], "pull");
}

#[test]
fn agent_push_reports_sync_failure_in_json() {
    let stub = Stub::new(vec![(500, "remote refused")]);
    let sandbox = Sandbox::new();
    let doc = stdout_json(&sandbox.run(&stub.url, &["agent", "push", "--json"]));
    assert_eq!(doc["status"], "error");
    assert_eq!(doc["message"], "remote refused");
}
