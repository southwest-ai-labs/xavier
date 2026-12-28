import json
import os
import subprocess
import sys
import tempfile
import unittest

class TestLedgerDocsSync(unittest.TestCase):
    def setUp(self):
        self.temp_dir = tempfile.TemporaryDirectory()
        self.features_path = os.path.join(self.temp_dir.name, "features.json")
        self.doc_path = os.path.join(self.temp_dir.name, "FEATURE_STATUS.md")
        self.script_path = os.path.abspath(os.path.join(os.path.dirname(__file__), "..", "ledger-docs-sync.py"))

    def tearDown(self):
        self.temp_dir.cleanup()

    def run_script(self, args):
        cmd = [sys.executable, self.script_path, "--features", self.features_path, "--doc", self.doc_path] + args
        return subprocess.run(cmd, capture_output=True, text=True)

    def write_features(self, features_dict):
        data = {"features": features_dict}
        with open(self.features_path, "w", encoding="utf-8") as f:
            json.dump(data, f)

    def write_doc(self, content):
        with open(self.doc_path, "w", encoding="utf-8") as f:
            f.write(content)

    def read_doc(self):
        with open(self.doc_path, "r", encoding="utf-8") as f:
            return f.read()

    def test_sync_and_check(self):
        # 4 statuses, 2 categories, one without category
        features = {
            "f1": {"category": "cat1", "status": "stable"},
            "f2": {"category": "cat1", "status": "beta"},
            "f3": {"category": "cat2", "status": "in_progress"},
            "f4": {"category": "cat2", "status": "planned"},
            "f5": {"status": "stable"} # missing category -> uncategorized
        }
        self.write_features(features)

        initial_doc = "Prefix\n<!-- ledger:summary:start -->\n<!-- ledger:summary:end -->\nSuffix"
        self.write_doc(initial_doc)

        # Check stale
        res = self.run_script(["--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("Doc is stale.", res.stderr)

        # Write
        res = self.run_script(["--write"])
        self.assertEqual(res.returncode, 0)

        doc_content = self.read_doc()

        # Check outside markers is unchanged
        self.assertTrue(doc_content.startswith("Prefix\n<!-- ledger:summary:start -->\n"))
        self.assertTrue(doc_content.endswith("\n<!-- ledger:summary:end -->\nSuffix"))

        # Check percentage (2 stable / 5 total = 40.0%)
        self.assertIn("2 stable", doc_content)
        self.assertIn("40.0% stable", doc_content)

        # Check table
        self.assertIn("| cat1 | 1 | 1 | 0 | 0 | 2 |", doc_content)
        self.assertIn("| cat2 | 0 | 0 | 1 | 1 | 2 |", doc_content)
        self.assertIn("| uncategorized | 1 | 0 | 0 | 0 | 1 |", doc_content)

        # Check fresh
        res = self.run_script(["--check"])
        self.assertEqual(res.returncode, 0)

        # Write again (idempotence)
        res = self.run_script(["--write"])
        self.assertEqual(res.returncode, 0)
        doc_content_2 = self.read_doc()
        self.assertEqual(doc_content, doc_content_2)

    def test_missing_markers(self):
        features = {"f1": {"category": "cat1", "status": "stable"}}
        self.write_features(features)

        self.write_doc("No markers here")

        res = self.run_script(["--write"])
        self.assertEqual(res.returncode, 2)

        res = self.run_script(["--check"])
        self.assertEqual(res.returncode, 2)

    def test_other_status(self):
        features = {
            "f1": {"category": "cat1", "status": "stable"},
            "f2": {"category": "cat1", "status": "weird_status"}
        }
        self.write_features(features)
        self.write_doc("<!-- ledger:summary:start -->\n<!-- ledger:summary:end -->")

        res = self.run_script(["--write"])
        self.assertEqual(res.returncode, 0)

        doc_content = self.read_doc()
        self.assertIn("| other |", doc_content)
        self.assertIn("| cat1 | 1 | 0 | 0 | 0 | 1 | 2 |", doc_content)

    def _setup_synced_doc(self, features):
        self.write_features(features)
        self.write_doc("<!-- ledger:summary:start -->\n<!-- ledger:summary:end -->\n")
        res = self.run_script(["--write"])
        self.assertEqual(res.returncode, 0, res.stderr)

    def _write_file(self, path, content):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(content)

    def _read_file(self, path):
        with open(path, "r", encoding="utf-8") as f:
            return f.read()

    def test_adr_index_generation_and_idempotence(self):
        self._setup_synced_doc({"f1": {"category": "core", "status": "stable"}})
        adr_dir = os.path.join(self.temp_dir.name, "adr")
        adr_readme = os.path.join(adr_dir, "README.md")

        self._write_file(
            adr_readme,
            "# ADRs\n\n<!-- adr:index:start -->\n<!-- adr:index:end -->\n",
        )
        self._write_file(
            os.path.join(adr_dir, "TEMPLATE-ADR.md"),
            "# ADR-NNNN — Template\n\n| Campo | Valor |\n|---|---|\n| **ID** | ADR-NNNN |\n",
        )
        self._write_file(
            os.path.join(adr_dir, "032-alpha.md"),
            "# ADR-032A — Alpha Decision\n\n"
            "| Campo | Valor |\n|-------|--------|\n"
            "| **ID** | ADR-032A |\n| **Estado** | Aceptado |\n| **Fecha** | 2026-09-18 |\n\n"
            "## Context\nBody.\n",
        )
        self._write_file(
            os.path.join(adr_dir, "ADR-032-beta.md"),
            "# ADR-032B — Beta Decision\n\n"
            "| Campo | Valor |\n|-------|--------|\n"
            "| **ID** | ADR-032B |\n| **Estado** | Propuesto |\n| **Fecha** | 2026-09-23 |\n\n"
            "## Context\nBody.\n",
        )
        self._write_file(
            os.path.join(adr_dir, "ADR-046-ADDENDUM-chain.md"),
            "# ADR-046-ADDENDUM — Chain Addendum\n\n"
            "| Campo | Valor |\n|-------|--------|\n"
            "| **ID** | ADR-046-ADDENDUM |\n| **Estado** | Propuesto |\n| **Fecha** | 2026-12-14 |\n\n"
            "## Context\nBody.\n",
        )

        # Stale before write
        res = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("ADR index is stale", res.stderr)

        # Write
        res = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)

        readme_content = self._read_file(adr_readme)
        self.assertIn("Total ADRs: 3 (0 ID collisions).", readme_content)
        self.assertIn("[ADR-032A](032-alpha.md)", readme_content)
        self.assertIn("[ADR-032B](ADR-032-beta.md)", readme_content)
        self.assertIn("[ADR-046-ADDENDUM](ADR-046-ADDENDUM-chain.md)", readme_content)
        self.assertNotIn("TEMPLATE-ADR.md", readme_content)

        # Check passes and second write is idempotent
        res = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--check"])
        self.assertEqual(res.returncode, 0, res.stderr)

        res = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(readme_content, self._read_file(adr_readme))

    def test_adr_id_collision_fails(self):
        self._setup_synced_doc({"f1": {"category": "core", "status": "stable"}})
        adr_dir = os.path.join(self.temp_dir.name, "adr_dup")
        adr_readme = os.path.join(adr_dir, "README.md")

        self._write_file(
            adr_readme,
            "# ADRs\n\n<!-- adr:index:start -->\n<!-- adr:index:end -->\n",
        )
        for fname in ("032-one.md", "ADR-032-two.md"):
            self._write_file(
                os.path.join(adr_dir, fname),
                f"# ADR-032 — {fname}\n\n"
                "| Campo | Valor |\n|-------|--------|\n"
                "| **ID** | ADR-032 |\n| **Estado** | Aceptado |\n| **Fecha** | 2026-09-18 |\n\n"
                "## Context\nBody.\n",
            )

        res_check = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--check"])
        self.assertNotEqual(res_check.returncode, 0)
        self.assertIn("Duplicate canonical ADR ID 'ADR-032'", res_check.stderr)

        res_write = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--write"])
        self.assertNotEqual(res_write.returncode, 0)
        self.assertIn("Duplicate canonical ADR ID 'ADR-032'", res_write.stderr)

    def test_adr_unparseable_header_fails(self):
        self._setup_synced_doc({"f1": {"category": "core", "status": "stable"}})
        adr_dir = os.path.join(self.temp_dir.name, "adr_bad")
        adr_readme = os.path.join(adr_dir, "README.md")

        self._write_file(
            adr_readme,
            "# ADRs\n\n<!-- adr:index:start -->\n<!-- adr:index:end -->\n",
        )
        self._write_file(
            os.path.join(adr_dir, "001-legacy.md"),
            "# ADR-001: Legacy Format\n\n*Status: ACCEPTED | Date: 2026-04-25*\n\n## Context\nBody.\n",
        )

        res = self.run_script(["--adr-dir", adr_dir, "--adr-readme", adr_readme, "--check"])
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("missing canonical metadata table", res.stderr)

    def test_feature_specs_sync_unlinked_and_idempotence(self):
        features = {
            "feat-alpha": {"category": "core", "status": "stable"},
            "feat-beta": {"category": "mesh", "status": "deferred"},
            "feat-gamma-a": {"category": "retrieval", "status": "stable"},
            "feat-gamma-b": {"category": "retrieval", "status": "stable"},
            "feat-delta": {"category": "packaging", "status": "stable"},
        }
        self._setup_synced_doc(features)
        specs_dir = os.path.join(self.temp_dir.name, "specs")

        # 1. Stale status with sibling metadata
        p_alpha = os.path.join(specs_dir, "FEATURE-feat-alpha.md")
        self._write_file(
            p_alpha,
            "# FEATURE: Alpha\n\n"
            "**Status:** `planned` (pending verify) | **Score:** 80% | **Wave:** O1\n\n"
            "## Overview\nBody.\n",
        )
        # 2. Headerless linked spec (case-insensitive stem match)
        p_beta = os.path.join(specs_dir, "FEATURE-BETA.md")
        self._write_file(p_beta, "# FEATURE-BETA\n\n## Overview\nBody.\n")
        # 3. Multi-feature spec via **Ledger:** header
        p_gamma = os.path.join(specs_dir, "FEATURE-gamma-bundle.md")
        self._write_file(
            p_gamma,
            "# FEATURE: Gamma Bundle\n\n"
            "**Ledger:** `feat-gamma-a`, `feat-gamma-b`\n"
            "**Status:** `planned` | **Wave:** W1\n\n"
            "## Overview\nBody.\n",
        )
        # 4. Unlinked spec with existing non-ledger status
        p_unlinked = os.path.join(specs_dir, "FEATURE-070-custom.md")
        self._write_file(
            p_unlinked,
            "# FEATURE-070: Custom\n\n"
            "**Status:** `approved` | **Tier:** Partner\n\n"
            "## Overview\nBody.\n",
        )
        # 5. Headerless unlinked spec
        p_unlinked_no_hdr = os.path.join(specs_dir, "FEATURE-dashboard-v2.md")
        self._write_file(p_unlinked_no_hdr, "# FEATURE: Dashboard v2\n\n## Context\nBody.\n")

        # Check detects stale specs
        res = self.run_script(["--specs-dir", specs_dir, "--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("Feature specs are stale", res.stderr)

        # Write syncs all specs
        res = self.run_script(["--specs-dir", specs_dir, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)

        self.assertIn("**Status:** `stable` | **Score:** 80% | **Wave:** O1", self._read_file(p_alpha))
        self.assertIn("**Status:** `deferred` | **Ledger feature ID:** `feat-beta`", self._read_file(p_beta))
        self.assertIn("**Status:** `stable` | **Wave:** W1", self._read_file(p_gamma))
        self.assertIn(
            "**Status:** `approved` | **Tier:** Partner | **Ledger:** `unlinked`",
            self._read_file(p_unlinked),
        )
        self.assertIn("**Status:** `unlinked` | **Ledger:** `unlinked`", self._read_file(p_unlinked_no_hdr))

        # Check passes now
        res = self.run_script(["--specs-dir", specs_dir, "--check"])
        self.assertEqual(res.returncode, 0, res.stderr)

        # Second write is idempotent
        before = {p: self._read_file(p) for p in (p_alpha, p_beta, p_gamma, p_unlinked, p_unlinked_no_hdr)}
        res = self.run_script(["--specs-dir", specs_dir, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)
        after = {p: self._read_file(p) for p in (p_alpha, p_beta, p_gamma, p_unlinked, p_unlinked_no_hdr)}
        self.assertEqual(before, after)

    def test_site_features_sync_strips_score_and_supports_ledger_tags(self):
        features = {
            "feat-alpha": {"category": "core", "status": "stable"},
            "feat-beta": {"category": "mesh", "status": "deferred"},
            "feat-pageindex-tree-core": {"category": "retrieval", "status": "stable"},
            "feat-pageindex-pdf": {"category": "retrieval", "status": "stable"},
            "feat-pageindex-hybrid": {"category": "retrieval", "status": "stable"},
        }
        self._setup_synced_doc(features)
        site_dir = os.path.join(self.temp_dir.name, "site_features")

        p_alpha = os.path.join(site_dir, "feat-alpha.md")
        self._write_file(
            p_alpha,
            '---\ntitle: "Alpha"\ndescription: "Alpha desc"\n---\n\n'
            "**Status:** `stable` | **Score:** 100% | **Last Tested:** 2026-07-18\n\n"
            "## Overview\nAlpha body.\n",
        )
        p_beta = os.path.join(site_dir, "feat-beta.md")
        self._write_file(
            p_beta,
            '---\ntitle: "Beta"\ndescription: "Beta desc"\n---\n\n'
            "**Status:** `stable` | **Score:** 100%\n\n"
            "## Overview\nBeta body.\n",
        )
        p_pageindex = os.path.join(site_dir, "feat-pageindex.md")
        self._write_file(
            p_pageindex,
            '---\ntitle: "PageIndex"\ndescription: "Tree retrieval"\n---\n\n'
            "**Status:** `planned` | **Ledger:** `feat-pageindex-tree-core`, `feat-pageindex-pdf`, `feat-pageindex-hybrid`\n\n"
            "## Overview\nPageIndex body.\n",
        )

        # Check fails on stale status and **Score:** percentage
        res = self.run_script(["--site-features-dir", site_dir, "--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("Starlight feature docs are stale", res.stderr)
        self.assertIn("feat-alpha.md", res.stderr)
        self.assertIn("feat-beta.md", res.stderr)
        self.assertIn("feat-pageindex.md", res.stderr)
        self.assertIn("scripts/ledger-docs-sync.py --write", res.stderr)

        # Write updates status and strips **Score:**
        res = self.run_script(["--site-features-dir", site_dir, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)

        self.assertIn("**Status:** `stable` | **Last Tested:** 2026-07-18\n", self._read_file(p_alpha))
        self.assertNotIn("**Score:**", self._read_file(p_alpha))
        self.assertIn("**Status:** `deferred`\n", self._read_file(p_beta))
        self.assertNotIn("**Score:**", self._read_file(p_beta))
        self.assertIn(
            "**Status:** `stable` | **Ledger:** `feat-pageindex-tree-core`, `feat-pageindex-pdf`, `feat-pageindex-hybrid`\n",
            self._read_file(p_pageindex),
        )

        # Check passes now
        res = self.run_script(["--site-features-dir", site_dir, "--check"])
        self.assertEqual(res.returncode, 0, res.stderr)

        # Second write is idempotent
        before = {p: self._read_file(p) for p in (p_alpha, p_beta, p_pageindex)}
        res = self.run_script(["--site-features-dir", site_dir, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)
        after = {p: self._read_file(p) for p in (p_alpha, p_beta, p_pageindex)}
        self.assertEqual(before, after)

    def test_site_features_validation_failures(self):
        features = {
            "feat-alpha": {"category": "core", "status": "stable"},
        }
        self._setup_synced_doc(features)

        # 1. Missing matching ledger ID
        dir_unlinked = os.path.join(self.temp_dir.name, "site_unlinked")
        self._write_file(
            os.path.join(dir_unlinked, "feat-unknown.md"),
            '---\ntitle: "Unknown"\n---\n\n**Status:** `stable`\n\n## Overview\nBody.\n',
        )
        res = self.run_script(["--site-features-dir", dir_unlinked, "--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("missing matching ledger ID", res.stderr)

        # 2. Unknown ID in **Ledger:** header
        dir_bad_tag = os.path.join(self.temp_dir.name, "site_bad_tag")
        self._write_file(
            os.path.join(dir_bad_tag, "feat-bundle.md"),
            '---\ntitle: "Bundle"\n---\n\n'
            "**Status:** `stable` | **Ledger:** `feat-alpha`, `feat-does-not-exist`\n\n"
            "## Overview\nBody.\n",
        )
        res = self.run_script(["--site-features-dir", dir_bad_tag, "--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("unknown ledger ID(s)", res.stderr)
        self.assertIn("feat-does-not-exist", res.stderr)

        # 3. Missing **Status:** line fails --check and is repaired by --write
        dir_no_status = os.path.join(self.temp_dir.name, "site_no_status")
        p_no_status = os.path.join(dir_no_status, "feat-alpha.md")
        self._write_file(
            p_no_status,
            '---\ntitle: "Alpha"\n---\n\n## Overview\nBody.\n',
        )
        res = self.run_script(["--site-features-dir", dir_no_status, "--check"])
        self.assertEqual(res.returncode, 1)
        self.assertIn("missing **Status:** header line", res.stderr)

        res = self.run_script(["--site-features-dir", dir_no_status, "--write"])
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("---\n\n**Status:** `stable`\n\n## Overview\n", self._read_file(p_no_status))

        res = self.run_script(["--site-features-dir", dir_no_status, "--check"])
        self.assertEqual(res.returncode, 0, res.stderr)

if __name__ == "__main__":
    unittest.main()
