import argparse
import glob
import json
import os
import re
import sys

DEFAULT_FEATURES = ".gitcore/features.json"
DEFAULT_DOC = "docs/FEATURE_STATUS.md"
DEFAULT_ADR_DIR = "docs/adr"
DEFAULT_ADR_README = "docs/adr/README.md"
DEFAULT_SPECS_DIR = "docs/features/specs"
DEFAULT_SITE_FEATURES_DIR = "docs/site/src/content/docs/features"

SUMMARY_START_MARKER = "<!-- ledger:summary:start -->"
SUMMARY_END_MARKER = "<!-- ledger:summary:end -->"

ADR_START_MARKER = "<!-- adr:index:start -->"
ADR_END_MARKER = "<!-- adr:index:end -->"

ADR_ID_RE = re.compile(r"^ADR-(\d{3,4})([A-Z]?)(-ADDENDUM)?$")
DATE_RE = re.compile(r"^\d{4}-\d{2}-\d{2}$")
VALID_ADR_STATUS_PREFIXES = (
    "aceptado",
    "propuesto",
    "rechazado",
    "reemplazado",
    "deprecado",
    "accepted",
    "proposed",
    "rejected",
    "superseded",
    "deprecated",
)
ADR_SKIP_FILES = {"README.md", "TEMPLATE-ADR.md"}

STATUS_FIELD_RE = re.compile(r"(\*\*Status:\*\*\s*)([^|\n]+)")
FEAT_ID_RE = re.compile(r"\bfeat-[a-z0-9-]+\b")
SCORE_SEGMENT_RE = re.compile(
    r"^\*\*Score:\*\*\s*`?\d+(?:\.\d+)?%`?(?:\s*\([^)]*\))?$", re.IGNORECASE
)
SCORE_PCT_RE = re.compile(r"\*\*Score:\*\*\s*`?\d+(?:\.\d+)?%`?", re.IGNORECASE)


def build_feature_status_block(features):
    categories = {}
    total = 0
    total_stable = 0
    total_beta = 0
    total_in_progress = 0
    total_planned = 0
    has_other = False

    for _f_id, f_data in features.items():
        cat = f_data.get("category", "uncategorized")
        if not cat:
            cat = "uncategorized"

        if cat not in categories:
            categories[cat] = {
                "stable": 0,
                "beta": 0,
                "in_progress": 0,
                "planned": 0,
                "other": 0,
                "total": 0,
            }

        status = f_data.get("status", "unknown")
        if status in ["stable", "beta", "in_progress", "planned"]:
            categories[cat][status] += 1
            if status == "stable":
                total_stable += 1
            elif status == "beta":
                total_beta += 1
            elif status == "in_progress":
                total_in_progress += 1
            elif status == "planned":
                total_planned += 1
        else:
            categories[cat]["other"] += 1
            has_other = True

        categories[cat]["total"] += 1
        total += 1

    pct = round((total_stable / total) * 100, 1) if total > 0 else 0.0

    lines = []
    lines.append(
        f"Ledger: {total_stable} stable, {total_beta} beta, {total_in_progress} in_progress, "
        f"{total_planned} planned ({total} total, {pct}% stable). "
        f"Generated from .gitcore/features.json by scripts/ledger-docs-sync.py; do not edit by hand."
    )
    lines.append("")

    headers = ["category", "stable", "beta", "in_progress", "planned", "total"]
    if has_other:
        headers.insert(5, "other")

    lines.append("| " + " | ".join(headers) + " |")
    lines.append("|" + "|".join(["---"] * len(headers)) + "|")

    for cat in sorted(categories.keys()):
        row = [
            cat,
            str(categories[cat]["stable"]),
            str(categories[cat]["beta"]),
            str(categories[cat]["in_progress"]),
            str(categories[cat]["planned"]),
        ]
        if has_other:
            row.append(str(categories[cat]["other"]))
        row.append(str(categories[cat]["total"]))
        lines.append("| " + " | ".join(row) + " |")

    return "\n".join(lines)


def sync_managed_block(doc_path, start_marker, end_marker, new_block, check_mode, stale_message):
    try:
        with open(doc_path, "r", encoding="utf-8") as f:
            doc_content = f.read()
    except Exception as e:
        print(f"Error reading doc file {doc_path}: {e}", file=sys.stderr)
        return 1

    start_idx = doc_content.find(start_marker)
    end_idx = doc_content.find(end_marker)

    if start_idx == -1 or end_idx == -1 or end_idx < start_idx:
        print(f"Markers not found in {doc_path}", file=sys.stderr)
        return 2

    prefix = doc_content[: start_idx + len(start_marker)]
    suffix = doc_content[end_idx:]
    current_block = doc_content[start_idx + len(start_marker) : end_idx].strip()

    if check_mode:
        if current_block == new_block:
            return 0
        print(stale_message, file=sys.stderr)
        return 1

    new_content = prefix + "\n" + new_block + "\n" + suffix
    if new_content != doc_content:
        with open(doc_path, "w", encoding="utf-8") as f:
            f.write(new_content)
    return 0


def _clean_adr_title(h1_line):
    title = h1_line.lstrip("#").strip()
    title = re.sub(
        r"^ADR-\d{3,4}[A-Z]?(?:-ADDENDUM|\s+Addendum)?\s*(?:—|:|-)\s*",
        "",
        title,
        flags=re.IGNORECASE,
    )
    return title.strip()


def parse_adr_file(path):
    filename = os.path.basename(path)
    try:
        with open(path, "r", encoding="utf-8") as f:
            lines = f.read().splitlines()
    except Exception as e:
        return None, f"{path}: unable to read file: {e}"

    if not lines or not lines[0].startswith("# "):
        return None, f"{path}: missing H1 title on line 1"

    title = _clean_adr_title(lines[0])
    if not title:
        return None, f"{path}: empty H1 title"

    # Extract header region before first ## section
    header_lines = []
    for line in lines[1:]:
        if line.startswith("## "):
            break
        header_lines.append(line)

    # Parse canonical metadata table
    meta = {}
    in_table = False
    saw_header_row = False
    for line in header_lines:
        stripped = line.strip()
        if stripped.startswith("|") and stripped.endswith("|"):
            parts = [p.strip() for p in stripped.strip("|").split("|")]
            if len(parts) < 2:
                continue
            key_cell = parts[0]
            val_cell = " | ".join(parts[1:]).strip()
            key_norm = key_cell.strip("* ").lower()
            if not in_table:
                if key_norm in ("campo", "field"):
                    in_table = True
                    saw_header_row = True
                continue
            if set(key_cell.replace("-", "").replace(":", "").strip()) == set():
                continue
            meta[key_norm] = val_cell
        elif in_table and stripped == "":
            break

    if not saw_header_row:
        return None, f"{path}: missing canonical metadata table (| Campo | Valor |)"

    adr_id = meta.get("id", "").strip()
    estado = (meta.get("estado") or meta.get("status") or "").strip()
    fecha = (meta.get("fecha") or meta.get("date") or "").strip()

    if not adr_id:
        return None, f"{path}: missing required **ID** field in metadata table"
    if not ADR_ID_RE.match(adr_id):
        return None, f"{path}: invalid canonical ADR ID '{adr_id}'"
    if not estado:
        return None, f"{path}: missing required **Estado** field in metadata table"
    if not any(estado.lower().startswith(p) for p in VALID_ADR_STATUS_PREFIXES):
        return None, f"{path}: unrecognized ADR status '{estado}'"
    if not fecha or not DATE_RE.match(fecha):
        return None, f"{path}: missing or invalid **Fecha** '{fecha}' (expected YYYY-MM-DD)"

    return {
        "id": adr_id,
        "title": title,
        "estado": estado,
        "fecha": fecha,
        "filename": filename,
        "path": path,
    }, None


def _adr_sort_key(record):
    m = ADR_ID_RE.match(record["id"])
    num = int(m.group(1))
    letter = m.group(2) or ""
    addendum = 1 if m.group(3) else 0
    # Newest numeric ID first; within same number, A before B and base before ADDENDUM
    return (-num, addendum, letter, record["filename"])


def _escape_md_cell(text):
    return text.replace("|", "\\|")


def sync_adr_registry(adr_dir, adr_readme, check_mode):
    if not os.path.isdir(adr_dir):
        print(f"ADR directory not found: {adr_dir}", file=sys.stderr)
        return 1

    adr_files = sorted(glob.glob(os.path.join(adr_dir, "*.md")))
    records = []
    errors = []
    seen_ids = {}

    for path in adr_files:
        bn = os.path.basename(path)
        if bn in ADR_SKIP_FILES:
            continue
        rec, err = parse_adr_file(path)
        if err:
            errors.append(err)
            continue
        if rec["id"] in seen_ids:
            errors.append(
                f"Duplicate canonical ADR ID '{rec['id']}': "
                f"{seen_ids[rec['id']]} and {rec['filename']}"
            )
            continue
        seen_ids[rec["id"]] = rec["filename"]
        records.append(rec)

    if errors:
        for err in errors:
            print(f"ADR validation error: {err}", file=sys.stderr)
        return 1

    records.sort(key=_adr_sort_key)

    lines = [
        f"Total ADRs: {len(records)} (0 ID collisions). Generated from `docs/adr/*.md` by `scripts/ledger-docs-sync.py`; do not edit by hand.",
        "",
        "| ID | Título | Estado | Fecha |",
        "|---|---|---|---|",
    ]
    for rec in records:
        link = f"[{rec['id']}]({rec['filename']})"
        lines.append(
            f"| {link} | {_escape_md_cell(rec['title'])} | {_escape_md_cell(rec['estado'])} | {rec['fecha']} |"
        )

    new_block = "\n".join(lines)
    return sync_managed_block(
        adr_readme,
        ADR_START_MARKER,
        ADR_END_MARKER,
        new_block,
        check_mode,
        f"ADR index is stale in {adr_readme}.",
    )


def _build_spec_path_map(features):
    spec_map = {}
    for f_id, f_data in features.items():
        spec_val = f_data.get("spec")
        if spec_val:
            norm = spec_val.replace("\\", "/")
            spec_map[norm] = f_id
            spec_map[os.path.basename(norm)] = f_id
    return spec_map


def resolve_spec_feature_ids(spec_path, lines, features, spec_map):
    bn = os.path.basename(spec_path)
    norm_path = spec_path.replace("\\", "/")

    # 1. Explicit "spec" field in features.json
    if norm_path in spec_map:
        return [spec_map[norm_path]]
    if bn in spec_map:
        return [spec_map[bn]]

    # 2. Case-insensitive filename stem match (FEATURE-<id>.md -> <id> or feat-<id>)
    stem = bn[:-3] if bn.lower().endswith(".md") else bn
    if stem.upper().startswith("FEATURE-"):
        stem = stem[len("FEATURE-") :]
    stem_lower = stem.lower()
    if stem_lower in features:
        return [stem_lower]
    if f"feat-{stem_lower}" in features:
        return [f"feat-{stem_lower}"]

    # 3. Explicit ledger header tags before first ## section
    for line in lines[1:15]:
        if line.startswith("## "):
            break
        if any(tag in line for tag in ("Ledger feature ID", "Feature ID", "Ledger:")):
            fids = []
            for fid in FEAT_ID_RE.findall(line):
                if fid in features and fid not in fids:
                    fids.append(fid)
            if fids:
                return fids

    return []


def compute_expected_spec_status(fids, features):
    statuses = [features[fid].get("status", "unknown") for fid in fids]
    unique = sorted(set(statuses))
    if len(unique) == 1:
        return unique[0]
    return ", ".join(f"{fid}:{features[fid].get('status', 'unknown')}" for fid in fids)


def sync_single_spec(spec_path, features, spec_map):
    with open(spec_path, "r", encoding="utf-8") as f:
        original = f.read()

    has_trailing_newline = original.endswith("\n")
    lines = original.splitlines()
    fids = resolve_spec_feature_ids(spec_path, lines, features, spec_map)

    # Locate header boundary (before first ## heading)
    header_end = len(lines)
    for idx in range(1, len(lines)):
        if lines[idx].startswith("## "):
            header_end = idx
            break

    status_idx = None
    for idx in range(1, header_end):
        if "**Status:**" in lines[idx]:
            status_idx = idx
            break

    if fids:
        expected_status = compute_expected_spec_status(fids, features)
        canonical_status_val = f"`{expected_status}`"
        if status_idx is not None:
            line = lines[status_idx]
            m = STATUS_FIELD_RE.search(line)
            if m:
                before = line[: m.start()]
                after = line[m.end() :]
                # Keep spacing before '|' if a pipe follows
                if after.startswith("|"):
                    new_line = f"{before}**Status:** {canonical_status_val} {after}"
                else:
                    new_line = f"{before}**Status:** {canonical_status_val}{after}"
                lines[status_idx] = new_line
        else:
            fid_str = ", ".join(f"`{fid}`" for fid in fids)
            label = "Ledger feature ID" if len(fids) == 1 else "Ledger"
            insert_line = f"**Status:** {canonical_status_val} | **{label}:** {fid_str}"
            if len(lines) >= 2 and lines[1].strip() == "":
                lines.insert(2, insert_line)
                lines.insert(3, "")
            else:
                lines.insert(1, "")
                lines.insert(2, insert_line)
    else:
        # Unlinked spec: preserve existing non-ledger status intact and flag as unlinked
        if status_idx is not None:
            line = lines[status_idx]
            if "**Ledger:** `unlinked`" not in line:
                lines[status_idx] = f"{line.rstrip()} | **Ledger:** `unlinked`"
        else:
            insert_line = "**Status:** `unlinked` | **Ledger:** `unlinked`"
            if len(lines) >= 2 and lines[1].strip() == "":
                lines.insert(2, insert_line)
                lines.insert(3, "")
            else:
                lines.insert(1, "")
                lines.insert(2, insert_line)

    updated = "\n".join(lines) + ("\n" if has_trailing_newline else "")
    return original, updated, bool(fids)


def sync_feature_specs(specs_dir, features, check_mode):
    if not os.path.isdir(specs_dir):
        print(f"Specs directory not found: {specs_dir}", file=sys.stderr)
        return 1

    spec_map = _build_spec_path_map(features)
    spec_files = sorted(glob.glob(os.path.join(specs_dir, "*.md")))
    stale_files = []

    for spec_path in spec_files:
        original, updated, _linked = sync_single_spec(spec_path, features, spec_map)
        if updated != original:
            if check_mode:
                stale_files.append(spec_path)
            else:
                with open(spec_path, "w", encoding="utf-8") as f:
                    f.write(updated)

    if check_mode and stale_files:
        print(
            f"Feature specs are stale ({len(stale_files)} file(s)): "
            + ", ".join(stale_files),
            file=sys.stderr,
        )
        return 1

    return 0


def _find_site_header_bounds(lines):
    body_start = 0
    if lines and lines[0].strip() == "---":
        for idx in range(1, len(lines)):
            if lines[idx].strip() == "---":
                body_start = idx + 1
                break

    header_end = len(lines)
    for idx in range(body_start, len(lines)):
        if lines[idx].startswith("## "):
            header_end = idx
            break

    return body_start, header_end


def resolve_site_feature_ids(page_path, lines, features, body_start, header_end):
    # 1. Explicit ledger header tags before first ## section
    for line in lines[body_start:header_end]:
        if any(tag in line for tag in ("Ledger feature ID", "Feature ID", "Ledger:")):
            raw_ids = FEAT_ID_RE.findall(line)
            if not raw_ids:
                return [], f"{page_path}: **Ledger:** tag contains no valid feat-* IDs"
            unknown = [fid for fid in raw_ids if fid not in features]
            if unknown:
                return (
                    [],
                    f"{page_path}: unknown ledger ID(s) in **Ledger:** header: {', '.join(unknown)}",
                )
            fids = []
            for fid in raw_ids:
                if fid not in fids:
                    fids.append(fid)
            return fids, None

    # 2. Filename stem match (feat-*.md -> feat-*)
    bn = os.path.basename(page_path)
    stem = bn[:-3] if bn.lower().endswith(".md") else bn
    stem_lower = stem.lower()
    if stem_lower in features:
        return [stem_lower], None

    return [], f"{page_path}: missing matching ledger ID in features.json"


def _sync_site_status_line(line, canonical_status_val):
    segments = [seg.strip() for seg in line.split("|")]
    kept = []
    for seg in segments:
        if not seg:
            continue
        if SCORE_SEGMENT_RE.match(seg):
            continue
        if "**Status:**" in seg:
            seg = STATUS_FIELD_RE.sub(
                lambda _m: f"**Status:** {canonical_status_val}", seg, count=1
            ).strip()
        kept.append(seg)
    return " | ".join(kept)


def sync_single_site_feature(page_path, features, check_mode):
    with open(page_path, "r", encoding="utf-8") as f:
        original = f.read()

    has_trailing_newline = original.endswith("\n")
    lines = original.splitlines()
    body_start, header_end = _find_site_header_bounds(lines)

    fids, err = resolve_site_feature_ids(page_path, lines, features, body_start, header_end)
    if err:
        return original, original, [err]

    expected_status = compute_expected_spec_status(fids, features)
    canonical_status_val = f"`{expected_status}`"

    status_idx = None
    for idx in range(body_start, header_end):
        if "**Status:**" in lines[idx]:
            status_idx = idx
            break

    errors = []
    if status_idx is None:
        if check_mode:
            errors.append(f"{page_path}: missing **Status:** header line")
        else:
            insert_line = f"**Status:** {canonical_status_val}"
            if body_start < len(lines) and lines[body_start].strip() == "":
                lines.insert(body_start + 1, insert_line)
                if body_start + 2 < len(lines) and lines[body_start + 2].strip() != "":
                    lines.insert(body_start + 2, "")
            else:
                lines.insert(body_start, "")
                lines.insert(body_start + 1, insert_line)
                if body_start + 2 < len(lines) and lines[body_start + 2].strip() != "":
                    lines.insert(body_start + 2, "")
            body_start, header_end = _find_site_header_bounds(lines)
    else:
        lines[status_idx] = _sync_site_status_line(lines[status_idx], canonical_status_val)

    # Strip any standalone **Score:** <N>% lines or segments elsewhere in header
    new_lines = []
    for idx, line in enumerate(lines):
        if body_start <= idx < header_end and idx != status_idx and SCORE_PCT_RE.search(line):
            cleaned = _sync_site_status_line(line, canonical_status_val)
            if cleaned:
                new_lines.append(cleaned)
            continue
        new_lines.append(line)
    lines = new_lines

    updated = "\n".join(lines) + ("\n" if has_trailing_newline else "")
    if check_mode and SCORE_PCT_RE.search(updated):
        errors.append(f"{page_path}: contains unmeasured **Score:** percentage")

    return original, updated, errors


def sync_site_features(site_features_dir, features, check_mode):
    if not os.path.isdir(site_features_dir):
        print(f"Site features directory not found: {site_features_dir}", file=sys.stderr)
        return 1

    page_files = sorted(glob.glob(os.path.join(site_features_dir, "*.md")))
    errors = []
    stale_files = []

    for page_path in page_files:
        original, updated, page_errors = sync_single_site_feature(
            page_path, features, check_mode
        )
        if page_errors:
            errors.extend(page_errors)
            continue
        if updated != original:
            if check_mode:
                stale_files.append(page_path)
            else:
                with open(page_path, "w", encoding="utf-8") as f:
                    f.write(updated)

    if errors:
        for err in errors:
            print(f"Starlight feature validation error: {err}", file=sys.stderr)
        return 1

    if check_mode and stale_files:
        print(
            f"Starlight feature docs are stale ({len(stale_files)} file(s)): "
            + ", ".join(stale_files)
            + ". Run 'python3 scripts/ledger-docs-sync.py --write' to sync.",
            file=sys.stderr,
        )
        return 1

    return 0


def main():
    parser = argparse.ArgumentParser(
        description="Sync ledger docs, ADR registry, feature specs, and Starlight feature pages"
    )
    parser.add_argument(
        "--features", default=None, help=f"Path to features.json (default: {DEFAULT_FEATURES})"
    )
    parser.add_argument(
        "--doc", default=None, help=f"Path to FEATURE_STATUS.md (default: {DEFAULT_DOC})"
    )
    parser.add_argument(
        "--adr-dir", default=None, help=f"Path to ADR directory (default: {DEFAULT_ADR_DIR})"
    )
    parser.add_argument(
        "--adr-readme",
        default=None,
        help=f"Path to ADR README.md (default: {DEFAULT_ADR_README})",
    )
    parser.add_argument(
        "--specs-dir",
        default=None,
        help=f"Path to feature specs directory (default: {DEFAULT_SPECS_DIR})",
    )
    parser.add_argument(
        "--site-features-dir",
        default=None,
        help=f"Path to Starlight site features directory (default: {DEFAULT_SITE_FEATURES_DIR})",
    )
    group = parser.add_mutually_exclusive_group(required=True)
    group.add_argument("--write", action="store_true", help="Write synced docs")
    group.add_argument("--check", action="store_true", help="Check if docs are up to date")

    args = parser.parse_args()

    # Target selection:
    # - When called with no path overrides (e.g. `--check` or `--write`), sync all 4 targets.
    # - When called with any explicit path override, only sync the explicitly requested targets
    #   (always including `--doc` when `--features` or `--doc` is provided) so isolated/test
    #   invocations never read or modify unrelated repository directories.
    no_path_overrides = (
        args.features is None
        and args.doc is None
        and args.adr_dir is None
        and args.adr_readme is None
        and args.specs_dir is None
        and args.site_features_dir is None
    )

    features_path = args.features if args.features is not None else DEFAULT_FEATURES
    doc_path = args.doc if args.doc is not None else DEFAULT_DOC

    run_doc = no_path_overrides or (args.features is not None or args.doc is not None)
    run_adr = no_path_overrides or (args.adr_dir is not None or args.adr_readme is not None)
    run_specs = no_path_overrides or (args.specs_dir is not None)
    run_site_features = no_path_overrides or (args.site_features_dir is not None)

    adr_dir = args.adr_dir if args.adr_dir is not None else DEFAULT_ADR_DIR
    if args.adr_readme is not None:
        adr_readme = args.adr_readme
    elif args.adr_dir is not None:
        adr_readme = os.path.join(adr_dir, "README.md")
    else:
        adr_readme = DEFAULT_ADR_README

    specs_dir = args.specs_dir if args.specs_dir is not None else DEFAULT_SPECS_DIR
    site_features_dir = (
        args.site_features_dir
        if args.site_features_dir is not None
        else DEFAULT_SITE_FEATURES_DIR
    )

    try:
        with open(features_path, "r", encoding="utf-8") as f:
            features_data = json.load(f)
    except Exception as e:
        print(f"Error reading features file {features_path}: {e}", file=sys.stderr)
        sys.exit(1)

    features = features_data.get("features", {})

    # 1. Sync FEATURE_STATUS.md summary table
    if run_doc:
        summary_block = build_feature_status_block(features)
        rc_doc = sync_managed_block(
            doc_path,
            SUMMARY_START_MARKER,
            SUMMARY_END_MARKER,
            summary_block,
            args.check,
            "Doc is stale.",
        )
        if rc_doc != 0:
            sys.exit(rc_doc)

    # 2. Sync ADR registry
    if run_adr:
        rc_adr = sync_adr_registry(adr_dir, adr_readme, args.check)
        if rc_adr != 0:
            sys.exit(rc_adr)

    # 3. Sync feature spec headers
    if run_specs:
        rc_specs = sync_feature_specs(specs_dir, features, args.check)
        if rc_specs != 0:
            sys.exit(rc_specs)

    # 4. Sync Starlight site feature pages
    if run_site_features:
        rc_site = sync_site_features(site_features_dir, features, args.check)
        if rc_site != 0:
            sys.exit(rc_site)

    sys.exit(0)


if __name__ == "__main__":
    main()
