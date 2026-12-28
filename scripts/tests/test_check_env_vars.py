"""Unit tests for scripts/check-env-vars.py."""

import importlib.util
import pathlib
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).resolve().parents[1] / "check-env-vars.py"
SPEC = importlib.util.spec_from_file_location("check_env_vars", SCRIPT)
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class CheckEnvVarsTests(unittest.TestCase):
    def test_extracts_call_sites_across_languages(self):
        rust = (
            'pub const FLAG_ENV: &str = "XAVIER_CONST_FLAG";\n'
            '#[arg(long, env = "XAVIER_CLAP_OPT")]\n'
            'fn f() { let _ = std::env::var("XAVIER_READ_VAR"); let _ = env::var_os("XAVIER_READ_OS"); }\n'
        )
        self.assertEqual(
            MOD.extract_vars(rust, ".rs"),
            {"XAVIER_CONST_FLAG", "XAVIER_CLAP_OPT", "XAVIER_READ_VAR", "XAVIER_READ_OS"},
        )
        self.assertEqual(MOD.extract_vars('echo "$XAVIER_SH_A" "${XAVIER_SH_B:-1}"\n', ".sh"), {"XAVIER_SH_A", "XAVIER_SH_B"})
        self.assertEqual(MOD.extract_vars('process.env.XAVIER_JS_A; process.env["XAVIER_JS_B"]', ".js"), {"XAVIER_JS_A", "XAVIER_JS_B"})
        self.assertEqual(MOD.extract_vars('os.environ["XAVIER_PY_A"]; os.getenv("XAVIER_PY_B")', ".py"), {"XAVIER_PY_A", "XAVIER_PY_B"})

    def test_ignores_byte_literals_comments_and_non_env_constants(self):
        rust = (
            'pub const XAVIER_ERROR_INTERNAL: i32 = -32603;\n'
            'pub const XAVIER_TOKEN_VAULT_ENTRY: &str = "XAVIER_TOKEN";\n'
            '/// Doc comment mentioning XAVIER_NAME\n'
            'fn crypto() {\n'
            '    let _ = b"XAVIER_NAT_PUNCH_V1";\n'
            '    let _ = br#"XAVIER_CRYPTO_RAW"#;\n'
            '    // std::env::var("XAVIER_COMMENTED_OUT")\n'
            '    let _ = std::env::var("XAVIER_REAL_VAR");\n'
            '}\n'
        )
        self.assertEqual(MOD.extract_vars(rust, ".rs"), {"XAVIER_REAL_VAR"})

    def test_ignores_cfg_test_blocks_and_test_files(self):
        rust = (
            'fn prod() { let _ = std::env::var("XAVIER_PROD_VAR"); }\n'
            '#[cfg(test)]\n'
            'mod tests {\n'
            '    #[test] fn canary() { let _ = std::env::var("XAVIER_EXEC_CANARY"); }\n'
            '}\n'
        )
        self.assertEqual(MOD.extract_vars(rust, ".rs"), {"XAVIER_PROD_VAR"})
        with tempfile.TemporaryDirectory() as tmp:
            root = pathlib.Path(tmp)
            for rel, code in (
                ("src/lib.rs", 'fn f() { let _ = std::env::var("XAVIER_ACTIVE"); }'),
                ("src/foo_tests.rs", 'fn t() { let _ = std::env::var("XAVIER_TEST_FILE"); }'),
                ("src/test_support.rs", 'fn t() { let _ = std::env::var("XAVIER_SUPPORT_VAR"); }'),
                ("crates/c/tests/it.rs", 'fn t() { let _ = std::env::var("XAVIER_IT_VAR"); }'),
            ):
                p = root / rel
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text(code, encoding="utf-8")
            self.assertEqual(MOD.scan_directories([str(root / "src"), str(root / "crates")]), {"XAVIER_ACTIVE"})

    def test_bidirectional_drift_detection(self):
        code = {"XAVIER_LIVE", "XAVIER_UNDOC"}
        reg = {"XAVIER_LIVE", "XAVIER_STALE", "XAVIER_API_URL", "VITE_XAVIER_API_URL", "SWAL_REPOS_DIR"}
        missing, stale = MOD.check_drift(code, reg, exempt_vars={"XAVIER_API_URL"})
        self.assertEqual(missing, {"XAVIER_UNDOC"})
        self.assertEqual(stale, {"XAVIER_STALE"})


if __name__ == "__main__":
    unittest.main()
