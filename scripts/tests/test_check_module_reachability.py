import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT_PATH = Path(__file__).resolve().parent.parent / "check-module-reachability.py"
SPEC = importlib.util.spec_from_file_location("check_module_reachability", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
MOD = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MOD
SPEC.loader.exec_module(MOD)


def _write(root: Path, rel: str, content: str = "") -> Path:
    path = root / rel
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content, encoding="utf-8")
    return path


def _make_minimal_repo(root: Path) -> None:
    _write(root, "src/lib.rs", "pub mod alpha;\n")
    _write(root, "src/alpha.rs", "")
    _write(root, "src/main.rs", "fn main() {}\n")
    _write(root, "src/main_tui.rs", "fn main() {}\n")
    _write(root, "src/bin/backfill_embeddings.rs", "fn main() {}\n")
    _write(root, "code-graph/src/lib.rs", "pub mod plugin;\n")
    _write(root, "code-graph/src/plugin/mod.rs", "pub mod engine;\n")
    _write(root, "code-graph/src/plugin/engine.rs", "")
    _write(root, "code-graph/src/main.rs", "fn main() {}\n")


class TestCheckModuleReachability(unittest.TestCase):
    def test_clean_tree_passes(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_minimal_repo(root)
            self.assertEqual(MOD.find_unreachable_files(root), [])
            self.assertEqual(MOD.main(["--repo-root", str(root)]), 0)

    def test_detects_unreferenced_file_in_src_and_code_graph(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_minimal_repo(root)
            _write(root, "src/orphan.rs", "pub fn dead() {}\n")
            _write(root, "code-graph/src/plugin/orphan.rs", "pub fn dead() {}\n")
            self.assertEqual(
                MOD.find_unreachable_files(root),
                ["code-graph/src/plugin/orphan.rs", "src/orphan.rs"],
            )
            self.assertEqual(MOD.main(["--repo-root", str(root)]), 1)

    def test_inline_mod_with_nested_files_supported(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_minimal_repo(root)
            _write(root, "src/lib.rs", "pub mod alpha;\npub mod market_v2;\n")
            _write(
                root,
                "src/market_v2/mod.rs",
                """
                #[cfg(test)]
                mod tests {
                    fn helper() { let _ = "{ }"; }
                    mod client_pilot_tests;
                    mod swal_chain_gate_tests;
                }
                """,
            )
            _write(root, "src/market_v2/tests/client_pilot_tests.rs", "")
            _write(root, "src/market_v2/tests/swal_chain_gate_tests.rs", "")
            self.assertEqual(MOD.find_unreachable_files(root), [])

    def test_path_attribute_and_cfg_attr_supported(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_minimal_repo(root)
            _write(
                root,
                "src/alpha.rs",
                """
                #[cfg(test)]
                #[path = "alpha_tests.rs"]
                mod tests;

                #[cfg_attr(feature = "alt", path = "alpha_alt.rs")]
                mod alt;
                """,
            )
            _write(root, "src/alpha_tests.rs", "")
            _write(root, "src/alpha_alt.rs", "")
            self.assertEqual(MOD.find_unreachable_files(root), [])

    def test_comments_and_strings_do_not_hide_orphans(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            _make_minimal_repo(root)
            _write(
                root,
                "src/lib.rs",
                """
                pub mod alpha;
                // mod commented_out;
                /* mod /* nested */ block_commented; */
                const S: &str = "mod in_string;";
                const R: &str = r#"mod in_raw_string;"#;
                """,
            )
            _write(root, "src/commented_out.rs", "")
            _write(root, "src/block_commented.rs", "")
            _write(root, "src/in_string.rs", "")
            _write(root, "src/in_raw_string.rs", "")
            self.assertEqual(
                MOD.find_unreachable_files(root),
                [
                    "src/block_commented.rs",
                    "src/commented_out.rs",
                    "src/in_raw_string.rs",
                    "src/in_string.rs",
                ],
            )


if __name__ == "__main__":
    unittest.main()
