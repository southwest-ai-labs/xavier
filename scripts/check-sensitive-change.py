#!/usr/bin/env python3
"""Detect sensitive path changes and deleted/renamed tests for CI gating.

Shared source of truth for `.github/workflows/ci.yml` (`changes` job) and
`.github/workflows/fast-gate.yml` (`Shadow Fast Gate`) so sensitive-path and
test-removal rules never drift.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
from pathlib import Path
from typing import Iterable, Sequence

# Canonical sensitive path patterns. Must stay in sync with the `sensitive:`
# filter under `dorny/paths-filter` in `.github/workflows/ci.yml` (enforced by
# `scripts/tests/test_check_sensitive_change.py`).
SENSITIVE_PATTERNS: tuple[str, ...] = (
    "src/auth2/**",
    "src/security/**",
    "src/domain/security/**",
    "src/clavis/**",
    "src/secrets/**",
    "src/crypto/**",
    "src/keystore/**",
    "src/mesh/**",
    "src/node_identity/**",
    "crates/xavier-crypto/**",
    "crates/xavier-auth-guard/**",
    "Cargo.toml",
    "Cargo.lock",
    "crates/**/Cargo.toml",
    "code-graph/**/Cargo.toml",
    "build.rs",
    "**/build.rs",
    ".cargo/**",
    ".github/workflows/ci.yml",
)

TEST_REMOVAL_PATTERNS: tuple[str, ...] = (
    "tests/**",
    "crates/**/tests/**",
)

FULL_CI_LABEL = "full-ci"
NEEDS_LABEL_PATTERN = re.compile(r"(?<![A-Za-z0-9_-])NEEDS-LABEL:\s*full-ci(?![A-Za-z0-9_-])")


def _glob_to_regex(pattern: str) -> re.Pattern[str]:
    """Compile a picomatch/gitignore-style POSIX glob (supporting `**`) to regex."""
    i = 0
    n = len(pattern)
    out: list[str] = ["^"]
    while i < n:
        if pattern[i : i + 3] == "**/":
            # Matches zero or more leading/intermediate directory segments.
            out.append("(?:.+/)?")
            i += 3
        elif pattern[i : i + 2] == "**":
            out.append(".*")
            i += 2
        elif pattern[i] == "*":
            out.append("[^/]*")
            i += 1
        elif pattern[i] == "?":
            out.append("[^/]")
            i += 1
        else:
            out.append(re.escape(pattern[i]))
            i += 1
    out.append("$")
    return re.compile("".join(out))


_SENSITIVE_REGEXES: tuple[re.Pattern[str], ...] = tuple(
    _glob_to_regex(p) for p in SENSITIVE_PATTERNS
)
_TEST_REMOVAL_REGEXES: tuple[re.Pattern[str], ...] = tuple(
    _glob_to_regex(p) for p in TEST_REMOVAL_PATTERNS
)


def normalize_posix_path(path: str) -> str:
    """Normalize a git-relative path to POSIX forward slashes without leading ./."""
    norm = path.replace("\\", "/")
    while norm.startswith("./"):
        norm = norm[2:]
    return norm


def is_sensitive_path(path: str) -> bool:
    norm = normalize_posix_path(path)
    return any(rx.match(norm) for rx in _SENSITIVE_REGEXES)


def is_test_path(path: str) -> bool:
    norm = normalize_posix_path(path)
    return any(rx.match(norm) for rx in _TEST_REMOVAL_REGEXES)


def _parse_name_status_z(raw: str) -> list[tuple[str, str, str | None]]:
    """Parse `git diff --name-status -z` output into (status, path, new_path)."""
    if not raw:
        return []
    parts = raw.split("\0")
    entries: list[tuple[str, str, str | None]] = []
    i = 0
    while i < len(parts):
        status = parts[i]
        if not status:
            break
        code = status[0]
        if code in ("R", "C"):
            if i + 2 >= len(parts):
                break
            entries.append((status, parts[i + 1], parts[i + 2]))
            i += 3
        else:
            if i + 1 >= len(parts):
                break
            entries.append((status, parts[i + 1], None))
            i += 2
    return entries


def _run_git_diff(args: Sequence[str], cwd: str | None = None) -> str:
    proc = subprocess.run(
        ["git", "diff", *args],
        cwd=cwd,
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        raise RuntimeError(
            f"git diff {' '.join(args)} failed (exit {proc.returncode}): {proc.stderr.strip()}"
        )
    return proc.stdout


def analyze_git_diff(
    base: str,
    head: str = "HEAD",
    cwd: str | None = None,
) -> dict[str, list[str]]:
    """Return matched sensitive paths and deleted/renamed test paths for base...head."""
    diff_range = f"{base}...{head}"

    # All touched paths (added, modified, deleted, renamed, copied, type-changed).
    all_raw = _run_git_diff(["--name-status", "-z", "-M", diff_range], cwd=cwd)
    sensitive_paths: set[str] = set()
    for _status, old_path, new_path in _parse_name_status_z(all_raw):
        if is_sensitive_path(old_path):
            sensitive_paths.add(normalize_posix_path(old_path))
        if new_path and is_sensitive_path(new_path):
            sensitive_paths.add(normalize_posix_path(new_path))

    # Deleted or renamed paths specifically (`--diff-filter=DR`).
    dr_raw = _run_git_diff(
        ["--diff-filter=DR", "--name-status", "-z", "-M", diff_range],
        cwd=cwd,
    )
    deleted_or_renamed_tests: set[str] = set()
    for status, old_path, new_path in _parse_name_status_z(dr_raw):
        norm_old = normalize_posix_path(old_path)
        if status.startswith("D"):
            if is_test_path(norm_old):
                deleted_or_renamed_tests.add(norm_old)
        elif status.startswith("R"):
            norm_new = normalize_posix_path(new_path) if new_path else ""
            if is_test_path(norm_old) or (norm_new and is_test_path(norm_new)):
                entry = f"{norm_old} -> {norm_new}" if norm_new else norm_old
                deleted_or_renamed_tests.add(entry)

    return {
        "sensitive_paths": sorted(sensitive_paths),
        "deleted_or_renamed_tests": sorted(deleted_or_renamed_tests),
    }


def has_full_ci_declaration(labels: Iterable[str], pr_body: str) -> bool:
    """Return True if `full-ci` label or `NEEDS-LABEL: full-ci` body marker is present."""
    if any(label == FULL_CI_LABEL for label in labels):
        return True
    if pr_body and NEEDS_LABEL_PATTERN.search(pr_body):
        return True
    return False


def parse_labels_json(raw: str | None) -> list[str]:
    if not raw or not raw.strip():
        return []
    parsed = json.loads(raw)
    if parsed is None:
        return []
    if not isinstance(parsed, list):
        raise ValueError("PR_LABELS_JSON must be a JSON array of label names")
    return [str(item) for item in parsed]


def parse_args(argv: Sequence[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Check whether a PR touches sensitive paths or deletes/renames tests."
    )
    parser.add_argument("--base", required=True, help="Base commit SHA or ref.")
    parser.add_argument("--head", default="HEAD", help="Head commit SHA or ref (default: HEAD).")
    parser.add_argument(
        "--filter-sensitive",
        default="false",
        help="Optional upstream dorny/paths-filter `sensitive` output ('true' or 'false').",
    )
    parser.add_argument(
        "--github-output",
        help="Path to $GITHUB_OUTPUT file to write `sensitive=true|false`.",
    )
    parser.add_argument(
        "--enforce-label",
        action="store_true",
        help="Fail with exit 1 when sensitive and neither `full-ci` label nor `NEEDS-LABEL: full-ci` is present.",
    )
    parser.add_argument(
        "--labels-json",
        default=None,
        help="JSON array of PR label names (defaults to PR_LABELS_JSON env var).",
    )
    parser.add_argument(
        "--pr-body",
        default=None,
        help="PR description body text (defaults to PR_BODY env var).",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        dest="json_output",
        help="Print structured JSON result to stdout.",
    )
    return parser.parse_args(argv)


def main(argv: Sequence[str] | None = None) -> int:
    args = parse_args(argv)
    try:
        analysis = analyze_git_diff(args.base, args.head)
    except RuntimeError as exc:
        print(f"::error::{exc}", file=sys.stderr)
        return 2

    sensitive_paths = analysis["sensitive_paths"]
    deleted_or_renamed_tests = analysis["deleted_or_renamed_tests"]
    upstream_sensitive = args.filter_sensitive.strip().lower() == "true"
    is_sensitive = upstream_sensitive or bool(sensitive_paths) or bool(deleted_or_renamed_tests)

    if args.github_output:
        out_path = Path(args.github_output)
        with out_path.open("a", encoding="utf-8") as fh:
            fh.write(f"sensitive={'true' if is_sensitive else 'false'}\n")

    result = {
        "sensitive": is_sensitive,
        "sensitive_paths": sensitive_paths,
        "deleted_or_renamed_tests": deleted_or_renamed_tests,
    }

    if args.json_output:
        print(json.dumps(result))

    if not args.enforce_label:
        if not args.json_output:
            print(f"sensitive={'true' if is_sensitive else 'false'}")
            if sensitive_paths:
                print("Matched sensitive paths:")
                for p in sensitive_paths:
                    print(f"  - {p}")
            if deleted_or_renamed_tests:
                print("Deleted or renamed test paths:")
                for p in deleted_or_renamed_tests:
                    print(f"  - {p}")
        return 0

    if not is_sensitive:
        if not args.json_output:
            print("No sensitive paths or deleted/renamed tests detected; full-ci declaration not required.")
        return 0

    labels_raw = args.labels_json if args.labels_json is not None else os.environ.get("PR_LABELS_JSON", "[]")
    pr_body = args.pr_body if args.pr_body is not None else os.environ.get("PR_BODY", "")
    try:
        labels = parse_labels_json(labels_raw)
    except ValueError as exc:
        print(f"::error::Invalid PR_LABELS_JSON: {exc}", file=sys.stderr)
        return 2

    if has_full_ci_declaration(labels, pr_body):
        if not args.json_output:
            print("Sensitive change detected and full-ci declaration verified.")
        return 0

    lines = [
        "Sensitive PR requires explicit full-ci declaration.",
    ]
    if sensitive_paths:
        lines.append("Matched sensitive paths:")
        lines.extend(f"  - {p}" for p in sensitive_paths)
    if deleted_or_renamed_tests:
        lines.append("Deleted or renamed test paths:")
        lines.extend(f"  - {p}" for p in deleted_or_renamed_tests)
    lines.append(
        "Required action: apply the `full-ci` label to this PR, or add `NEEDS-LABEL: full-ci` to the PR description body."
    )
    message = "\n".join(lines)
    print(f"::error::{lines[0]} Add the `full-ci` label or include `NEEDS-LABEL: full-ci` in the PR body.")
    print(message, file=sys.stderr)
    return 1


if __name__ == "__main__":
    raise SystemExit(main())
