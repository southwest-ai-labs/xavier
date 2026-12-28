#!/usr/bin/env python3
"""Unit tests for scripts/check-pr-size.py."""

import importlib.util, json, os, subprocess, sys, tempfile, unittest

SCRIPT_PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "check-pr-size.py")
SPEC = importlib.util.spec_from_file_location("check_pr_size", SCRIPT_PATH)
MOD = importlib.util.module_from_spec(SPEC)
sys.modules["check_pr_size"] = MOD
SPEC.loader.exec_module(MOD)


class TestCheckPrSizeUnit(unittest.TestCase):
    def test_is_lockfile_path(self):
        for p in ("Cargo.lock", "gestalt_swarm/Cargo.lock", "client/package-lock.json", "panel-ui/pnpm-lock.yaml", "a/yarn.lock"):
            self.assertTrue(MOD.is_lockfile_path(p))
        for p in ("Cargo.toml", "src/lockfile.rs"):
            self.assertFalse(MOD.is_lockfile_path(p))

    def test_is_exempt_branch(self):
        repo = "southwest-ai-labs/xavier"
        for ref in ("integration/v1.0", "integration/v1.0/sub", "sprint/wave-4", "sprint/w4/sub", "ledger/promote-0cc152"):
            self.assertTrue(MOD.is_exempt_branch(ref, repo, repo), msg=ref)
            self.assertTrue(MOD.is_exempt_branch(ref, "Southwest-AI-Labs/Xavier", repo), msg=ref)
            # Forks must never be able to spoof exempt branch names.
            self.assertFalse(MOD.is_exempt_branch(ref, "fork-owner/xavier", repo), msg=ref)
            self.assertFalse(MOD.is_exempt_branch(ref, "", repo), msg=ref)
            self.assertFalse(MOD.is_exempt_branch(ref, repo, ""), msg=ref)
        for ref in ("main", "feat/integration/v1", "integration/", "integration-v1", "sprint/", "ledger/promote", "ledger/promote-"):
            self.assertFalse(MOD.is_exempt_branch(ref, repo, repo), msg=ref)

    def test_parse_labels_json(self):
        self.assertEqual(MOD.parse_labels_json(""), set())
        self.assertEqual(MOD.parse_labels_json("null"), set())
        self.assertEqual(MOD.parse_labels_json('["bug", "Size-Exempt"]'), {"bug", "size-exempt"})
        self.assertEqual(MOD.parse_labels_json('[{"name": "size-exempt"}, {"name": "ci"}]'), {"size-exempt", "ci"})
        with self.assertRaises(ValueError):
            MOD.parse_labels_json("{bad json")

    def test_parse_numstat_z_handles_lockfiles_binary_and_renames(self):
        raw = (
            "320\t0\tsrc/app.rs\0"
            "900\t50\tCargo.lock\0"
            "600\t10\tweb/pnpm-lock.yaml\0"
            "-\t-\tassets/logo.png\0"
            "5\t3\t\0src/old name.rs\0src/new name.rs\0"
            "200\t0\t\0src/secret.rs\0Cargo.lock\0"
        )
        stats = MOD.parse_numstat_z(raw)
        self.assertEqual(stats.non_lockfile_lines, 528)
        self.assertEqual(stats.non_lockfile_files, 4)
        self.assertEqual(stats.binary_files, 1)
        self.assertEqual(stats.lockfile_files, 2)
        self.assertEqual(stats.lockfile_lines, 1560)

    def test_parse_numstat_z_skips_pure_deletions(self):
        raw = (
            "0\t800\tsrc/dead_module.rs\0"
            "0\t120\tsrc/cleanup.rs\0"
            "10\t5\tsrc/lib.rs\0"
            "0\t400\tCargo.lock\0"
        )
        stats = MOD.parse_numstat_z(raw)
        self.assertEqual(stats.non_lockfile_lines, 15)
        self.assertEqual(stats.pure_deletion_files, 2)
        self.assertEqual(stats.pure_deletion_lines, 920)
        self.assertEqual(stats.lockfile_files, 1)
        self.assertEqual(stats.lockfile_lines, 400)
        self.assertEqual(stats.file_deltas, [("src/lib.rs", 15)])


class TestCheckPrSizeCLI(unittest.TestCase):
    def setUp(self):
        self.tmpdir = tempfile.TemporaryDirectory()
        self.repo = self.tmpdir.name
        self._git("init", "-b", "main")
        self._git("config", "user.name", "Test User")
        self._git("config", "user.email", "test@example.com")
        self._write("README.md", "initial\n")
        self._git("add", "README.md")
        self._git("commit", "-m", "initial")
        self.base_sha = self._git("rev-parse", "HEAD").strip()

    def tearDown(self):
        self.tmpdir.cleanup()

    def _git(self, *args: str) -> str:
        return subprocess.run(["git", *args], cwd=self.repo, check=True, capture_output=True, text=True).stdout

    def _write(self, rel_path: str, content: str | bytes) -> None:
        full = os.path.join(self.repo, rel_path)
        os.makedirs(os.path.dirname(full), exist_ok=True)
        mode = "wb" if isinstance(content, bytes) else "w"
        with open(full, mode) as fh:
            fh.write(content)

    def _run_gate(
        self,
        base: str,
        head: str,
        labels: list[str] | None = None,
        head_ref: str = "",
        head_repo: str = "",
        repo: str = "",
    ):
        env = {
            **os.environ,
            "BASE_SHA": base,
            "HEAD_SHA": head,
            "PR_LABELS_JSON": json.dumps(labels or []),
            "PR_HEAD_REF": head_ref,
            "PR_HEAD_REPO": head_repo,
            "PR_REPO": repo,
        }
        return subprocess.run([sys.executable, SCRIPT_PATH], cwd=self.repo, env=env, capture_output=True, text=True)

    def test_standard_pr_with_large_lockfiles_and_binary_passes(self):
        self._git("checkout", "-b", "feat/small")
        self._write("src/main.rs", "".join(f"line {i}\n" for i in range(320)))
        self._write("Cargo.lock", "".join(f"lock {i}\n" for i in range(900)))
        self._write("client/package-lock.json", "".join(f"pkg {i}\n" for i in range(600)))
        self._write("ui/pnpm-lock.yaml", "".join(f"pnpm {i}\n" for i in range(600)))
        self._write("docs/yarn.lock", "".join(f"yarn {i}\n" for i in range(600)))
        self._write("assets/icon.bin", b"\x00\x01\x02\x03\xff\xfe")
        self._git("add", ".")
        self._git("commit", "-m", "small code + big lockfiles + binary")
        res = self._run_gate(self.base_sha, self._git("rev-parse", "HEAD").strip())
        self.assertEqual(res.returncode, 0, msg=res.stderr)
        self.assertIn("320 non-lockfile changed line(s)", res.stdout)
        self.assertIn("1 binary file(s)", res.stdout)
        self.assertIn("excluded 2700 lockfile line(s) across 4 lockfile(s)", res.stdout)

    def test_exact_500_lines_passes_and_501_fails_without_label(self):
        self._git("checkout", "-b", "feat/boundary")
        self._write("src/boundary.rs", "".join(f"line {i}\n" for i in range(500)))
        self._git("add", ".")
        self._git("commit", "-m", "exact 500")
        self.assertEqual(self._run_gate(self.base_sha, self._git("rev-parse", "HEAD").strip()).returncode, 0)

        self._write("src/boundary.rs", "".join(f"line {i}\n" for i in range(501)))
        self._git("add", ".")
        self._git("commit", "-m", "501 lines")
        res_501 = self._run_gate(self.base_sha, self._git("rev-parse", "HEAD").strip())
        self.assertEqual(res_501.returncode, 1)
        self.assertIn("501 non-lockfile lines", res_501.stderr)
        self.assertIn("size-exempt", res_501.stderr)

    def test_size_exempt_label_allows_oversized_pr_and_removing_fails(self):
        self._git("checkout", "-b", "feat/large-migration")
        self._write("migrations/001.sql", "".join(f"SELECT {i};\n" for i in range(750)))
        self._git("add", ".")
        self._git("commit", "-m", "large migration")
        head_sha = self._git("rev-parse", "HEAD").strip()

        res_exempt = self._run_gate(self.base_sha, head_sha, labels=["size-exempt"])
        self.assertEqual(res_exempt.returncode, 0, msg=res_exempt.stderr)
        self.assertIn("::notice title=PR Size Gate (Exempt)::", res_exempt.stdout)
        self.assertIn("750 non-lockfile lines", res_exempt.stdout)

        res_unlabeled = self._run_gate(self.base_sha, head_sha, labels=["enhancement"])
        self.assertEqual(res_unlabeled.returncode, 1)
        self.assertIn("::error title=PR Size Gate Failed::", res_unlabeled.stderr)
        self.assertIn("migrations/001.sql: 750 line(s)", res_unlabeled.stderr)

    def test_three_dot_diff_ignores_unrelated_base_commits(self):
        self._git("checkout", "-b", "feat/small-on-old-base")
        self._write("src/feature.rs", "".join(f"line {i}\n" for i in range(10)))
        self._git("add", ".")
        self._git("commit", "-m", "small pr")
        head_sha = self._git("rev-parse", "HEAD").strip()

        self._git("checkout", "main")
        self._write("src/other.rs", "".join(f"main {i}\n" for i in range(800)))
        self._git("add", ".")
        self._git("commit", "-m", "large unrelated commit on main")
        res = self._run_gate(self._git("rev-parse", "HEAD").strip(), head_sha)
        self.assertEqual(res.returncode, 0, msg=res.stderr)
        self.assertIn("10 non-lockfile changed line(s)", res.stdout)

    def test_pure_deletions_do_not_count_toward_limit(self):
        self._write("src/dead.rs", "".join(f"dead {i}\n" for i in range(700)))
        self._write("src/partial.rs", "".join(f"keep {i}\n" for i in range(250)))
        self._git("add", ".")
        self._git("commit", "-m", "add files to delete")
        base_sha = self._git("rev-parse", "HEAD").strip()

        self._git("checkout", "-b", "chore/remove-dead-code")
        os.remove(os.path.join(self.repo, "src/dead.rs"))
        self._write("src/partial.rs", "".join(f"keep {i}\n" for i in range(50)))
        self._write("src/lib.rs", "".join(f"new {i}\n" for i in range(10)))
        self._git("add", "-A")
        self._git("commit", "-m", "remove dead code")
        head_sha = self._git("rev-parse", "HEAD").strip()

        res = self._run_gate(base_sha, head_sha)
        self.assertEqual(res.returncode, 0, msg=res.stderr)
        self.assertIn("10 non-lockfile changed line(s)", res.stdout)
        self.assertIn("skipped 900 pure-deletion line(s) across 2 file(s)", res.stdout)

    def test_trusted_same_repo_branches_skip_gate_and_forks_do_not(self):
        self._git("checkout", "-b", "integration/v1.2")
        self._write("src/big_release.rs", "".join(f"line {i}\n" for i in range(750)))
        self._git("add", ".")
        self._git("commit", "-m", "consolidated milestone release")
        head_sha = self._git("rev-parse", "HEAD").strip()

        repo = "southwest-ai-labs/xavier"
        for branch in ("integration/v1.2", "sprint/wave-5", "ledger/promote-deadbeef"):
            res = self._run_gate(self.base_sha, head_sha, head_ref=branch, head_repo=repo, repo=repo)
            self.assertEqual(res.returncode, 0, msg=f"{branch}: {res.stderr}")
            self.assertIn("::notice title=PR Size Gate (Skipped)::", res.stdout)

        res_fork = self._run_gate(self.base_sha, head_sha, head_ref="integration/v1.2", head_repo="fork-user/xavier", repo=repo)
        self.assertEqual(res_fork.returncode, 1)
        self.assertIn("::error title=PR Size Gate Failed::", res_fork.stderr)

        res_empty_repo = self._run_gate(self.base_sha, head_sha, head_ref="integration/v1.2", head_repo="", repo=repo)
        self.assertEqual(res_empty_repo.returncode, 1)

    def test_invalid_commit_returns_error(self):
        res = self._run_gate("nonexistent-sha", self.base_sha)
        self.assertEqual(res.returncode, 2)
        self.assertIn("Unable to resolve git commit", res.stderr)


if __name__ == "__main__":
    unittest.main()
