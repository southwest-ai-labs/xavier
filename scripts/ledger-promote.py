#!/usr/bin/env python3
"""Ledger promoter: beta -> stable plus planned/in_progress -> beta.

History is {feature_id: [green_sha, ...]}. The beta -> stable rule is
conservative (requires numeric progress_pct >= 100, no pending steps, no
open honesty notes or open_gaps). The planned/in_progress -> beta rule
requires the same evidence, test, integration and streak checks, but
progress_pct < 100, pending steps and honesty notes do NOT block
(beta means 'built, tested, incomplete'); non-empty open_gaps DOES block,
as do malformed steps/open_gaps, and incompleteness is listed in the report.
The planned/in_progress lane evaluates declared tests against the candidate
lane sets (candidate_passed/candidate_failed) plus the gating sets for test
names shared with gating features; beta -> stable uses only the gating sets.
JSON report is stdout; Markdown is stderr. Dry runs never modify either input.
The metadata block is derived from the features map on every run (dry runs
included) and reported as `metadata`; only --apply rewrites the document, and
`last_verified` moves only when the evidence carries a real verification time.
"""
import argparse
import datetime as dt
import json
import math
from pathlib import Path
import re
import sys


# Word markers avoid substring matches; bracketed markers match even when adjacent.
# Fail closed: even historical or negated gap wording requires ledger cleanup.
# Trade-offs: Spanish "todo" ("all") and legitimate security wording such as
# "never writes plaintext" also block promotion until the notes are reworded.
STEP_PENDING_MARKERS = (
    r'pending', r'pendientes?', r'todos?', r'tbd', r'wip', r'not\s+built',
    r'unbuilt', r'not\s+implemented', r'no\s+implementado', r'deferred',
    r'stubs?', r'stubbed', r'unimplemented', r'placeholders?', r'not\s+yet',
    r'no\s+route\s+wired\s+yet',
)
OPEN_GAP_MARKERS = (
    r'downgrade[ds]?', r'revertido', r'reverted', r'honest\s+\d+%',
    r'still\s+plaintext', r'plaintext', r'stubs?', r'never\s+been\s+exercised',
    r'not\s+yet', r'pending', r'pendientes?', r'todos?', r'0\s+peers',
    r'stubbed', r'unimplemented', r'placeholders?',
    r'zero\s+code', r'dead\s+code',
) + STEP_PENDING_MARKERS  # every step marker also counts as an open gap in notes
STEP_PENDING_PATTERN = re.compile(
    r'(?<!\w)(?:' + '|'.join(STEP_PENDING_MARKERS)
    + r')(?!\w)|\[\s*\]|\(planned\)', re.I)
OPEN_GAP_PATTERN = re.compile(
    r'(?<!\w)(?:' + '|'.join(OPEN_GAP_MARKERS) + r')(?!\w)', re.I)


def completeness_reasons(feature):
    reasons = []
    progress = feature.get('progress_pct')
    if isinstance(progress, bool) or not isinstance(progress, (int, float)):
        reasons.append(f'progress_pct {progress!r} not numeric')
    elif not math.isfinite(progress):
        reasons.append(f'progress_pct {progress!r} not finite')
    elif progress < 100:
        reasons.append(f'progress_pct {progress} < 100')
    steps = feature.get('steps', [])
    if not isinstance(steps, list):
        reasons.append('steps malformed: expected list')
        steps = []
    for step in steps:
        text = json.dumps(step, ensure_ascii=False) if isinstance(step, dict) else str(step)
        unfinished = False
        if isinstance(step, dict):
            states = [step[key] for key in ('status', 'state') if key in step]
            unfinished = not states or any(
                str(state).strip().lower() not in ('done', 'complete', 'completed', 'implemented')
                for state in states)
        if unfinished or STEP_PENDING_PATTERN.search(text):
            reasons.append(f'step pending: {text[:60]}')
    notes = str(feature.get('notes', ''))
    markers = {}
    for match in OPEN_GAP_PATTERN.finditer(notes):
        markers.setdefault(' '.join(match.group().lower().split()), match.group())
    if markers:
        reasons.append('open honesty note: ' + ', '.join(markers.values()))
    gaps = feature.get('open_gaps', [])
    if not isinstance(gaps, list):
        reasons.append('open_gaps malformed: expected list')
    elif gaps:
        reasons.append(f'open_gaps: {len(gaps)}')
    # honesty_reviewed is provenance only; it never overrides an open gap.
    return reasons


def load(path):
    return json.loads(Path(path).read_text())


def write(path, value):
    Path(path).write_text(json.dumps(value, indent=2, ensure_ascii=False) + '\n')


def rust_tests(root):
    found = []
    # Attributes must belong to this function, rather than a previous test.
    attribute = r'#\[(?:[^\]\"]|\"(?:\\.|[^\"\\])*\")*\]'
    pattern = re.compile(r'((?:\s*' + attribute + r'\s*)+)(?:pub\s+)?(?:async\s+)?fn\s+(\w+)', re.S)
    paths = (p for directory in ('tests', 'src', 'crates', 'code-graph')
             for p in (root / directory).rglob('*.rs'))
    for path in sorted(paths):
        source = re.sub(r'(?m)^\s*//[^\n]*|/\*.*?\*/', '', path.read_text(), flags=re.S)
        for attrs, name in pattern.findall(source):
            if re.search(r'#\[(?:\w+::)*test(?:\s|\]|\()', attrs):
                found.append((path.relative_to(root).as_posix(), name,
                              bool(re.search(r'ignore\s*=\s*"BUG', attrs))))
    return found


def linked(test, path, name):
    return test in (path, Path(path).stem) or test.split('::')[-1] == name


# Promotable statuses and the transition each one proposes.
PROMOTABLE_TRANSITIONS = {'beta': 'beta->stable', 'planned': 'planned->beta',
                          'in_progress': 'in_progress->beta'}


def beta_completeness_split(feature):
    """Split completeness reasons into (blocking, informational).

    The planned/in_progress -> beta lane blocks on malformed ledger data
    AND on non-empty open_gaps; numeric progress < 100, pending steps and
    honesty notes mean 'built, tested, incomplete' and are reported, never
    blocking.
    """
    blocking, informational = [], []
    for reason in completeness_reasons(feature):
        if ('malformed' in reason or 'not numeric' in reason or 'not finite' in reason
                or reason.startswith('open_gaps')):
            blocking.append(reason)
        else:
            informational.append(reason)
    return blocking, informational


def resolvable_target(test, root, targets):
    """A declared test naming an integration target file that exists on disk
    (or that passed as an integration target in this evidence) counts as
    resolvable even when its fn is not in the Rust unit-test index."""
    match = re.fullmatch(r'tests/([\w-]+)\.rs(?:::[\w:]+)?', test)
    return bool(match) and (
        (root / 'tests' / (match[1] + '.rs')).exists() or match[1] in targets)


def integration_linked(declared, result, targets):
    attributed = result.get('integration_targets_by_test')
    if isinstance(attributed, dict):
        return any(
            test in result.get('passed', [])
            and bool(set(attributed.get(test, [])) & targets)
            for test in declared
        )
    # Older evidence must explicitly bind a passed declaration to a target.
    return any(
        (match := re.fullmatch(r'tests/([\w-]+)\.rs::[\w:]+', test))
        and test in result.get('passed', []) and match[1] in targets
        for test in declared
    )


def evaluate(document, evidence, history, root, streak):
    sha = evidence.get('sha')
    chain = evidence.get('main_shas', [sha])
    common = []
    if not sha or evidence.get('ledger_sha', sha) != sha or evidence.get('e2e_sha', sha) != sha:
        common.append('ledger/E2E SHA mismatch or missing SHA')
    run_failed = any(evidence.get(k) != 'success' for k in ('ledger_run_conclusion', 'e2e_run_conclusion'))
    if not evidence.get('run_url'):
        common.append('missing full verifier run URL')
    if not chain or chain[0] != sha or len(set(chain)) != len(chain):
        common.append('invalid consecutive main SHA sequence')
    indexed = rust_tests(root)
    targets = set(evidence.get('integration_targets_passed', []))
    per_feature = evidence.get('per_feature_test_results', {})
    # Test names already evidenced by the gating lane: declared by any gating
    # feature (the same set verify-pipeline.sh puts in TEST_LIST).
    gating_declared = set()
    for feature in document['features'].values():
        if feature.get('status') in ('stable', 'beta', 'implemented', 'active',
                                      'in_progress'):
            declared_tests = feature.get('tests', [])
            if isinstance(declared_tests, list):
                gating_declared.update(declared_tests)
    # Candidate integration targets (kept separate from gating targets so the
    # candidate lane cannot pollute gating evidence).
    candidate_targets_global = set()
    for res in per_feature.values():
        attrib = res.get('candidate_integration_targets_by_test', {})
        if isinstance(attrib, dict):
            for vals in attrib.values():
                candidate_targets_global.update(vals or [])
    results = {}
    for fid, feature in sorted(document['features'].items()):
        status = feature.get('status')
        if status == 'stable':
            declared = feature.get('tests', [])
            if not isinstance(declared, list):
                declared = []

            result = per_feature.get(fid, {})
            gating_failed = set(result.get('failed', []))

            review_flagged = False
            trans = None
            if common:
                rev_reasons = ['review skipped: ' + r for r in common]
            elif result.get('evidence_complete') is not True:
                rev_reasons = ['review skipped: incomplete evidence']
            else:
                rev_reasons = []
                gaps = feature.get('open_gaps')
                if gaps:
                    rev_reasons.append('open_gaps present')
                failed_tests = sorted(gating_failed & set(declared))
                if failed_tests:
                    rev_reasons.append(f"declared tests failed: {', '.join(failed_tests)}")
                if not integration_linked(declared, result, targets):
                    rev_reasons.append('no linked integration/E2E evidence')
                if rev_reasons:
                    review_flagged = True
                    trans = 'stable->beta'

            results[fid] = {'eligible': False,
                            'reasons': ['status is not beta, planned, or in_progress'],
                            'transition': trans, 'informational': [],
                            'evidence_lane': 'none', 'gating_passed': [],
                            'gating_failed': [], 'candidate_passed': [],
                            'candidate_failed': [], 'evaluated_passed': [],
                            'evaluated_failed': [],
                            'review_flagged': review_flagged,
                            'review_reasons': rev_reasons}
            continue
        # Apply 'run_failed' to non-stable lanes as a common reason
        lane_common = list(common)
        if run_failed:
            lane_common.append('ledger and E2E must both succeed')

        if status == 'deferred':
            results[fid] = {'eligible': False,
                            'reasons': ['deferred features are frozen'],
                            'transition': None, 'informational': [],
                            'evidence_lane': 'none', 'gating_passed': [],
                            'gating_failed': [], 'candidate_passed': [],
                            'candidate_failed': [], 'evaluated_passed': [],
                            'evaluated_failed': []}
            continue
        transition = PROMOTABLE_TRANSITIONS.get(status)
        if transition is None:
            results[fid] = {'eligible': False,
                            'reasons': ['status is not beta, planned, or in_progress'],
                            'transition': None, 'informational': [],
                            'evidence_lane': 'none', 'gating_passed': [],
                            'gating_failed': [], 'candidate_passed': [],
                            'candidate_failed': [], 'evaluated_passed': [],
                            'evaluated_failed': []}
            continue
        declared = feature.get('tests', [])
        result = per_feature.get(fid, {})
        gating_passed = set(result.get('passed', []))
        gating_failed = set(result.get('failed', []))
        cand_passed = set(result.get('candidate_passed', []))
        cand_failed = set(result.get('candidate_failed', []))
        missing_list = []
        if not declared or not isinstance(declared, list):
            missing_list.append('no declared test list')
            declared = []
        if status == 'beta':
            reasons = list(lane_common)
            if evidence.get('evidence_complete') is not True:
                reasons.append('evidence collection incomplete')
            reasons.extend(completeness_reasons(feature))
            reasons.extend(missing_list)
            evaluated_passed, evaluated_failed = gating_passed, gating_failed
            effective_result, effective_targets = result, targets
            evidence_lane = 'gating'
        else:
            blocking, informational = beta_completeness_split(feature)
            reasons = list(lane_common) + blocking + missing_list
            if evidence.get('evidence_complete') is not True:
                reasons.append('evidence collection incomplete')
            informational = list(informational)
            # Planned/in_progress lane: candidate sets, plus gating sets for
            # names shared with gating features (those names are skipped by
            # the candidate lane because the gating lane already evidences
            # them).
            evaluated_passed, evaluated_failed = set(), set()
            merged_attrib = {}
            gating_attrib = result.get('integration_targets_by_test', {})
            cand_attrib = result.get('candidate_integration_targets_by_test', {})
            if not isinstance(gating_attrib, dict):
                gating_attrib = {}
            if not isinstance(cand_attrib, dict):
                cand_attrib = {}
            for test in declared:
                shared = test in gating_declared
                if test in cand_passed or (shared and test in gating_passed):
                    evaluated_passed.add(test)
                if test in cand_failed or (shared and test in gating_failed):
                    evaluated_failed.add(test)
                merged = set(cand_attrib.get(test, []) or [])
                if shared:
                    merged.update(gating_attrib.get(test, []) or [])
                if merged:
                    merged_attrib[test] = sorted(merged)
            effective_result = dict(result, passed=sorted(evaluated_passed),
                                      integration_targets_by_test=merged_attrib)
            effective_targets = targets | candidate_targets_global
            evidence_lane = 'candidate+gating(shared)'
        if set(result.get('declared', [])) != set(declared):
            reasons.append('declared test evidence differs from ledger')
        if status != 'beta':
            for test in declared:
                if not (any(linked(test, path, name) for path, name, _ in indexed)
                        or resolvable_target(test, root, targets | candidate_targets_global)):
                    reasons.append(f'declared test missing from index: {test}')
        if not set(declared) <= set(evaluated_passed) or evaluated_failed & set(declared):
            reasons.append('declared tests failed or unresolved')
        if not integration_linked(declared, effective_result, effective_targets):
            reasons.append('no linked integration/E2E evidence')
        if any(bug and linked(test, path, name)
               for test in declared for path, name, bug in indexed):
            reasons.append('linked test is BUG-ignored')
        green = set(history.get(fid, [])) | {sha}
        count = 0
        for commit in chain:
            if commit not in green:
                break
            count += 1
        if count < streak:
            reasons.append(f'green streak {count} < {streak}')
        results[fid] = {'eligible': not reasons, 'reasons': reasons,
                        'green_streak': count, 'transition': transition,
                        'informational': informational if status != 'beta' else [],
                        'evidence_lane': evidence_lane,
                        'gating_passed': sorted(gating_passed & set(declared)),
                        'gating_failed': sorted(gating_failed & set(declared)),
                        'candidate_passed': sorted(cand_passed & set(declared)),
                        'candidate_failed': sorted(cand_failed & set(declared)),
                        'evaluated_passed': sorted(evaluated_passed & set(declared)),
                        'evaluated_failed': sorted(evaluated_failed & set(declared))}
    return results


def derive_metadata(document, previous, verified_at):
    """Recompute every metadata field that is derived from the features map.

    Non-derived keys (project, version, feature_tiers, ...) are preserved
    verbatim. `total_features` is the stable/in_progress/planned/beta
    denominator: deferred features are excluded by design. `percent` is a
    legacy alias of `overall_progress_pct`, rewritten only when the block
    already carries it. `last_verified` moves only for a run that actually
    verified something; a date is never invented, and it never moves backwards.
    Only the counters are derived here; the other `features_*` keys are left as
    the document carries them.
    """
    meta = dict(previous) if isinstance(previous, dict) else {}
    counts = {'stable': 0, 'beta': 0, 'in_progress': 0, 'planned': 0, 'deferred': 0}
    key_map = {'stable': 'features_stable', 'beta': 'features_beta',
               'planned': 'features_planned', 'in_progress': 'features_in_progress',
               'deferred': 'features_deferred'}
    progress_sum = 0
    for feature in document['features'].values():
        status = feature.get('status')
        if status in counts:
            counts[status] += 1
        if status != 'deferred':
            progress = feature.get('progress_pct')
            if isinstance(progress, (int, float)) and math.isfinite(progress):
                progress_sum += progress
    for status, value in counts.items():
        meta[key_map[status]] = value
    # features_complete tracks features_stable.
    meta['features_complete'] = meta['features_stable']
    denominator = sum(1 for f in document['features'].values()
                      if f.get('status') != 'deferred')
    meta['total_features'] = denominator
    meta['overall_progress_pct'] = round(progress_sum / denominator, 1) if denominator else 0.0
    if 'percent' in meta:
        meta['percent'] = meta['overall_progress_pct']
    if isinstance(verified_at, str) and verified_at.strip():
        candidate = verified_at[:10]
        previous = meta.get('last_verified')
        # ISO dates compare correctly as strings; never move the date backwards.
        if not (isinstance(previous, str) and previous >= candidate):
            meta['last_verified'] = candidate
    return meta


def metadata_drift(previous, current):
    """Field-level diff of the derived metadata, for the report and dry runs."""
    if previous is None:
        return {}
    return {key: {'from': previous.get(key), 'to': value}
            for key, value in current.items() if previous.get(key) != value}


def meaningful_drift(previous, current):
    """Drift that justifies writing the block.

    `last_verified` is excluded on purpose: it moves on every run that verified
    something, and a gate keyed on it would open a metadata-only bot PR forever.
    The block is written when a counter changed or a feature transitioned, and
    the date rides along; on a clean run the file stays untouched.
    """
    return {key: change for key, change in metadata_drift(previous, current).items()
            if key != 'last_verified'}


def verified_at_from(evidence):
    """A timestamp only counts when the ledger run actually passed.

    The evidence generator records the run's `updated_at` for any completed run,
    including failed or cancelled ones. When the conclusion is present it must be
    `success`; when it is absent (older evidence, manual probe) the timestamp is
    trusted only for a document the generator marked complete.
    """
    raw = evidence.get('verified_at')
    if not isinstance(raw, str) or not raw.strip():
        return None
    conclusion = evidence.get('ledger_run_conclusion')
    if conclusion is not None:
        return raw if conclusion == 'success' else None
    return raw if evidence.get('evidence_complete') else None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ('features', 'evidence', 'history'):
        parser.add_argument('--' + name, required=True, type=Path)
    parser.add_argument('--streak', type=int, default=3)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument('--dry-run', action='store_true', default=True)
    mode.add_argument('--apply', action='store_true')
    parser.add_argument('--apply-demotions', action='store_true')
    args = parser.parse_args()
    if getattr(args, 'apply_demotions', False) and not getattr(args, 'apply', False):
        parser.error('--apply-demotions requires --apply')
    if args.streak < 1:
        parser.error('--streak must be positive')
    document, evidence, history = map(load, (args.features, args.evidence, args.history))
    root = args.features.resolve().parent
    if root.name == '.gitcore':
        root = root.parent
    results = evaluate(document, evidence, history, root, args.streak)
    eligible = [fid for fid, result in results.items() if result['eligible']]
    old_meta = document.get('metadata') if isinstance(document.get('metadata'), dict) else None
    verified_at = verified_at_from(evidence)
    # Metadata is recomputed on every run, dry run included, so drift between the
    # ledger and its own features map is reported even when nothing is promoted.
    # Only --apply writes it; a dry run never modifies either input.
    input_meta = derive_metadata(document, old_meta, verified_at)
    meta = input_meta  # replaced by a post-transition recompute in --apply mode
    metadata_written = False
    demotions_applied = []
    if getattr(args, 'apply', False):
        changed = False
        now = evidence.get('verified_at') or dt.datetime.now(dt.timezone.utc).isoformat()
        if eligible:
            changed = True
            for fid in eligible:
                if results[fid].get('transition') == 'beta->stable':
                    document['features'][fid].update(
                        status='stable', passes=True, progress_pct=100, last_tested=now[:10],
                        ledger=dict(promoted_by='post-merge-ci', full_verifier_run=evidence['run_url'],
                                    sha=evidence['sha'], promoted_at=now))
                else:
                    old = document['features'][fid].get('status')
                    note = (f"promoted {old}->beta by ledger promoter "
                            f"on {evidence['sha']} ({now[:10]})")
                    prior = document['features'][fid].get('notes', '')
                    document['features'][fid].update(
                        status='beta',
                        notes=(str(prior) + '\n' if prior else '') + note)

        if getattr(args, 'apply_demotions', False):
            flagged = [fid for fid, r in results.items() if r.get('review_flagged')]
            if flagged:
                changed = True
                for fid in flagged:
                    demotions_applied.append(fid)
                    note = (f"demoted stable->beta by ledger promoter "
                            f"on {evidence['sha']} ({now[:10]}): {'; '.join(results[fid]['review_reasons'])}")
                    prior = document['features'][fid].get('notes', '')
                    document['features'][fid].update(
                        status='beta', passes=False,
                        notes=(str(prior) + '\n' if prior else '') + note)

        # Transitions above may have changed statuses or progress, so the derived
        # counters are rebuilt from the map as it will be written.
        meta = derive_metadata(document, old_meta, verified_at)
        # A document without a metadata block is left byte-identical unless a feature
        # transitioned; an existing block is rewritten whenever it is stale.
        if changed or (old_meta is not None and meaningful_drift(old_meta, meta)):
            document['metadata'] = meta
            write(args.features, document)
            metadata_written = True
    promotions = {}
    for fid in eligible:
        promotions.setdefault(results[fid].get('transition'), []).append(fid)
    promotions = {key: sorted(fids) for key, fids in sorted(promotions.items())}

    review_flagged_fids = sorted(fid for fid, r in results.items() if r.get('review_flagged'))
    review_dict = {'stable->beta': review_flagged_fids}

    report = dict(sha=evidence.get('sha'), main_head=evidence.get('main_head'),
                  skipped_pending_shas=evidence.get('skipped_pending_shas', []),
                  dry_run=not getattr(args, 'apply', False),
                  promotions=promotions, review=review_dict, features=results)
    report['demotions_applied'] = demotions_applied
    report['metadata'] = dict(
        present=old_meta is not None,
        stale=old_meta is not None and bool(meaningful_drift(old_meta, input_meta)),
        written=metadata_written,
        values=meta,
        drift=metadata_drift(old_meta, meta))

    print(json.dumps(report, indent=2, sort_keys=True))
    print('# Ledger promotion\n', file=sys.stderr)
    print(f"Evaluated SHA: {evidence.get('sha') or 'none (no completed commit)'}", file=sys.stderr)
    print(f"Main HEAD SHA: {evidence.get('main_head')}", file=sys.stderr)
    print('Skipped pending SHAs: ' + (', '.join(evidence.get('skipped_pending_shas', [])) or 'none'),
          file=sys.stderr)
    if metadata_written:
        print('## metadata (created)' if old_meta is None else '## metadata (recomputed)',
              file=sys.stderr)
        drift = metadata_drift(old_meta, meta)
    elif old_meta is None:
        print('## metadata (absent: created only when a feature transitions)', file=sys.stderr)
        drift = {}
    elif input_meta != old_meta:
        print('## metadata (stale: dry run, not written)', file=sys.stderr)
        drift = metadata_drift(old_meta, input_meta)
    else:
        print('## metadata (up to date)', file=sys.stderr)
        drift = {}
    for key, change in sorted(drift.items()):
        print(f"- {key}: {change['from']} -> {change['to']}", file=sys.stderr)
    for transition in ('beta->stable', 'planned->beta', 'in_progress->beta'):
        members = sorted(fid for fid in eligible
                         if results[fid].get('transition') == transition)
        print(f'## {transition} ({len(members)})', file=sys.stderr)
        for fid in members:
            if transition == 'beta->stable':
                detail = 'eligible beta → stable'
            else:
                detail = f"eligible {results[fid]['transition']}"
                info = results[fid].get('informational', [])
                if info:
                    detail += '; beta-incomplete: ' + '; '.join(info)
            print(f'- {fid}: {detail}', file=sys.stderr)

    if review_flagged_fids:
        print(f'## stable->beta review ({len(review_flagged_fids)})', file=sys.stderr)
        for fid in review_flagged_fids:
            print(f"- {fid}: {'; '.join(results[fid]['review_reasons'])}", file=sys.stderr)

    print('## not promoted', file=sys.stderr)
    for fid, result in results.items():
        if result['eligible'] or result.get('review_flagged'):
            continue
        detail = '; '.join(result['reasons'] + result.get('review_reasons', []))
        info = result.get('informational', [])
        if info:
            suffix = 'beta-incomplete: ' + '; '.join(info)
            detail = f'{detail}; {suffix}' if detail else suffix
        print(f'- {fid}: {detail}', file=sys.stderr)


if __name__ == '__main__':
    main()
