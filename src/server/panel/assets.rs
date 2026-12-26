use axum::{
    extract::Path as AxumPath,
    http::{header, StatusCode},
    response::{Html, IntoResponse, Response},
};
use std::path::{Path, PathBuf};

const PANEL_BUILD_DIR: &str = "panel-ui/build";

fn is_valid_panel_build_dir(dir: &Path) -> bool {
    dir.join("index.html").is_file() && dir.join("assets").is_dir()
}

fn push_unique(candidates: &mut Vec<PathBuf>, candidate: PathBuf) {
    if !candidates.contains(&candidate) {
        candidates.push(candidate);
    }
}

fn panel_ui_candidates_from(
    env_dir: Option<&str>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();

    if let Some(raw) = env_dir {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            push_unique(&mut candidates, PathBuf::from(trimmed));
        }
    }

    if let Some(dir) = exe_dir {
        push_unique(&mut candidates, dir.join("panel-ui").join("build"));
        push_unique(&mut candidates, dir.join("panel-ui"));
        push_unique(&mut candidates, dir.join("build"));
    }

    if let Some(dir) = cwd {
        push_unique(&mut candidates, dir.join(PANEL_BUILD_DIR));
    }

    candidates
}

fn resolve_panel_ui_root_from(
    env_dir: Option<&str>,
    exe_dir: Option<&Path>,
    cwd: Option<&Path>,
) -> Option<PathBuf> {
    panel_ui_candidates_from(env_dir, exe_dir, cwd)
        .into_iter()
        .find(|candidate| is_valid_panel_build_dir(candidate))
}

/// Return runtime directories searched for the built Panel UI (`index.html` + `assets/`).
pub fn panel_ui_candidates() -> Vec<PathBuf> {
    let env_dir = std::env::var("XAVIER_PANEL_UI_DIR").ok();
    let exe_path = std::env::current_exe().ok();
    let exe_dir = exe_path.as_deref().and_then(Path::parent);
    let cwd = std::env::current_dir().ok();
    panel_ui_candidates_from(env_dir.as_deref(), exe_dir, cwd.as_deref())
}

/// Resolve the directory that contains the built Panel UI (`index.html` + `assets/`).
///
/// Priority (first match containing both `index.html` and `assets/` wins):
/// 1. `XAVIER_PANEL_UI_DIR` env var (when non-empty)
/// 2. `<exe_dir>/panel-ui/build` (portable installer layout)
/// 3. `<exe_dir>/panel-ui` (portable layout with built files at root)
/// 4. `<exe_dir>/build`
/// 5. `<cwd>/panel-ui/build`
///
/// Re-checks dynamically so newly built assets are picked up without restarting Xavier.
pub fn panel_ui_root() -> Option<PathBuf> {
    panel_ui_candidates()
        .into_iter()
        .find(|candidate| is_valid_panel_build_dir(candidate))
}

fn escape_html(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Panel index.
pub async fn panel_index() -> impl IntoResponse {
    if let Some(index_path) = panel_build_path("index.html") {
        if let Ok(contents) = tokio::fs::read_to_string(index_path).await {
            return Html(contents).into_response();
        }
    }

    let candidates = panel_ui_candidates();
    let searched = if candidates.is_empty() {
        "(no runtime search paths available)".to_string()
    } else {
        candidates
            .iter()
            .map(|p| escape_html(&p.display().to_string()))
            .collect::<Vec<_>>()
            .join("\n")
    };

    let html = format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8"/>
  <meta name="viewport" content="width=device-width, initial-scale=1"/>
  <title>Xavier Panel — assets missing</title>
  <style>
    body {{ font-family: ui-sans-serif, system-ui, sans-serif; margin: 0; min-height: 100vh;
      background: #0b1220; color: #e6edf3; display: grid; place-items: center; }}
    main {{ max-width: 40rem; padding: 2rem; border: 1px solid #30363d; border-radius: 12px;
      background: #161b22; }}
    code {{ background: #21262d; padding: 0.15rem 0.4rem; border-radius: 6px; }}
    pre {{ background: #21262d; padding: 1rem; border-radius: 8px; overflow: auto; }}
    h1 {{ margin-top: 0; font-size: 1.35rem; }}
    p {{ line-height: 1.5; color: #c9d1d9; }}
  </style>
</head>
<body>
  <main>
    <h1>Panel frontend assets are missing</h1>
    <p>Expected built <code>index.html</code> and <code>assets/</code> in one of:</p>
    <pre>{searched}</pre>
    <p>Build the UI, then reload this page:</p>
    <pre>cd panel-ui &amp;&amp; pnpm install &amp;&amp; pnpm run build</pre>
    <p>Or point Xavier at an existing build with <code>XAVIER_PANEL_UI_DIR</code>
       / ship <code>panel-ui/build</code> next to the binary.</p>
  </main>
</body>
</html>"#
    );
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        html,
    )
        .into_response()
}

/// Panel asset.
pub async fn panel_asset(AxumPath(path): AxumPath<String>) -> impl IntoResponse {
    // 🛡️ Sentinel: Prevent path traversal vulnerabilities
    if path.contains("..") || path.starts_with('/') || path.starts_with('\\') {
        return (StatusCode::BAD_REQUEST, "Invalid path").into_response();
    }

    let Some(asset_path) = panel_build_path(&format!("assets/{path}")) else {
        return (StatusCode::NOT_FOUND, "Asset not found").into_response();
    };
    match tokio::fs::read(&asset_path).await {
        Ok(bytes) => asset_response(bytes, asset_content_type(&asset_path)),
        Err(_) => (StatusCode::NOT_FOUND, "Asset not found").into_response(),
    }
}

/// Panel build path.
pub fn panel_build_path(relative: &str) -> Option<PathBuf> {
    panel_ui_root().map(|root| root.join(relative))
}

/// Asset content type.
pub fn asset_content_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("js") => "application/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("json") => "application/json; charset=utf-8",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("webp") => "image/webp",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("wasm") => "application/wasm",
        Some("html") => "text/html; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        Some("webmanifest") => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

/// Asset response.
pub fn asset_response(bytes: Vec<u8>, content_type: &'static str) -> Response {
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, content_type)
        .body(axum::body::Body::from(bytes))
        .expect("test assertion")
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::to_bytes;
    use std::sync::Mutex;

    static ENV_LOCK: Mutex<()> = Mutex::new(());

    struct EnvGuard {
        orig_cwd: PathBuf,
        orig_env: Option<String>,
    }

    impl EnvGuard {
        fn enter(new_cwd: &Path, env_dir: Option<&str>) -> Self {
            let orig_cwd = std::env::current_dir().expect("current_dir");
            let orig_env = std::env::var("XAVIER_PANEL_UI_DIR").ok();
            std::env::set_current_dir(new_cwd).expect("set_current_dir");
            match env_dir {
                Some(val) => std::env::set_var("XAVIER_PANEL_UI_DIR", val),
                None => std::env::remove_var("XAVIER_PANEL_UI_DIR"),
            }
            Self { orig_cwd, orig_env }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            let _ = std::env::set_current_dir(&self.orig_cwd);
            match &self.orig_env {
                Some(val) => std::env::set_var("XAVIER_PANEL_UI_DIR", val),
                None => std::env::remove_var("XAVIER_PANEL_UI_DIR"),
            }
        }
    }

    fn write_built_panel(dir: &Path, index_html: &str) {
        std::fs::create_dir_all(dir.join("assets")).expect("create assets dir");
        std::fs::write(dir.join("index.html"), index_html).expect("write index.html");
    }

    #[test]
    fn rejects_unbuilt_panel_ui_checkout_without_assets_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let unbuilt_panel = tmp.path().join("panel-ui");
        std::fs::create_dir_all(&unbuilt_panel).expect("create panel-ui dir");
        std::fs::write(
            unbuilt_panel.join("index.html"),
            r#"<script type="module" src="/src/main.tsx"></script>"#,
        )
        .expect("write raw vite index.html");

        let resolved = resolve_panel_ui_root_from(None, None, Some(tmp.path()));
        assert_eq!(resolved, None);
    }

    #[test]
    fn accepts_portable_exe_panel_ui_only_when_assets_dir_exists() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let portable_dir = tmp.path().join("panel-ui");
        std::fs::create_dir_all(&portable_dir).expect("create portable panel-ui dir");
        std::fs::write(portable_dir.join("index.html"), "<html>unbuilt</html>")
            .expect("write index.html");

        assert_eq!(
            resolve_panel_ui_root_from(None, Some(tmp.path()), None),
            None
        );

        std::fs::create_dir_all(portable_dir.join("assets")).expect("create assets dir");
        assert_eq!(
            resolve_panel_ui_root_from(None, Some(tmp.path()), None),
            Some(portable_dir)
        );
    }

    #[tokio::test]
    async fn panel_index_renders_503_without_cargo_manifest_dir_and_picks_up_new_build() {
        let _lock = ENV_LOCK.lock().expect("env lock");
        let tmp = tempfile::tempdir().expect("tempdir");

        // Unbuilt Vite checkout in cwd must not be served.
        let unbuilt = tmp.path().join("panel-ui");
        std::fs::create_dir_all(&unbuilt).expect("create unbuilt dir");
        std::fs::write(
            unbuilt.join("index.html"),
            r#"<script type="module" src="/src/main.tsx"></script>"#,
        )
        .expect("write raw vite index.html");

        let _guard = EnvGuard::enter(tmp.path(), Some("   "));

        let response = panel_index().await.into_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("read body");
        let html = String::from_utf8_lossy(&body);
        let manifest_build = Path::new(env!("CARGO_MANIFEST_DIR")).join(PANEL_BUILD_DIR);
        assert!(html.contains("Panel frontend assets are missing"));
        assert!(!html.contains(&manifest_build.display().to_string()));
        assert!(html.contains(&tmp.path().join(PANEL_BUILD_DIR).display().to_string()));

        // Building panel-ui/build afterwards is detected dynamically without restart.
        let built = tmp.path().join("panel-ui").join("build");
        write_built_panel(&built, "<!doctype html><title>Built Panel</title>");

        let ok_response = panel_index().await.into_response();
        assert_eq!(ok_response.status(), StatusCode::OK);
        let ok_body = to_bytes(ok_response.into_body(), usize::MAX)
            .await
            .expect("read ok body");
        assert_eq!(
            String::from_utf8_lossy(&ok_body),
            "<!doctype html><title>Built Panel</title>"
        );
    }

    #[test]
    fn honors_xavier_panel_ui_dir_and_ignores_blank_values() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let custom_dir = tmp.path().join("custom-panel");
        write_built_panel(&custom_dir, "<html>custom</html>");

        assert_eq!(
            resolve_panel_ui_root_from(Some("   "), None, Some(tmp.path())),
            None
        );
        assert_eq!(
            resolve_panel_ui_root_from(
                Some(custom_dir.to_str().expect("utf8 path")),
                None,
                Some(tmp.path()),
            ),
            Some(custom_dir)
        );
    }

    #[test]
    fn asset_content_type_maps_expected_mime_types() {
        let cases = [
            ("app.js", "application/javascript; charset=utf-8"),
            ("styles.css", "text/css; charset=utf-8"),
            ("logo.svg", "image/svg+xml"),
            ("data.json", "application/json; charset=utf-8"),
            ("icon.png", "image/png"),
            ("favicon.ico", "image/x-icon"),
            ("hero.webp", "image/webp"),
            ("font.woff2", "font/woff2"),
            ("font.woff", "font/woff"),
            ("engine.wasm", "application/wasm"),
            ("index.html", "text/html; charset=utf-8"),
            ("robots.txt", "text/plain; charset=utf-8"),
            ("site.webmanifest", "application/manifest+json"),
            ("UPPER.PNG", "image/png"),
            ("unknown.bin", "application/octet-stream"),
        ];

        for (file, expected) in cases {
            assert_eq!(
                asset_content_type(Path::new(file)),
                expected,
                "unexpected MIME type for {file}"
            );
        }
    }

    #[tokio::test]
    async fn panel_asset_blocks_path_traversal() {
        for bad in ["../secret.txt", "/etc/passwd", "\\windows\\win.ini"] {
            let response = panel_asset(AxumPath(bad.to_string())).await.into_response();
            assert_eq!(
                response.status(),
                StatusCode::BAD_REQUEST,
                "expected 400 for {bad}"
            );
        }
    }
}
