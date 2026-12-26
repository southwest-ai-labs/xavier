#!/usr/bin/env python3
"""Self-test for studio_notebook_gen.py (validates both pipelines, GPU auto-detect, P3 fail-closed & ToS)."""

from __future__ import annotations

import json
import hashlib
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, str(Path(__file__).parent))
from studio_notebook_gen import build_notebook, verify_p3_audit_file


FORBIDDEN_TOS_KEYWORDS = ("pyngrok", "ngrok", "uvicorn", "fastapi")


def run_tests() -> None:
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)

        # 1. Fail-closed on leaked secrets in P3 audit
        bad_audit = root / "bad_p3.json"
        bad_audit.write_text(
            json.dumps({"privacy_level": "P3", "passed": True, "secrets_remaining": 1, "included_records": 50}),
            encoding="utf-8",
        )
        try:
            verify_p3_audit_file(bad_audit)
            raise AssertionError("Expected ValueError on secrets_remaining > 0")
        except ValueError:
            pass

        # 2. Clean P3 audit passes
        good_audit = root / "good_p3.json"
        good_audit.write_text(
            json.dumps({"privacy_level": "P3", "passed": True, "secrets_remaining": 0, "included_records": 120}),
            encoding="utf-8",
        )
        clean = verify_p3_audit_file(good_audit)
        for key, value in [("passed", "false"), ("privacy_level", "P1"),
                           ("secrets_remaining", False), ("included_records", True)]:
            bad_audit.write_text(json.dumps({**clean, key: value}), encoding="utf-8")
            try:
                verify_p3_audit_file(bad_audit)
            except ValueError:
                continue
            raise AssertionError(f"Accepted malformed P3 field {key}")

        # 3. Validate both notebook targets (SLM GGUF + Custom Embedding ONNX 768d)
        for target, model, expert in [
            ("slm_lora_gguf", "Qwen/Qwen2.5-Coder-1.5B-Instruct", "swal_rust_expert"),
            ("custom_embedding_onnx", "google/embeddinggemma", "swal_embed_768"),
        ]:
            nb = build_notebook(
                target=target,
                train_sha256=hashlib.sha256(b"sample").hexdigest(),
                run_id="run-test-01",
                base_model=model,
                expert_name=expert,
            )
            for key, bad in [("run_id", "../escape"), ("expert_name", "x'y"), ("base_model", "a/b\nc")]:
                params = dict(train_sha256="a"*64, target=target, run_id="run-test", base_model=model, expert_name=expert)
                params[key] = bad
                try:
                    build_notebook(**params)
                except ValueError:
                    pass
                else:
                    raise AssertionError(key)
            for cell in nb["cells"]:
                if cell["cell_type"] == "code":
                    code = "".join(line for line in cell["source"] if not line.startswith("!"))
                    compile(code, "studio-cell", "exec")
                    assert "trust_remote_code=True" not in code
                    assert "FINAL_LOSS = 0.0" not in code
            mount = "".join(nb["cells"][3]["source"])
            check = mount[mount.index("EXPECTED_SHA256 ="):mount.index("import tempfile")]
            dataset = root / "train.jsonl"
            dataset.write_bytes(b"sample")
            context = {"TRAIN_JSONL": str(dataset), "hashlib": hashlib}
            exec(check, context)
            dataset.write_bytes(b"modified")
            try:
                exec(check, context)
            except ValueError:
                pass
            else:
                raise AssertionError("Modified data accepted")
            assert nb["nbformat"] == 4
            assert len(nb["cells"]) == 6
            rendered = json.dumps(nb).lower()
            assert "a100" in rendered and "l4" in rendered and "t4" in rendered
            assert "artifact_manifest.json" in rendered
            for bad in FORBIDDEN_TOS_KEYWORDS:
                assert bad not in rendered, f"Forbidden ToS keyword '{bad}' found in {target} notebook"

    print("test_studio_notebook_gen: ALL PASSED (P3 fail-closed, GGUF+ONNX notebooks, ToS clean)")


if __name__ == "__main__":
    run_tests()
