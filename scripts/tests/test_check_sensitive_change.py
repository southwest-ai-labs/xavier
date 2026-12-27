#!/usr/bin/env python3
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPT_PATH = REPO_ROOT / "scripts" / "check-sensitive-change.py"

spec = importlib.util.spec_from_file_location("check_sensitive_change", SCRIPT_PATH)
mod = importlib.util.module_from_spec(spec)
sys.modules["check_sensitive_change"] = mod
spec.loader.exec_module(mod)


class TestSensitivePathMatching(unittest.TestCase):
    def test_sensitive_paths_match(self):
        expected_matches = [
            "src/auth2/mod.rs",
            "src/auth2/nested/token.rs",
            "src/security/egress.rs",
            "src/domain/security/policy.rs",
            "src/clavis/keys.rs",
            "src/secrets/vault.rs",
            "src/crypto/cipher.rs",
            "src/keystore/store.rs",
            "src/mesh/transport/mod.rs",
            "src/node_identity/keys.rs",
            "crates/xavier-crypto/src/lib.rs",
            "crates/xavier-auth-guard/src/lib.rs",
            "Cargo.toml",
            "Cargo.lock",
            "crates/xavier-crypto/Cargo.toml",
            "crates/a/b/Cargo.toml",
            "code-graph/Cargo.toml",
            "code-graph/parsers/rust/Cargo.toml",
            "build.rs",
            "crates/xavier-crypto/build.rs",
            ".cargo/config.toml",
            ".github/workflows/ci.yml",
        ]
        for path in expected_matches:
            with self.subTest(path=path):
                self.assertTrue(mod.is_sensitive_path(path), f"Expected sensitive: {path}")

    def test_non_sensitive_paths_do_not_match(self):
        non_matches = [
            "docs/README.md",
            "README.md",
            "src/memory/access.rs",
            "src/auth20/mod.rs",
            "src/mesh_extra/mod.rs",
            "tests/integration_smoke.rs",
            "crates/xavier-core-logic/src/lib.rs",
            "panel-ui/src/App.tsx",
            ".github/workflows/docs.yml",
            "docs/Cargo.toml",
        ]
        for path in non_matches:
            with self.subTest(path=path):
                self.assertFalse(mod.is_sensitive_path(path), f"Expected non-sensitive: {path}")

    def test_test_path_matching(self):
        self.assertTrue(mod.is_test_path("tests/smoke.rs"))
        self.assertTrue(mod.is_test_path("tests/nested/case.rs"))
        self.assertTrue(mod.is_test_path("crates/xavier-crypto/tests/unit.rs"))
        self.assertTrue(mod.is_test_path("crates/tests/root.rs"))
        self.assertFalse(mod.is_test_path("src/tests/unit.rs"))
        self.assertFalse(mod.is_test_path("docs/tests/readme.md"))

    def test_full_ci_declaration(self):
        self.assertTrue(mod.has_full_ci_declaration(["full-ci"], ""))
        self.assertTrue(mod.has_full_ci_declaration(["bug", "full-ci"], ""))
        self.assertTrue(mod.has_full_ci_declaration([], "NEEDS-LABEL: full-ci"))
        self.assertTrue(mod.has_full_ci_declaration([], "Summary\n- NEEDS-LABEL:   full-ci\n"))
        self.assertTrue(mod.has_full_ci_declaration([], "Please note `NEEDS-LABEL: full-ci`"))
        self.assertFalse(mod.has_full_ci_declaration([], ""))
        self.assertFalse(mod.has_full_ci_declaration(["ci"], "NEEDS-LABEL: full-ci-extra"))
        self.assertFalse(mod.has_full_ci_declaration(["not-full-ci"], "regular description"))


class TestCiWorkflowSync(unittest.TestCase):
    def test_ci_yml_sensitive_filter_matches_helper_script(self):
        """Prevent drift between ci.yml's dorny/paths-filter and check-sensitive-change.py."""
        ci_text = (REPO_ROOT / ".github" / "workflows" / "ci.yml").read_text(encoding="utf-8")
        lines = ci_text.splitlines()
        in_sensitive = False
        extracted: list[str] = []
        base_indent: int | None = None
        for line in lines:
            stripped = line.strip()
            if not in_sensitive:
                if stripped == "sensitive:":
                    in_sensitive = True
                    base_indent = len(line) - len(line.lstrip())
                continue
            if not stripped or stripped.startswith("#"):
                continue
            indent = len(line) - len(line.lstrip())
            if base_indent is not None and indent <= base_indent:
                break
            if stripped.startswith("- "):
                val = stripped[2:].strip().strip("'\"")
                extracted.append(val)
        self.assertEqual(
            tuple(extracted),
            mod.SENSITIVE_PATTERNS,
            "dorny/paths-filter `sensitive:` in .github/workflows/ci.yml must match SENSITIVE_PATTERNS",
        )


class TestGitDiffAndCli(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.repo = Path(self.tmp.name)
        self._git("init", "-b", "main")
        self._git("config", "user.name", "Test")
        self._git("config", "user.email", "test@example.com")
        self._write("docs/guide.md", "hello\n")
        self._write("src/mesh/transport/mod.rs", "pub fn send() {}\n")
        self._write("src/security/egress.rs", "pub fn check() {}\n")
        self._write("tests/old_test.rs", "#[test] fn t() {}\n")
        self._write("crates/xavier-crypto/tests/crypto_test.rs", "#[test] fn c() {}\n")
        self._git("add", ".")
        self._git("commit", "-m", "init")
        self.base = self._git("rev-parse", "HEAD").strip()

    def tearDown(self):
        self.tmp.cleanup()

    def _git(self, *args: str) -> str:
        proc = subprocess.run(
            ["git", *args],
            cwd=self.repo,
            capture_output=True,
            text=True,
            check=True,
        )
        return proc.stdout

    def _write(self, rel: str, content: str) -> None:
        p = self.repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_text(content, encoding="utf-8")

    def _run_cli(self, *args: str, env_extra: dict[str, str] | None = None) -> subprocess.CompletedProcess[str]:
        env = os.environ.copy()
        env.pop("PR_LABELS_JSON", None)
        env.pop("PR_BODY", None)
        if env_extra:
            env.update(env_extra)
        return subprocess.run(
            [sys.executable, str(SCRIPT_PATH), *args],
            cwd=self.repo,
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )

    def test_sensitive_path_triggers_and_enforces_label(self):
        self._git("checkout", "-b", "pr-sensitive")
        self._write("src/mesh/transport/mod.rs", "pub fn send() { /* v2 */ }\n")
        self._write("src/security/egress.rs", "pub fn check() { /* v2 */ }\n")
        self._git("add", ".")
        self._git("commit", "-m", "touch mesh and security")
        head = self._git("rev-parse", "HEAD").strip()

        # Without label or body marker -> fails with matched paths and instructions
        res = self._run_cli("--base", self.base, "--head", head, "--enforce-label")
        self.assertEqual(res.returncode, 1)
        self.assertIn("src/mesh/transport/mod.rs", res.stderr)
        self.assertIn("src/security/egress.rs", res.stderr)
        self.assertIn("NEEDS-LABEL: full-ci", res.stderr)

        # With NEEDS-LABEL: full-ci in PR_BODY -> passes
        res_body = self._run_cli(
            "--base",
            self.base,
            "--head",
            head,
            "--enforce-label",
            env_extra={"PR_BODY": "Touches mesh.\n\nNEEDS-LABEL: full-ci"},
        )
        self.assertEqual(res_body.returncode, 0, res_body.stderr)

        # With full-ci label in PR_LABELS_JSON -> passes
        res_label = self._run_cli(
            "--base",
            self.base,
            "--head",
            head,
            "--enforce-label",
            env_extra={"PR_LABELS_JSON": json.dumps(["full-ci"])},
        )
        self.assertEqual(res_label.returncode, 0, res_label.stderr)

    def test_deleted_test_triggers_sensitive(self):
        self._git("checkout", "-b", "pr-delete-test")
        (self.repo / "tests/old_test.rs").unlink()
        self._git("add", "-A")
        self._git("commit", "-m", "delete test")
        head = self._git("rev-parse", "HEAD").strip()

        gh_out = self.repo / "gh_output.txt"
        res = self._run_cli("--base", self.base, "--head", head, "--github-output", str(gh_out))
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("sensitive=true", gh_out.read_text(encoding="utf-8"))

        res_enforce = self._run_cli("--base", self.base, "--head", head, "--enforce-label")
        self.assertEqual(res_enforce.returncode, 1)
        self.assertIn("tests/old_test.rs", res_enforce.stderr)

    def test_renamed_crate_test_triggers_sensitive(self):
        self._git("checkout", "-b", "pr-rename-test")
        self._git("mv", "crates/xavier-crypto/tests/crypto_test.rs", "crates/xavier-crypto/tests/renamed_test.rs")
        self._git("commit", "-m", "rename crate test")
        head = self._git("rev-parse", "HEAD").strip()

        res = self._run_cli("--base", self.base, "--head", head, "--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertTrue(payload["sensitive"])
        self.assertTrue(
            any("crates/xavier-crypto/tests/crypto_test.rs" in p for p in payload["deleted_or_renamed_tests"])
        )

    def test_modified_test_without_delete_or_rename_is_not_sensitive(self):
        self._git("checkout", "-b", "pr-edit-test")
        self._write("tests/old_test.rs", "#[test] fn t() { assert!(true); }\n")
        self._git("add", ".")
        self._git("commit", "-m", "edit test")
        head = self._git("rev-parse", "HEAD").strip()

        res = self._run_cli("--base", self.base, "--head", head, "--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        payload = json.loads(res.stdout)
        self.assertFalse(payload["sensitive"])

    def test_non_sensitive_doc_change_skips_enforcement(self):
        self._git("checkout", "-b", "pr-docs")
        self._write("docs/guide.md", "updated docs\n")
        self._git("add", ".")
        self._git("commit", "-m", "update docs")
        head = self._git("rev-parse", "HEAD").strip()

        gh_out = self.repo / "gh_output.txt"
        res = self._run_cli("--base", self.base, "--head", head, "--github-output", str(gh_out))
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("sensitive=false", gh_out.read_text(encoding="utf-8"))

        res_enforce = self._run_cli("--base", self.base, "--head", head, "--enforce-label")
        self.assertEqual(res_enforce.returncode, 0, res_enforce.stderr)


if __name__ == "__main__":
    unittest.main()
