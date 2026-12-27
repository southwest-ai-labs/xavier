"""Incident issues are for failures outside pull requests."""

import os
import pathlib
import stat
import subprocess
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "e2e-failure-incident.sh"


class IncidentScope(unittest.TestCase):
    def run_script(self, event):
        with tempfile.TemporaryDirectory() as tmp:
            calls = pathlib.Path(tmp) / "calls"
            fake = pathlib.Path(tmp) / "gh"
            fake.write_text(f'#!/bin/sh\necho "$1 $2" >> "{calls}"\necho "[]"\n')
            fake.chmod(fake.stat().st_mode | stat.S_IXUSR)
            env = {
                "PATH": f"{tmp}:{os.environ['PATH']}",
                "GITHUB_EVENT_NAME": event,
                "CONCLUSION": "failure",
                "HEAD_SHA": "0" * 40,
                "RUN_ID": "1",
                "RUN_URL": "https://example.invalid/1",
                "WORKFLOW_NAME": "CI",
                "ERROR_LOG": "boom",
            }
            result = subprocess.run(
                ["bash", str(SCRIPT)], env=env, capture_output=True, text=True, timeout=30
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            return calls.read_text().splitlines() if calls.exists() else []

    def test_pull_requests_open_no_issue(self):
        for event in ("pull_request", "merge_group"):
            with self.subTest(event=event):
                self.assertEqual(self.run_script(event), [])

    def test_main_still_opens_an_issue(self):
        self.assertIn("issue create", self.run_script("push"))


if __name__ == "__main__":
    unittest.main()
