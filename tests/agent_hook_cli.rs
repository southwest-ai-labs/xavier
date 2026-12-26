//! `xavier hook` as an agent CLI runs it: real binary, JSON on stdin.

use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};

xavier::isolate_test_process!();

const SECRET: &str = "hook-fixture-secret";

fn run_hook(url: &str, stdin: &str, token: Option<&str>) -> Output {
    let root = tempfile::tempdir().unwrap();
    let repo = root.path().join("alpha");
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let mut command = Command::new(env!("CARGO_BIN_EXE_xavier"));
    command
        .env_clear()
        .current_dir(&repo)
        .env("HOME", root.path())
        .env("XAVIER_CONFIG_PATH", root.path().join("config.json"))
        .env("XAVIER_STATE_DIR", root.path().join("state"))
        .env("XAVIER_DATA_DIR", root.path().join("data"))
        .env("XAVIER_URL", url)
        .env("NO_PROXY", "127.0.0.1")
        .args(["hook", "session-start", "--client", "claude"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(token) = token {
        command.env("XAVIER_TOKEN", token);
    }
    let mut child = command.spawn().unwrap();
    // The hook may exit without reading its input.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    child.wait_with_output().unwrap()
}

/// One-request HTTP server; returns its URL and the request it received.
fn serve(status: &str, body: Value) -> (String, std::thread::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let body = body.to_string();
    let reply = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        while !String::from_utf8_lossy(&request).contains("\"limit\"") {
            match stream.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => request.extend_from_slice(&chunk[..n]),
            }
        }
        stream.write_all(reply.as_bytes()).unwrap();
        String::from_utf8_lossy(&request).into_owned()
    });
    (url, handle)
}

fn assert_silent(output: &Output) {
    assert_eq!(output.status.code(), Some(0));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.is_empty(), "{stdout}");
    assert!(!String::from_utf8_lossy(&output.stderr).contains(SECRET));
}

#[test]
fn session_start_prints_only_the_context_envelope() {
    let (url, server) = serve(
        "200 OK",
        json!({"results": [{
            "id": "m1", "path": "projects/alpha/decisions/one",
            "content": "use the shared parser",
            "metadata": {"updated_at": "2026-01-02T00:00:00Z"}
        }]}),
    );
    let output = run_hook(&url, r#"{"source":"startup"}"#, Some(SECRET));
    let request = server.join().unwrap();
    assert!(request.starts_with("POST /memory/search "), "{request}");
    assert!(request
        .to_lowercase()
        .contains(&format!("x-xavier-token: {SECRET}")));

    assert_eq!(output.status.code(), Some(0));
    let reply: Value = serde_json::from_slice(&output.stdout).expect("stdout is one JSON value");
    let hook = &reply["hookSpecificOutput"];
    assert_eq!(hook["hookEventName"], "SessionStart");
    let context = hook["additionalContext"].as_str().unwrap();
    assert!(context.contains("> use the shared parser"), "{context}");
}

#[test]
fn failures_never_reach_the_agent() {
    assert_silent(&run_hook("http://127.0.0.1:1", "{}", Some(SECRET)));
    assert_silent(&run_hook("http://127.0.0.1:1", "not json", Some(SECRET)));
    assert_silent(&run_hook("http://127.0.0.1:1", "{}", None));

    let (url, server) = serve("401 Unauthorized", json!({"message": "Unauthorized"}));
    assert_silent(&run_hook(&url, "{}", Some(SECRET)));
    server.join().unwrap();
}

#[test]
fn resumed_session_gets_no_second_copy() {
    // Port 1 refuses: a request would leave a line on stderr.
    let output = run_hook("http://127.0.0.1:1", r#"{"source":"resume"}"#, Some(SECRET));
    assert_silent(&output);
    assert!(output.stderr.is_empty());
}
