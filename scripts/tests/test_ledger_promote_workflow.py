import re
import unittest
from pathlib import Path

# Report/output identifiers the propose condition reads, mapped to the Python
# names used to evaluate it. Any other identifier left in the condition raises
# NameError, so a rewritten gate cannot pass this test silently.
_PROPOSE_SYMBOLS = {
    'needs.evaluate.outputs.mode': 'mode',
    'needs.evaluate.outputs.eligible_count': 'eligible_count',
    'needs.evaluate.outputs.metadata_stale': 'metadata_stale',
    'needs.evaluate.outputs.demotion_count': 'demotion_count',
    'github.event_name': 'event_name',
    'inputs.apply_demotions': 'apply_demotions',
}

# Metadata fields derived by scripts/ledger-promote.py. The workflow must consume
# `metadata.stale` from the report instead of recomputing any of these.
_DERIVED_METADATA_FIELDS = (
    'features_stable', 'features_beta', 'features_in_progress', 'features_planned',
    'features_deferred', 'features_complete', 'total_features',
    'overall_progress_pct', 'percent', 'last_verified',
)

class TestLedgerPromoteWorkflow(unittest.TestCase):
    def setUp(self):
        self.workflow_path = Path('.github/workflows/ledger-promote.yml')
        self.assertTrue(self.workflow_path.exists())
        self.workflow_content = self.workflow_path.read_text()
        try:
            import yaml
            self.yaml_available = True
            from yaml.loader import SafeLoader
            class StringLoader(SafeLoader):
                pass
            import yaml.resolver
            for ch in "yYnNtTfFoO":
                if ch in StringLoader.yaml_implicit_resolvers:
                    StringLoader.yaml_implicit_resolvers[ch] = [x for x in StringLoader.yaml_implicit_resolvers[ch] if x[0] != 'tag:yaml.org,2002:bool']
            with open(self.workflow_path) as f:
                self.workflow = yaml.load(f, Loader=StringLoader)
        except ImportError:
            self.yaml_available = False

    def test_triggers(self):
        if not self.yaml_available:
            self.skipTest("PyYAML not available")
        triggers = self.workflow.get('on', {})
        self.assertIn('workflow_dispatch', triggers)
        self.assertIn('workflow_run', triggers)
        self.assertIn('schedule', triggers)
        self.assertIn('Xavier CI / CD', triggers['workflow_run']['workflows'])
        self.assertIn('E2E Segmented', triggers['workflow_run']['workflows'])
        self.assertIn('completed', triggers['workflow_run']['types'])
        self.assertEqual(triggers['schedule'][0]['cron'], '17 */6 * * *')

    def _propose_condition(self):
        propose = self.workflow['jobs'].get('propose', {})
        condition = propose.get('if', '')
        self.assertTrue(condition, "propose job has no if: condition")
        return condition.strip()

    def propose_runs(self, **overrides):
        """Evaluate the propose job's `if:` with stubbed evaluate outputs.

        GitHub expression operators are translated to their Python equivalents
        (same precedence: && binds tighter than ||) and every identifier must be
        one of _PROPOSE_SYMBOLS; anything else raises NameError on purpose.
        """
        values = dict(mode='apply', eligible_count='0', metadata_stale='false',
                      demotion_count='0', event_name='schedule',
                      apply_demotions=False)
        unknown = set(overrides) - set(values)
        self.assertFalse(unknown, f"unknown propose inputs: {sorted(unknown)}")
        values.update(overrides)
        expression = self._propose_condition().replace('${{', ' ').replace('}}', ' ')
        for token in sorted(_PROPOSE_SYMBOLS, key=len, reverse=True):
            expression = expression.replace(token, _PROPOSE_SYMBOLS[token])
        expression = expression.replace('&&', ' and ').replace('||', ' or ')
        expression = re.sub(r'(?<![\w.])!(?!=)', ' not ', expression)
        # Boolean literals only outside quotes: the quoted report values ('0',
        # 'true') are compared as strings and must keep their case.
        expression = re.sub(r"(?<!['\"])\btrue\b(?!['\"])", 'True', expression)
        expression = re.sub(r"(?<!['\"])\bfalse\b(?!['\"])", 'False', expression)
        return bool(eval(expression, {'__builtins__': {}}, dict(values)))

    def test_propose_condition(self):
        if not self.yaml_available:
            self.skipTest("PyYAML not available")
        condition = self._propose_condition()
        self.assertIn("needs.evaluate.outputs.mode == 'apply'", condition)
        self.assertIn("needs.evaluate.outputs.eligible_count != '0'", condition)
        self.assertIn("needs.evaluate.outputs.metadata_stale == 'true'", condition)
        # The metadata arm is OR'd in beside the promotion arm, not nested under it.
        self.assertRegex(
            condition,
            re.escape("needs.evaluate.outputs.eligible_count != '0' || ")
            + re.escape("needs.evaluate.outputs.metadata_stale == 'true'"),
        )

    def test_propose_condition_truth_table(self):
        if not self.yaml_available:
            self.skipTest("PyYAML not available")
        # Neither promotions nor metadata drift: no bot PR (issue #4246 regression).
        self.assertFalse(self.propose_runs(eligible_count='0', metadata_stale='false'))
        # Metadata-only drift, zero promotions: the PR must open.
        self.assertTrue(self.propose_runs(eligible_count='0', metadata_stale='true'))
        # Promotions still open the PR with or without drift.
        self.assertTrue(self.propose_runs(eligible_count='2', metadata_stale='false'))
        self.assertTrue(self.propose_runs(eligible_count='2', metadata_stale='true'))
        # Dry runs never open it, whatever the report says.
        self.assertFalse(self.propose_runs(mode='dry', metadata_stale='true'))
        self.assertFalse(self.propose_runs(mode='dry', eligible_count='2'))
        # Demotions keep their manual-only arm.
        self.assertFalse(self.propose_runs(event_name='schedule', demotion_count='1'))
        self.assertFalse(self.propose_runs(event_name='workflow_dispatch',
                                          apply_demotions=False, demotion_count='1'))
        self.assertTrue(self.propose_runs(event_name='workflow_dispatch',
                                         apply_demotions=True, demotion_count='1'))

    def test_metadata_stale_comes_from_the_report(self):
        if not self.yaml_available:
            self.skipTest("PyYAML not available")
        outputs = self.workflow['jobs']['evaluate']['outputs']
        self.assertEqual('${{ steps.counts.outputs.metadata_stale }}',
                         outputs.get('metadata_stale'))
        # One source only: the promoter's report, read from its metadata block.
        self.assertEqual(1, self.workflow_content.count('metadata_stale='))
        self.assertIn(
            "echo \"metadata_stale=$(jq -r '.metadata.stale == true' /tmp/ledger-report.json)\"",
            self.workflow_content,
        )
        self.assertIn('--features .gitcore/features.json', self.workflow_content)

    def test_workflow_does_not_rederive_metadata(self):
        # A metadata-only PR must carry exactly what scripts/ledger-promote.py
        # derived: the workflow reads `stale` and never names a derived field.
        for field in _DERIVED_METADATA_FIELDS:
            self.assertFalse(field in self.workflow_content,
                             f"workflow re-derives metadata field {field}")
        # features.json has a single writer: the promoter script under --apply.
        allowed = (
            'python3 scripts/ledger-promote.py --features .gitcore/features.json',
            'git diff --quiet -- .gitcore/features.json docs/FEATURE_STATUS.md docs/features/specs/',
            "grep -v -E '^(\\.gitcore/features\\.json|docs/FEATURE_STATUS\\.md|docs/features/specs/.*\\.md)$'",
            'git add .gitcore/features.json',
        )
        for line in self.workflow_content.splitlines():
            if '.gitcore/features.json' not in line:
                continue
            self.assertTrue(any(fragment in line for fragment in allowed),
                            f"unexpected writer/reader of features.json: {line.strip()}")
        self.assertNotIn('sed -i', self.workflow_content)
        # The PR diff stays confined to the ledger and its docs mirror.
        self.assertIn('UNEXPECTED_DIFF=$(git diff HEAD --name-only | grep -v -E', self.workflow_content)
        self.assertIn('git diff --quiet -- .gitcore/features.json docs/FEATURE_STATUS.md docs/features/specs/ && exit 0',
                      self.workflow_content)

    def _propose_block(self):
        lines = []
        in_propose = False
        for line in self.workflow_content.splitlines():
            if line.startswith("  propose:"):
                in_propose = True
            elif in_propose and line.startswith("  ") and not line.startswith("    "):
                in_propose = False
            if in_propose:
                lines.append(line)
        self.assertTrue(lines, "propose job not found")
        return lines

    def test_apply_demotions_manual_only(self):
        self.assertNotIn("git tag", self.workflow_content)
        lines = self._propose_block()
        block = "\n".join(lines)
        # The only source of the demotion switch is an explicit manual dispatch.
        self.assertIn(
            "MANUAL_DEMOTIONS: ${{ github.event_name == 'workflow_dispatch' && inputs.apply_demotions == true }}",
            block,
        )
        self.assertEqual(self.workflow_content.count("MANUAL_DEMOTIONS:"), 1)
        flag_lines = [i for i, l in enumerate(lines) if "--apply-demotions" in l]
        self.assertEqual(len(flag_lines), 1, "--apply-demotions must appear exactly once")
        # Walk back from the flag to the enclosing shell `if`: it must be the
        # manual-only guard, with no `else` branch in between.
        i = flag_lines[0]
        guard = None
        for j in range(i, -1, -1):
            stripped = lines[j].strip()
            self.assertFalse(
                stripped.startswith("else") or stripped.startswith("elif"),
                "--apply-demotions reachable from a non-manual branch",
            )
            if stripped.startswith("if ["):
                guard = stripped
                break
        self.assertEqual(guard, 'if [ "$MANUAL_DEMOTIONS" = "true" ]; then')
        # Every demotion-related shell guard uses the manual-only switch.
        for l in lines:
            if "apply_demotions" in l and "MANUAL_DEMOTIONS:" not in l and not l.strip().startswith(("if:", "#")):
                self.fail(f"apply_demotions used outside the manual-only switch: {l.strip()}")

    def test_no_event_fields_interpolated_into_shell(self):
        # Untrusted workflow_run / event fields must reach bash through env:, never
        # through ${{ }} inside a run: script (shell injection via branch names).
        in_run = False
        run_indent = 0
        for n, line in enumerate(self.workflow_content.splitlines(), 1):
            indent = len(line) - len(line.lstrip())
            if in_run and line.strip() and indent <= run_indent:
                in_run = False
            if line.strip().startswith("run: |") or line.strip().startswith("run: >"):
                in_run = True
                run_indent = indent
                continue
            if in_run:
                self.assertNotIn("${{", line, f"expression interpolated into a run script at line {n}: {line.strip()}")
        self.assertIn("WR_BRANCH: ${{ github.event.workflow_run.head_branch }}", self.workflow_content)
        self.assertIn('[ "$WR_BRANCH" = "main" ] || skip', self.workflow_content)
        self.assertIn('[ "$WR_CONCLUSION" = "success" ] || skip', self.workflow_content)

    def test_gap_issue_lookup_not_truncated(self):
        self.assertIn("gh issue list --label ledger-gap --state open --limit 1000", self.workflow_content)

    def test_completed_run_need_not_be_main_head(self):
        self.assertNotIn('[ "$WR_SHA" = "$HEAD_SHA" ] || skip', self.workflow_content)
        self.assertNotIn('WR_SHA', self.workflow_content)
        self.assertIn('[ "$WR_REPO" = "$GITHUB_REPOSITORY" ] || skip', self.workflow_content)
        self.assertIn('[ "$WR_EVENT" = "push" ] || [ "$WR_EVENT" = "workflow_dispatch" ] || skip', self.workflow_content)
        self.assertIn('group: ledger-promoter', self.workflow_content)
        self.assertIn('cancel-in-progress: false', self.workflow_content)

    def test_proposal_uses_main_snapshot_instead_of_evaluated_sha(self):
        self.assertIn('sha: ${{ steps.evidence.outputs.sha }}', self.workflow_content)
        self.assertIn('main_head: ${{ steps.snapshot.outputs.main_head }}', self.workflow_content)
        self.assertIn('ref: ${{ needs.evaluate.outputs.main_head }}', self.workflow_content)
        self.assertNotIn('ref: ${{ needs.evaluate.outputs.sha }}', self.workflow_content)
        self.assertIn('test "$(gh api "repos/$GITHUB_REPOSITORY/git/ref/heads/main" --jq .object.sha)" = "$sha"', self.workflow_content)

if __name__ == '__main__':
    unittest.main()
