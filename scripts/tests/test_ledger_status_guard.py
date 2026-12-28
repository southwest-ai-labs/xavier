#!/usr/bin/env python3
"""Unit tests for scripts/audit/ledger_status_guard.py."""

from __future__ import annotations

import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "audit"))
import ledger_status_guard as guard  # noqa: E402


def _git(repo: Path, *args: str) -> str:
    proc = subprocess.run(
        ["git", *args],
        cwd=repo,
        capture_output=True,
        text=True,
        check=True,
    )
    return proc.stdout.strip()


def _init_repo(tmp: Path) -> Path:
    _git(tmp, "init", "-b", "main")
    _git(tmp, "config", "user.name", "Test User")
    _git(tmp, "config", "user.email", "test@example.com")
    return tmp


def _commit_file(repo: Path, rel_path: str, content: str, message: str) -> str:
    target = repo / rel_path
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(content, encoding="utf-8")
    _git(repo, "add", rel_path)
    _git(repo, "commit", "-m", message)
    return _git(repo, "rev-parse", "HEAD")


def _make_ledger(features: list[dict], metadata: dict | None = None) -> str:
    payload = {
        "protocol": "3.8.0",
        "metadata": metadata or {"project": "Xavier", "total_features": len(features)},
        "features": features,
    }
    return json.dumps(payload, indent=2) + "\n"


class TestLedgerStatusGuard(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory()
        self.repo = _init_repo(Path(self._tmp.name))
        self.base_features = [
            {
                "id": "feat-alpha",
                "status": "beta",
                "description": "Alpha feature",
                "steps": ["step 1"],
                "notes": "Initial notes",
                "tests": ["test_alpha"],
                "panel_tests": [],
            },
            {
                "id": "feat-stable",
                "status": "stable",
                "description": "Stable feature",
                "tests": ["test_stable"],
                "panel_tests": ["panel_stable"],
            },
        ]
        self.base_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(self.base_features),
            "base ledger",
        )

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _run_guard(self, head_ref: str = "HEAD", base_ref: str | None = None, ctx: guard.GuardContext | None = None):
        return guard.evaluate_guard(
            repo_root=self.repo,
            base_ref=self.base_sha if base_ref is None else base_ref,
            head_ref=head_ref,
            ledgers=[".gitcore/features.json"],
            ctx=ctx or guard.GuardContext(event_name="pull_request", actor="alice", pr_author="alice", head_ref="feat/my-pr"),
        )

    def test_unchanged_ledger_passes(self) -> None:
        head_sha = _commit_file(self.repo, "README.md", "# hello\n", "unrelated edit")
        report = self._run_guard(head_ref=head_sha)
        self.assertTrue(report["passed"])
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["modified_ledgers"], [])
        self.assertEqual(report["violations"], [])

    def test_non_status_edits_pass(self) -> None:
        updated = json.loads(json.dumps(self.base_features))
        updated[0]["description"] = "Updated alpha description"
        updated[0]["steps"] = ["step 1", "step 2"]
        updated[0]["notes"] = "Added new integration test link"
        updated[0]["tests"] = ["test_alpha", "test_alpha_extra"]
        updated[0]["panel_tests"] = ["panel_alpha"]
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated, {"project": "Xavier", "total_features": 2, "updated": "2026-12-27"}),
            "edit non-status fields",
        )
        report = self._run_guard(head_ref=head_sha)
        self.assertTrue(report["passed"])
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["modified_ledgers"], [".gitcore/features.json"])
        self.assertEqual(report["violations"], [])

    def test_new_feature_with_non_promoted_statuses_pass(self) -> None:
        updated = json.loads(json.dumps(self.base_features))
        updated.extend(
            [
                {"id": "feat-new-planned", "status": "planned", "description": "Planned"},
                {"id": "feat-new-pending", "status": "pending", "description": "Pending"},
                {"id": "feat-new-draft", "status": "initial_draft", "description": "Draft"},
            ]
        )
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated),
            "add non-promoted features",
        )
        report = self._run_guard(head_ref=head_sha)
        self.assertTrue(report["passed"])
        self.assertEqual(report["exit_code"], 0)
        self.assertEqual(report["violations"], [])

    def test_modified_status_rejected_with_diagnostics(self) -> None:
        updated = json.loads(json.dumps(self.base_features))
        updated[0]["status"] = "stable"
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated),
            "manually promote feat-alpha",
        )
        report = self._run_guard(head_ref=head_sha)
        self.assertFalse(report["passed"])
        self.assertEqual(report["exit_code"], 1)
        self.assertEqual(len(report["violations"]), 1)
        violation = report["violations"][0]
        self.assertEqual(violation["kind"], "modified_status")
        self.assertEqual(violation["ledger"], ".gitcore/features.json")
        self.assertEqual(violation["feature_id"], "feat-alpha")
        self.assertEqual(violation["base_status"], "beta")
        self.assertEqual(violation["head_status"], "stable")

        text = guard.format_report(report)
        self.assertIn(".gitcore/features.json", text)
        self.assertIn("feat-alpha", text)
        self.assertIn("'beta'", text)
        self.assertIn("'stable'", text)
        self.assertIn("Remediation:", text)

    def test_added_promoted_status_rejected(self) -> None:
        for promoted in ("stable", "verified", "done", "complete", "STABLE"):
            with self.subTest(status=promoted):
                updated = json.loads(json.dumps(self.base_features))
                updated.append({"id": f"feat-new-{promoted.lower()}", "status": promoted})
                head_sha = _commit_file(
                    self.repo,
                    ".gitcore/features.json",
                    _make_ledger(updated),
                    f"add feature with {promoted}",
                )
                report = self._run_guard(head_ref=head_sha)
                self.assertFalse(report["passed"])
                self.assertEqual(report["exit_code"], 1)
                self.assertEqual(report["violations"][0]["kind"], "added_promoted_status")
                self.assertEqual(report["violations"][0]["head_status"], promoted)
                _git(self.repo, "reset", "--hard", self.base_sha)

    def test_deleted_feature_entry_rejected(self) -> None:
        updated = [self.base_features[1]]
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated),
            "remove feat-alpha",
        )
        report = self._run_guard(head_ref=head_sha)
        self.assertFalse(report["passed"])
        self.assertEqual(report["exit_code"], 1)
        self.assertEqual(len(report["violations"]), 1)
        self.assertEqual(report["violations"][0]["kind"], "removed_feature")
        self.assertEqual(report["violations"][0]["feature_id"], "feat-alpha")
        self.assertEqual(report["violations"][0]["base_status"], "beta")
        self.assertIsNone(report["violations"][0]["head_status"])

    def test_deleted_ledger_file_rejected(self) -> None:
        _git(self.repo, "rm", ".gitcore/features.json")
        _git(self.repo, "commit", "-m", "delete ledger")
        head_sha = _git(self.repo, "rev-parse", "HEAD")
        report = self._run_guard(head_ref=head_sha)
        self.assertFalse(report["passed"])
        self.assertEqual(report["exit_code"], 1)
        self.assertEqual(len(report["violations"]), 2)
        self.assertTrue(all(v["kind"] == "removed_feature" for v in report["violations"]))

    def test_invalid_json_fails_closed_even_for_promoter(self) -> None:
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            "{ invalid json",
            "corrupt ledger",
        )
        promoter_ctx = guard.GuardContext(
            event_name="pull_request",
            actor="github-actions[bot]",
            pr_author="github-actions[bot]",
            head_ref="ledger/promote-123456",
            head_repo="southwest-ai-labs/xavier",
            repo="southwest-ai-labs/xavier",
        )
        report = self._run_guard(head_ref=head_sha, ctx=promoter_ctx)
        self.assertFalse(report["passed"])
        self.assertEqual(report["exit_code"], 2)
        self.assertIn("invalid JSON", report["error"])

    def test_duplicate_feature_id_fails_closed(self) -> None:
        dup = [
            {"id": "feat-alpha", "status": "beta"},
            {"id": "feat-alpha", "status": "stable"},
        ]
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(dup),
            "duplicate id",
        )
        report = self._run_guard(head_ref=head_sha)
        self.assertFalse(report["passed"])
        self.assertEqual(report["exit_code"], 2)
        self.assertIn("duplicate feature id", report["error"])

    def test_unresolvable_base_commit_fails_closed(self) -> None:
        report = self._run_guard(base_ref="deadbeefdeadbeefdeadbeefdeadbeefdeadbeef")
        self.assertFalse(report["passed"])
        self.assertEqual(report["exit_code"], 2)
        self.assertIn("Unable to resolve base commit", report["error"])

        empty_report = self._run_guard(base_ref="")
        self.assertFalse(empty_report["passed"])
        self.assertEqual(empty_report["exit_code"], 2)
        self.assertIn("Missing base commit reference", empty_report["error"])

    def test_authorized_promoter_pr_and_dispatch_bypass(self) -> None:
        updated = json.loads(json.dumps(self.base_features))
        updated[0]["status"] = "stable"
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated),
            "chore: promote verified ledger features",
        )

        # Case 1: pull_request from github-actions[bot] on ledger/promote-*
        pr_ctx = guard.GuardContext(
            event_name="pull_request",
            actor="maintainer",  # e.g. maintainer re-running CI on the bot PR
            pr_author="github-actions[bot]",
            head_ref="ledger/promote-abc1234",
            head_repo="southwest-ai-labs/xavier",
            repo="southwest-ai-labs/xavier",
        )
        pr_report = self._run_guard(head_ref=head_sha, ctx=pr_ctx)
        self.assertTrue(pr_report["passed"])
        self.assertEqual(pr_report["exit_code"], 0)
        self.assertTrue(pr_report["authorized_bypass"])

        # Case 2: workflow_dispatch triggered by ledger-promote.yml via github-actions[bot]
        dispatch_ctx = guard.GuardContext(
            event_name="workflow_dispatch",
            actor="github-actions[bot]",
            pr_author="",
            head_ref="ledger/promote-abc1234",
            head_repo="",
            repo="southwest-ai-labs/xavier",
        )
        dispatch_report = self._run_guard(head_ref=head_sha, ctx=dispatch_ctx)
        self.assertTrue(dispatch_report["passed"])
        self.assertEqual(dispatch_report["exit_code"], 0)
        self.assertTrue(dispatch_report["authorized_bypass"])

    def test_spoofed_promoter_attempts_rejected(self) -> None:
        updated = json.loads(json.dumps(self.base_features))
        updated[0]["status"] = "stable"
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated),
            "unauthorized promotion",
        )

        cases = [
            (
                "human_on_promote_branch",
                guard.GuardContext(
                    event_name="pull_request",
                    actor="alice",
                    pr_author="alice",
                    head_ref="ledger/promote-fake",
                    head_repo="southwest-ai-labs/xavier",
                    repo="southwest-ai-labs/xavier",
                ),
            ),
            (
                "fork_pr_on_promote_branch",
                guard.GuardContext(
                    event_name="pull_request",
                    actor="github-actions[bot]",
                    pr_author="github-actions[bot]",
                    head_ref="ledger/promote-fake",
                    head_repo="attacker/xavier",
                    repo="southwest-ai-labs/xavier",
                ),
            ),
            (
                "bot_on_regular_branch",
                guard.GuardContext(
                    event_name="pull_request",
                    actor="github-actions[bot]",
                    pr_author="github-actions[bot]",
                    head_ref="feat/manual-bump",
                    head_repo="southwest-ai-labs/xavier",
                    repo="southwest-ai-labs/xavier",
                ),
            ),
            (
                "human_workflow_dispatch_on_promote_branch",
                guard.GuardContext(
                    event_name="workflow_dispatch",
                    actor="alice",
                    pr_author="",
                    head_ref="ledger/promote-fake",
                    repo="southwest-ai-labs/xavier",
                ),
            ),
        ]

        for name, ctx in cases:
            with self.subTest(case=name):
                report = self._run_guard(head_ref=head_sha, ctx=ctx)
                self.assertFalse(report["passed"])
                self.assertEqual(report["exit_code"], 1)

    def test_maintainer_override_label_bypass(self) -> None:
        updated = json.loads(json.dumps(self.base_features))
        updated[0]["status"] = "stable"
        head_sha = _commit_file(
            self.repo,
            ".gitcore/features.json",
            _make_ledger(updated),
            "emergency status correction",
        )
        override_ctx = guard.GuardContext(
            event_name="pull_request",
            actor="maintainer",
            pr_author="maintainer",
            head_ref="fix/emergency-ledger-fix",
            head_repo="southwest-ai-labs/xavier",
            repo="southwest-ai-labs/xavier",
            labels=guard.parse_labels('["bug", "ledger-status-override"]'),
        )
        report = self._run_guard(head_ref=head_sha, ctx=override_ctx)
        self.assertTrue(report["passed"])
        self.assertEqual(report["exit_code"], 0)
        self.assertTrue(report["authorized_bypass"])
        self.assertIn("ledger-status-override", report["authorization_reason"])


if __name__ == "__main__":
    unittest.main()
