#!/usr/bin/env python3
import os
import re
import subprocess
import sys

try:
    import tomllib as toml
except ImportError:
    try:
        import tomli as toml
    except ImportError:
        import toml

# XAVIER_* vars consumed outside src/ and crates/, constructed dynamically, or read in test_support/legacy paths.
EXTERNAL_CONSUMER_VARS = frozenset({
    "XAVIER_API_URL", "XAVIER_CODEGRAPH_PROBE_DEPTH", "XAVIER_HOME", "XAVIER_WEB_PROXY_TARGET",
    "XAVIER_MARKET_CURRENCY", "XAVIER_MARKET_IVN_QUORUM_RATIO", "XAVIER_MARKET_IVN_VALIDATORS_PER_REQUEST",
    "XAVIER_MARKET_LEGAL_TEXT_STATUS", "XAVIER_MARKET_LICENSES", "XAVIER_MARKET_SETTLEMENT",
    "XAVIER_GUARD_REAL_HOME", "XAVIER_SANDBOX_ROOT", "XAVIER_TEST_REAL_HOME",
    "XAVIER_MODEL", "XAVIER_EMBEDDING_PROVIDER", "XAVIER_KEYWORD_WEIGHT", "XAVIER_VECTOR_WEIGHT",
})

RUST_CALL_PATTERNS = (
    re.compile(r'\benv::(?:var_os|var)\s*\(\s*"(XAVIER_[A-Z0-9_]+)"'),
    re.compile(r'\b(?:option_env|env)!\s*\(\s*"(XAVIER_[A-Z0-9_]+)"'),
    re.compile(r'\btry_from_env\s*\(\s*"(XAVIER_[A-Z0-9_]+)"'),
    re.compile(r'\benv\s*=\s*"(XAVIER_[A-Z0-9_]+)"'),
    re.compile(r'\.env\s*\(\s*"(XAVIER_[A-Z0-9_]+)"'),
    re.compile(
        r'\b(?:[a-zA-Z0-9_]*env[a-zA-Z0-9_]*|set_if_absent|set_optional_if_absent'
        r'|lookup|text|read|num)\s*\(\s*(?:[^;{}]*?,\s*)?"(XAVIER_[A-Z0-9_]+)"'
    ),
    re.compile(r'\bconst\s+[A-Z0-9_]*ENV[A-Z0-9_]*\s*:\s*&str\s*=\s*"(XAVIER_[A-Z0-9_]+)"'),
    re.compile(r'\(\s*"[a-z][a-z0-9_.]+"\s*,\s*"(XAVIER_[A-Z0-9_|]+)"\s*\)'),
    re.compile(r'\bSome\s*\(\s*"(XAVIER_PRICE_[A-Z0-9_]+)"\s*\)'),
)

OTHER_PATTERNS = {
    ".sh": (re.compile(r'\$\{?(XAVIER_[A-Z0-9_]+)\b'), re.compile(r'\bexport\s+(XAVIER_[A-Z0-9_]+)=')),
    ".js": (re.compile(r'\bprocess\.env(?:\.(XAVIER_[A-Z0-9_]+)|\[["\'](XAVIER_[A-Z0-9_]+)["\']\])'),),
    ".py": (re.compile(r'\bos\.(?:environ(?:\.get)?\s*[\(\[]|getenv\s*\()\s*["\'](XAVIER_[A-Z0-9_]+)["\']'),),
}

_CFG_TEST_RE = re.compile(r'^\s*#\[cfg\s*\(\s*(?:test|all\s*\(\s*test\b)')


def is_test_file(relpath):
    parts = relpath.replace("\\", "/").split("/")
    name = parts[-1]
    return ("tests" in parts or "benches" in parts
            or name.endswith(("_tests.rs", "_test.rs")) or name == "test_support.rs")


def strip_rust_test_and_noncode(content):
    lines = content.splitlines(keepends=True)
    out, i = [], 0
    while i < len(lines):
        if _CFG_TEST_RE.match(lines[i]):
            i += 1
            while i < len(lines) and (not lines[i].strip() or lines[i].lstrip().startswith(("#[", "//"))):
                i += 1
            depth, started = 0, False
            while i < len(lines):
                code = re.sub(r'"(?:\\.|[^"\\])*"', '""', re.sub(r'//.*', '', lines[i]))
                if not started and ";" in code and ("{" not in code or code.index(";") < code.index("{")):
                    i += 1
                    break
                for ch in code:
                    if ch == "{":
                        depth, started = depth + 1, True
                    elif ch == "}":
                        depth -= 1
                i += 1
                if started and depth <= 0:
                    break
        else:
            out.append(lines[i])
            i += 1
    text = re.sub(r'/\*.*?\*/', '', "".join(out), flags=re.DOTALL)
    text = re.sub(r'//[^\n]*', '', text)
    text = re.sub(r'\bb"(?:\\.|[^"\\])*"', 'b""', text)
    return re.sub(r'\bbr(#*)"[\s\S]*?"\1', 'b""', text)


def extract_vars(content, ext):
    if ext == ".rs":
        content, patterns = strip_rust_test_and_noncode(content), RUST_CALL_PATTERNS
    else:
        patterns = OTHER_PATTERNS.get(ext, ())
    found = set()
    for pat in patterns:
        for match in pat.finditer(content):
            for group in match.groups():
                for var in (group.split("|") if group else ()):
                    if var.startswith("XAVIER_") and not var.endswith("_") and var != "XAVIER_":
                        found.add(var)
    return found


def scan_directories(directories):
    found = set()
    for directory in directories:
        if not os.path.isdir(directory):
            continue
        for root, _, files in os.walk(directory):
            for fname in files:
                ext = os.path.splitext(fname)[1]
                if ext not in (".rs", ".sh", ".js", ".py"):
                    continue
                path = os.path.join(root, fname)
                if ext == ".rs" and is_test_file(path):
                    continue
                with open(path, "r", encoding="utf-8") as f:
                    found.update(extract_vars(f.read(), ext))
    return found


def check_drift(codebase_vars, registry_vars, exempt_vars=EXTERNAL_CONSUMER_VARS):
    missing = codebase_vars - registry_vars
    stale = {v for v in registry_vars if v.startswith("XAVIER_")} - codebase_vars - set(exempt_vars)
    return missing, stale


def check():
    mode = "rb" if "tomllib" in sys.modules or "tomli" in sys.modules else "r"
    with open("docs/reference/env_vars.toml", mode) as f:
        data = toml.load(f)

    registry_vars = {v["name"] for v in data.get("variables", [])}
    missing, stale = check_drift(scan_directories(["src", "crates"]), registry_vars)

    if missing:
        print("Error: The following environment variables are found in code but missing from docs/reference/env_vars.toml:")
        for m in sorted(missing):
            print(f"  - {m}")
        sys.exit(1)
    if stale:
        print("Error: The following XAVIER_* entries in docs/reference/env_vars.toml have no detected runtime reader:")
        for s in sorted(stale):
            print(f"  - {s}")
        sys.exit(1)

    print("All environment variables are documented and in sync.")

    with open("docs/reference/ENV_VARS.md", "r", encoding="utf-8") as f:
        current_md = f.read()
    subprocess.run([sys.executable, "scripts/generate-env-docs.py"], check=True)
    with open("docs/reference/ENV_VARS.md", "r", encoding="utf-8") as f:
        expected_md = f.read()

    if current_md != expected_md:
        print("Error: docs/reference/ENV_VARS.md is out of date. Run scripts/generate-env-docs.py to update it.")
        sys.exit(1)
    print("ENV_VARS.md is up to date.")


if __name__ == "__main__":
    check()
