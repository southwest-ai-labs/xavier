#!/usr/bin/env python3
"""Verify that every Rust source file under src/ and code-graph/src/ is reachable.

Traverses Rust `mod` declarations (including inline `mod name { ... }` blocks and
`#[path = "..."]` / `#[cfg_attr(..., path = "...")]` attributes) starting from all
compiled crate roots in `xavier` and `code-graph`.

Exits with status 0 if every `.rs` file under the monitored source directories is
reachable from at least one crate root, or status 1 with a sorted list of
unreachable files otherwise.
"""

from __future__ import annotations

import argparse
import re
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Iterable, List, Optional, Sequence, Set, Tuple

DEFAULT_SOURCE_DIRS: Tuple[str, ...] = (
    "src",
    "code-graph/src",
)

DEFAULT_CRATE_ROOTS: Tuple[str, ...] = (
    "src/lib.rs",
    "src/main.rs",
    "src/main_tui.rs",
    "src/bin/backfill_embeddings.rs",
    "code-graph/src/lib.rs",
    "code-graph/src/main.rs",
)


@dataclass(frozen=True)
class Token:
    kind: str  # 'IDENT', 'PUNCT', 'STRING', 'OTHER'
    value: str


_MOD_KEYWORD_RE = re.compile(r"\bmod\b")

_TOKEN_RE = re.compile(
    r"""
    (?P<WS>\s+)
  | (?P<LINE_COMMENT>//[^\n]*)
  | (?P<BLOCK_START>/\*)
  | (?P<RAW_STR>[bc]?r(?P<hashes>\#*)"(?P<raw_body>[\s\S]*?)"(?P=hashes))
  | (?P<STR>[bc]?"(?P<str_body>(?:\\[\s\S]|[^"\\])*)")
  | (?P<CHAR>b?'(?:\\(?:x[0-9a-fA-F]{2}|u\{[0-9a-fA-F_]+\}|.)|[^'\\\n])')
  | (?P<LIFETIME>'[A-Za-z_][A-Za-z0-9_]*)
  | (?P<RAW_IDENT>r\#(?P<raw_ident>[A-Za-z_][A-Za-z0-9_]*))
  | (?P<IDENT>[A-Za-z_][A-Za-z0-9_]*)
  | (?P<PUNCT>[{};\#\[\](),=])
  | (?P<SKIP>[^\s/{};\#\[\](),="'A-Za-z_]+|.)
    """,
    re.VERBOSE,
)

_BLOCK_COMMENT_STEP_RE = re.compile(r"/\*|\*/")


def tokenize_rust(source: str) -> List[Token]:
    """Tokenize Rust source while accurately skipping comments and literals."""
    tokens: List[Token] = []
    n = len(source)
    pos = 0

    while pos < n:
        match = _TOKEN_RE.match(source, pos)
        if match is None:
            break
        kind = match.lastgroup
        pos = match.end()

        if kind in ("WS", "LINE_COMMENT", "SKIP"):
            continue
        if kind == "BLOCK_START":
            depth = 1
            while depth > 0:
                step = _BLOCK_COMMENT_STEP_RE.search(source, pos)
                if step is None:
                    pos = n
                    break
                depth += 1 if step.group(0) == "/*" else -1
                pos = step.end()
            continue
        if kind == "RAW_STR":
            tokens.append(Token("STRING", match.group("raw_body")))
        elif kind == "STR":
            body = match.group("str_body")
            if "\\" in body:
                body = re.sub(r"\\(.)", r"\1", body)
            tokens.append(Token("STRING", body))
        elif kind in ("CHAR", "LIFETIME"):
            tokens.append(Token("OTHER", match.group(0)))
        elif kind == "RAW_IDENT":
            tokens.append(Token("IDENT", match.group("raw_ident")))
        elif kind == "IDENT":
            tokens.append(Token("IDENT", match.group(0)))
        elif kind == "PUNCT":
            tokens.append(Token("PUNCT", match.group(0)))

    return tokens


def _extract_path_from_attr(attr_tokens: Sequence[Token]) -> Optional[str]:
    """Extract path string from #[path = "..."] or #[cfg_attr(..., path = "...")]."""
    for idx in range(len(attr_tokens) - 2):
        if (
            attr_tokens[idx].kind == "IDENT"
            and attr_tokens[idx].value == "path"
            and attr_tokens[idx + 1] == Token("PUNCT", "=")
            and attr_tokens[idx + 2].kind == "STRING"
        ):
            return attr_tokens[idx + 2].value
    return None


def _resolve_child_module(
    current_file: Path,
    base_dir: Path,
    is_top_level: bool,
    mod_name: str,
    path_attr: Optional[str],
) -> Optional[Path]:
    """Resolve an external `mod <name>;` declaration to a file on disk."""
    if path_attr is not None:
        anchor = current_file.parent if is_top_level else base_dir
        candidate = (anchor / path_attr).resolve()
        return candidate if candidate.is_file() else None

    candidates = (
        (base_dir / f"{mod_name}.rs").resolve(),
        (base_dir / mod_name / "mod.rs").resolve(),
    )
    for candidate in candidates:
        if candidate.is_file():
            return candidate
    return None


def _initial_base_dir(file_path: Path, crate_roots: Set[Path]) -> Path:
    if file_path in crate_roots or file_path.name == "mod.rs":
        return file_path.parent
    return file_path.parent / file_path.stem


def discover_child_files(file_path: Path, crate_roots: Set[Path]) -> List[Path]:
    """Parse a Rust source file and return all directly referenced child `.rs` files."""
    try:
        source = file_path.read_text(encoding="utf-8")
    except OSError:
        return []

    if not _MOD_KEYWORD_RE.search(source):
        return []

    tokens = tokenize_rust(source)
    n = len(tokens)
    discovered: List[Path] = []

    base_dir = _initial_base_dir(file_path, crate_roots)
    # Stack of (brace_depth_at_inline_mod_open, dir_for_that_inline_mod)
    inline_mod_stack: List[Tuple[int, Path]] = []
    brace_depth = 0

    pending_path_attrs: List[str] = []
    i = 0

    while i < n:
        tok = tokens[i]

        # Outer attribute: #[ ... ]
        if (
            tok == Token("PUNCT", "#")
            and i + 1 < n
            and tokens[i + 1] == Token("PUNCT", "[")
        ):
            j = i + 2
            bracket_depth = 1
            while j < n and bracket_depth > 0:
                if tokens[j] == Token("PUNCT", "["):
                    bracket_depth += 1
                elif tokens[j] == Token("PUNCT", "]"):
                    bracket_depth -= 1
                j += 1
            attr_body = tokens[i + 2 : j - 1]
            extracted = _extract_path_from_attr(attr_body)
            if extracted is not None:
                pending_path_attrs.append(extracted)
            i = j
            continue

        # Inner attribute: #![ ... ] — does not attach to a following item
        if (
            tok == Token("PUNCT", "#")
            and i + 2 < n
            and tokens[i + 1] == Token("PUNCT", "!")
        ):
            pending_path_attrs.clear()
            i += 1
            continue

        # Visibility modifiers before `mod`: pub, pub(crate), pub(super), pub(in ...)
        if tok == Token("IDENT", "pub"):
            i += 1
            if i < n and tokens[i] == Token("PUNCT", "("):
                paren_depth = 1
                i += 1
                while i < n and paren_depth > 0:
                    if tokens[i] == Token("PUNCT", "("):
                        paren_depth += 1
                    elif tokens[i] == Token("PUNCT", ")"):
                        paren_depth -= 1
                    i += 1
            continue

        # `unsafe` before `extern` or other items shouldn't clear pending attrs prematurely
        # but `mod` is never `unsafe`. Handle `mod <ident> ;` and `mod <ident> {`.
        if tok == Token("IDENT", "mod"):
            if i + 2 < n and tokens[i + 1].kind == "IDENT":
                mod_name = tokens[i + 1].value
                after = tokens[i + 2]
                current_dir = (
                    inline_mod_stack[-1][1] if inline_mod_stack else base_dir
                )
                is_top_level = not inline_mod_stack

                if after == Token("PUNCT", ";"):
                    paths_to_check: List[Optional[str]] = (
                        list(pending_path_attrs) if pending_path_attrs else [None]
                    )
                    for path_attr in paths_to_check:
                        resolved = _resolve_child_module(
                            file_path, current_dir, is_top_level, mod_name, path_attr
                        )
                        if resolved is not None:
                            discovered.append(resolved)
                    pending_path_attrs.clear()
                    i += 3
                    continue

                if after == Token("PUNCT", "{"):
                    if pending_path_attrs:
                        anchor = file_path.parent if is_top_level else current_dir
                        next_dir = (anchor / pending_path_attrs[-1]).resolve()
                    else:
                        next_dir = (current_dir / mod_name).resolve()
                    brace_depth += 1
                    inline_mod_stack.append((brace_depth, next_dir))
                    pending_path_attrs.clear()
                    i += 3
                    continue

        # Track braces for inline mod blocks
        if tok == Token("PUNCT", "{"):
            brace_depth += 1
            pending_path_attrs.clear()
            i += 1
            continue

        if tok == Token("PUNCT", "}"):
            if inline_mod_stack and inline_mod_stack[-1][0] == brace_depth:
                inline_mod_stack.pop()
            brace_depth = max(0, brace_depth - 1)
            pending_path_attrs.clear()
            i += 1
            continue

        # Any other item terminator or token clears pending outer attributes
        if tok == Token("PUNCT", ";") or tok.kind == "IDENT":
            pending_path_attrs.clear()

        i += 1

    return discovered


def collect_reachable_files(
    repo_root: Path,
    crate_roots: Iterable[str] = DEFAULT_CRATE_ROOTS,
) -> Set[Path]:
    root_paths: Set[Path] = set()
    queue: List[Path] = []
    for rel in crate_roots:
        p = (repo_root / rel).resolve()
        if p.is_file():
            root_paths.add(p)
            queue.append(p)

    visited: Set[Path] = set()
    while queue:
        current = queue.pop()
        if current in visited:
            continue
        visited.add(current)
        for child in discover_child_files(current, root_paths):
            if child not in visited:
                queue.append(child)

    return visited


def find_unreachable_files(
    repo_root: Path,
    source_dirs: Iterable[str] = DEFAULT_SOURCE_DIRS,
    crate_roots: Iterable[str] = DEFAULT_CRATE_ROOTS,
) -> List[str]:
    repo_root = repo_root.resolve()
    reachable = collect_reachable_files(repo_root, crate_roots)

    all_rs_files: List[Path] = []
    for rel_dir in source_dirs:
        base = repo_root / rel_dir
        if not base.is_dir():
            continue
        for rs_file in base.rglob("*.rs"):
            if rs_file.is_file():
                all_rs_files.append(rs_file.resolve())

    unreachable = [
        p.relative_to(repo_root).as_posix()
        for p in all_rs_files
        if p not in reachable
    ]
    return sorted(unreachable)


def main(argv: Optional[Sequence[str]] = None) -> int:
    parser = argparse.ArgumentParser(
        description="Check that all Rust source files under src/ and code-graph/src/ are reachable from compiled crate roots."
    )
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=Path(__file__).resolve().parent.parent,
        help="Path to the repository root (defaults to parent of scripts/).",
    )
    args = parser.parse_args(argv)

    repo_root = args.repo_root.resolve()
    missing_roots = [
        rel for rel in DEFAULT_CRATE_ROOTS if not (repo_root / rel).is_file()
    ]
    if missing_roots:
        print(
            f"ERROR: expected crate root(s) missing under {repo_root}: {', '.join(missing_roots)}",
            file=sys.stderr,
        )
        return 2

    unreachable = find_unreachable_files(repo_root)
    if unreachable:
        print(
            f"ERROR: found {len(unreachable)} unreachable Rust source file(s) not declared in any compiled module tree:",
            file=sys.stderr,
        )
        for rel in unreachable:
            print(f"  - {rel}", file=sys.stderr)
        print(
            "Declare each module in its parent mod.rs/lib.rs (or via #[path]) or remove the dead file.",
            file=sys.stderr,
        )
        return 1

    print(
        f"OK: all Rust source files under {', '.join(DEFAULT_SOURCE_DIRS)} are reachable from compiled crate roots."
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())
