//! feat-skill-projector, feat-skill-drift-audit, feat-skill-usage-telemetry,
//! feat-skill-store-config: the real `xavier skills ...` binary over a tempdir HOME,
//! XDG and XAVIER_DATA_DIR. Nothing here touches the real skill store or data dir.

xavier::isolate_test_process!();

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Sandbox {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: PathBuf,
    view: PathBuf,
    manifest: PathBuf,
}

fn write_skill(store: &Path, name: &str, description: &str) {
    let dir = store.join(name);
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        dir.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: \"{description}\"\n---\n\nbody of {name}\n"),
    )
    .unwrap();
}

fn manifest_text(store: &Path, view: &Path, names: &[&str]) -> String {
    let mut text = format!(
        "version = 1\n[sources]\ncanonical = \"{}\"\n\
         [[targets]]\nid = \"view\"\ntools = [\"claude\"]\nroot = \"{}\"\nmode = \"symlink\"\n",
        store.display(),
        view.display()
    );
    for name in names {
        text.push_str(&format!(
            "[[placements]]\nsource = \"canonical\"\npath = \"{name}\"\nname = \"{name}\"\ntargets = [\"view\"]\n"
        ));
    }
    text
}

impl Sandbox {
    fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("xavier-skills-cli-")
            .tempdir()
            .unwrap();
        let root = temp.path().to_path_buf();
        let store = root.join("store");
        let view = root.join("view");
        for dir in [
            root.join("home"),
            root.join("data"),
            root.join("config"),
            root.join("state"),
            root.join("cache"),
            store.clone(),
            view.clone(),
        ] {
            fs::create_dir_all(dir).unwrap();
        }
        fs::write(root.join("config/xavier.toml"), "{}").unwrap();
        write_skill(&store, "alpha", "Alpha skill for the CLI e2e");
        write_skill(&store, "beta", "Beta skill for the CLI e2e");
        let manifest = root.join("manifest.toml");
        fs::write(&manifest, manifest_text(&store, &view, &["alpha", "beta"])).unwrap();
        Self {
            _temp: temp,
            root,
            store,
            view,
            manifest,
        }
    }

    fn cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_xavier"));
        cmd.env_clear()
            .current_dir(&self.root)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.root.join("home"))
            .env("XDG_CONFIG_HOME", self.root.join("config"))
            .env("XDG_STATE_HOME", self.root.join("state"))
            .env("XDG_CACHE_HOME", self.root.join("cache"))
            .env("XAVIER_CONFIG_PATH", self.root.join("config/xavier.toml"))
            .env("XAVIER_RUNTIME_STATE_PATH", self.root.join("state"))
            .env("XAVIER_DATA_DIR", self.root.join("data"))
            .env("XAVIER_SKILL_STORE", &self.store);
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.cmd().args(args).output().expect("spawn xavier")
    }

    fn manifest_arg(&self) -> String {
        self.manifest.to_string_lossy().into_owned()
    }

    /// Runs `skills plan`, saves stdout as the plan file, and returns its path.
    fn save_plan(&self) -> PathBuf {
        let out = self.run(&["skills", "plan", "--manifest", &self.manifest_arg()]);
        assert!(
            out.status.success(),
            "plan failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let plan = self.root.join("plan.json");
        fs::write(&plan, &out.stdout).unwrap();
        plan
    }
}

fn json(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|e| {
        panic!(
            "stdout is not JSON ({e}): {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    })
}

fn view_names(view: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(view)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn skills_plan_is_read_only_and_lists_every_placement() {
    let sb = Sandbox::new();
    let out = sb.run(&["skills", "plan", "--manifest", &sb.manifest_arg()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let plan = json(&out).to_string();
    assert!(plan.contains("alpha") && plan.contains("beta"), "{plan}");
    assert!(
        view_names(&sb.view).is_empty(),
        "plan must not write the target root"
    );
}

#[test]
fn skills_apply_without_flag_is_dry_run() {
    let sb = Sandbox::new();
    let plan = sb.save_plan();
    let out = sb.run(&[
        "skills",
        "apply",
        "--manifest",
        &sb.manifest_arg(),
        "--plan",
        &plan.to_string_lossy(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json(&out);
    assert_eq!(report["dry_run"], true, "{report}");
    assert!(
        view_names(&sb.view).is_empty(),
        "dry-run apply wrote to disk"
    );
}

#[test]
fn skills_apply_links_skills_and_rollback_restores_then_is_idempotent() {
    let sb = Sandbox::new();
    let plan = sb.save_plan();
    let plan_arg = plan.to_string_lossy().into_owned();

    let out = sb.run(&[
        "skills",
        "apply",
        "--manifest",
        &sb.manifest_arg(),
        "--plan",
        &plan_arg,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let applied = json(&out);
    assert_eq!(applied["dry_run"], false, "{applied}");
    let tx_id = applied["tx_id"].as_str().expect("tx_id").to_string();
    assert_eq!(view_names(&sb.view), vec!["alpha", "beta"]);
    for name in ["alpha", "beta"] {
        let link = sb.view.join(name);
        let target = fs::read_link(&link).expect("placement is a symlink");
        assert_eq!(
            target.canonicalize().unwrap(),
            sb.store.join(name).canonicalize().unwrap(),
            "{name} must point into the canonical store"
        );
    }

    let out = sb.run(&[
        "skills",
        "rollback",
        "--manifest",
        &sb.manifest_arg(),
        "--tx-id",
        &tx_id,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        view_names(&sb.view).is_empty(),
        "rollback must remove the links it created"
    );
    assert!(
        sb.store.join("alpha/SKILL.md").exists(),
        "rollback must not touch the store"
    );

    // A second rollback of the same transaction changes nothing and reports so.
    let out = sb.run(&[
        "skills",
        "rollback",
        "--manifest",
        &sb.manifest_arg(),
        "--tx-id",
        &tx_id,
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let again = json(&out).to_string();
    assert!(again.contains("already_rolled_back"), "{again}");
}

#[test]
fn skills_apply_leaves_unmanaged_file_collisions_untouched() {
    let sb = Sandbox::new();
    fs::write(sb.view.join("alpha"), "user owned data").unwrap();
    let plan = sb.save_plan();
    let out = sb.run(&[
        "skills",
        "apply",
        "--manifest",
        &sb.manifest_arg(),
        "--plan",
        &plan.to_string_lossy(),
        "--apply",
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json(&out).to_string();
    assert!(
        report.contains("conflict"),
        "collision must be reported: {report}"
    );
    assert_eq!(
        fs::read_to_string(sb.view.join("alpha")).unwrap(),
        "user owned data",
        "an unmanaged file must never be overwritten"
    );
}

#[test]
fn skills_plan_rejects_malformed_manifest() {
    let sb = Sandbox::new();
    fs::write(
        &sb.manifest,
        manifest_text(&sb.store, &sb.view, &["alpha"]).replace("\"claude\"", "\"not-a-tool\""),
    )
    .unwrap();
    let out = sb.run(&["skills", "plan", "--manifest", &sb.manifest_arg()]);
    assert!(
        !out.status.success(),
        "a manifest with an unknown tool must fail"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("invalid manifest"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn skills_plan_fails_on_missing_manifest() {
    let sb = Sandbox::new();
    let missing = sb.root.join("does-not-exist.toml");
    let out = sb.run(&["skills", "plan", "--manifest", &missing.to_string_lossy()]);
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("cannot read manifest"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn skills_gc_is_dry_run_by_default() {
    let sb = Sandbox::new();
    let worktree = sb.root.join("worktree");
    fs::create_dir_all(&worktree).unwrap();
    let out = sb.run(&[
        "skills",
        "gc",
        "--manifest",
        &sb.manifest_arg(),
        "--worktree",
        &worktree.to_string_lossy(),
    ]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(json(&out)["dry_run"], true);
}

#[test]
fn skills_usage_reports_an_empty_summary_on_a_fresh_data_dir() {
    let sb = Sandbox::new();
    let out = sb.run(&["skills", "usage"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let summary = json(&out);
    assert_eq!(summary["skills"], serde_json::json!([]), "{summary}");
}

#[test]
fn skills_audit_reports_clean_packages_and_flags_broken_references() {
    let sb = Sandbox::new();
    let out = sb.run(&["skills", "audit", "--manifest", &sb.manifest_arg()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let clean = json(&out);
    assert_eq!(clean["packages_audited"], 2, "{clean}");
    assert_eq!(clean["findings"], serde_json::json!([]), "{clean}");

    // Negative: a SKILL.md linking a file that does not exist is reported, not ignored.
    let broken = sb.store.join("broken-skill");
    fs::create_dir_all(&broken).unwrap();
    fs::write(
        broken.join("SKILL.md"),
        "---\nname: broken-skill\ndescription: \"Broken link fixture\"\n---\n\nRead [the guide](references/missing.md) first.\n",
    )
    .unwrap();
    fs::write(
        &sb.manifest,
        manifest_text(&sb.store, &sb.view, &["alpha", "beta", "broken-skill"]),
    )
    .unwrap();
    let out = sb.run(&["skills", "audit", "--manifest", &sb.manifest_arg()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report = json(&out);
    let findings = report["findings"].as_array().expect("findings");
    assert!(
        findings.iter().any(|f| f["package"] == "broken-skill"),
        "broken reference must be reported: {report}"
    );

    let out = sb.run(&[
        "skills",
        "audit",
        "--manifest",
        "/nonexistent/manifest.toml",
    ]);
    assert!(
        !out.status.success(),
        "a missing manifest must fail the audit"
    );
}
