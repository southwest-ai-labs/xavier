#!/usr/bin/env python3
"""Verify tracked Markdown files have no broken relative links or file:// URIs.

Scans all git-tracked Markdown files outside fenced code blocks and inline code
spans. Exits with status 0 when clean and status 1 when violations are found.
"""

from __future__ import annotations

import re
import subprocess
import sys
from pathlib import Path
from urllib.parse import unquote

PAREN_LINK_RE = re.compile(r'\]\(([^)\s]+)(?:\s+"[^"]*")?\)')
REF_LINK_RE = re.compile(r"^\s*\[([^\]]+)\]:\s*(\S+)")
HREF_RE = re.compile(r'href=["\']([^"\']+)["\']')
FILE_URI_RE = re.compile(r"file://[^\s)\]>\"'`]+")
INLINE_CODE_RE = re.compile(r"`[^`]+`")

EXTERNAL_SCHEMES = (
    "http://",
    "https://",
    "mailto:",
    "tel:",
    "#",
    "data:",
    "javascript:",
)


def repo_root() -> Path:
    out = subprocess.check_output(
        ["git", "rev-parse", "--show-toplevel"], text=True
    ).strip()
    return Path(out)


def tracked_markdown_files(root: Path) -> list[str]:
    out = subprocess.check_output(
        ["git", "ls-files"], cwd=root, text=True
    ).splitlines()
    return sorted(f for f in out if f.lower().endswith(".md"))


def scan_file(root: Path, rel_path: str) -> list[str]:
    errors: list[str] = []
    file_path = root / rel_path
    if not file_path.exists():
        return errors

    lines = file_path.read_text(encoding="utf-8", errors="replace").splitlines()
    in_fence = False
    fence_marker = ""

    for lineno, line in enumerate(lines, 1):
        stripped = line.lstrip()
        if not in_fence:
            if stripped.startswith("```") or stripped.startswith("~~~"):
                in_fence = True
                fence_marker = stripped[:3]
                continue
        else:
            if stripped.startswith(fence_marker):
                in_fence = False
                fence_marker = ""
            continue

        line_no_code = INLINE_CODE_RE.sub("", line)

        # Collect link targets first so file:// links are reported once clearly.
        targets: list[str] = [m.group(1).strip() for m in PAREN_LINK_RE.finditer(line_no_code)]
        ref_match = REF_LINK_RE.match(line_no_code)
        if ref_match:
            targets.append(ref_match.group(2).strip().strip("<>"))
        targets.extend(m.group(1).strip() for m in HREF_RE.finditer(line_no_code))

        reported_file_uris: set[str] = set()
        for target in targets:
            if target.startswith("file://"):
                errors.append(f"{rel_path}:{lineno}: forbidden file:// URI: {target}")
                reported_file_uris.add(target)
                continue
            if target.startswith(EXTERNAL_SCHEMES):
                continue

            path_part = target.split("#", 1)[0].split("?", 1)[0]
            if not path_part:
                continue
            path_part = unquote(path_part)

            # Starlight / Astro site-root links are validated by Astro build.
            if rel_path.startswith("docs/site/src/content/docs/") and path_part.startswith("/"):
                continue

            if path_part.startswith("/"):
                candidate = (root / path_part.lstrip("/")).resolve()
            else:
                candidate = (file_path.parent / path_part).resolve()

            if not candidate.exists():
                errors.append(f"{rel_path}:{lineno}: broken relative link: {target}")

        # Catch bare file:// URIs outside links and outside inline code.
        for match in FILE_URI_RE.finditer(line_no_code):
            uri = match.group(0)
            if uri not in reported_file_uris:
                errors.append(f"{rel_path}:{lineno}: forbidden file:// URI: {uri}")

    return errors


def main() -> int:
    root = repo_root()
    md_files = tracked_markdown_files(root)
    all_errors: list[str] = []

    for rel_path in md_files:
        all_errors.extend(scan_file(root, rel_path))

    if all_errors:
        print(
            f"Markdown link check failed with {len(all_errors)} error(s) "
            f"across {len(md_files)} tracked Markdown files:",
            file=sys.stderr,
        )
        for err in all_errors:
            print(f"  - {err}", file=sys.stderr)
        return 1

    print(
        f"Markdown link check passed: 0 broken relative links and 0 file:// URIs "
        f"across {len(md_files)} tracked Markdown files."
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
