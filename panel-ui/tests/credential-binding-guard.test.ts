import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

const SRC_ROOT = path.resolve(process.cwd(), "src");

/**
 * Minimal allowlist of modules permitted to construct auth headers or touch
 * credential storage directly. Every other module must go through
 * `authorizedFetch` / `buildAuthorizedWebSocketUrl` /
 * `buildAuthorizedEventSourceUrl` from `src/api/client.ts`.
 */
const ALLOWLIST: Record<string, string> = {
  "api/client.ts":
    "the single send-time primitive: resolves origin, binds/reads token, builds auth headers and WebSocket/SSE token URLs",
  "auth/AuthProvider.tsx":
    "owns the origin-bound refresh token (xavier.rt) and rejects legacy plain tokens",
  "auth/nodeIdentity.ts":
    "owns the node-identity session credential (bound to the genesis origin) and sends it via authorizedFetch",
  "features/training-studio/colabDriveClient.ts":
    "Google Drive OAuth bearer token for the fixed googleapis.com origin (external credential, passed in memory)",
};

function listSourceFiles(dir: string): string[] {
  const out: string[] = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      out.push(...listSourceFiles(full));
      continue;
    }
    if (!/\.(ts|tsx)$/.test(entry.name)) continue;
    if (/\.test\.(ts|tsx)$/.test(entry.name)) continue;
    if (/\.d\.ts$/.test(entry.name)) continue;
    out.push(full);
  }
  return out;
}

function stripComments(source: string): string {
  let out = "";
  let i = 0;
  let state: "code" | "sq" | "dq" | "tpl" | "line" | "block" = "code";
  while (i < source.length) {
    const c = source[i];
    const n = source[i + 1];
    if (state === "code") {
      if (c === "/" && n === "/") {
        state = "line";
        out += "  ";
        i += 2;
        continue;
      }
      if (c === "/" && n === "*") {
        state = "block";
        out += "  ";
        i += 2;
        continue;
      }
      if (c === "'") state = "sq";
      else if (c === '"') state = "dq";
      else if (c === "`") state = "tpl";
      out += c;
      i += 1;
      continue;
    }
    if (state === "line") {
      if (c === "\n") {
        state = "code";
        out += "\n";
      } else {
        out += " ";
      }
      i += 1;
      continue;
    }
    if (state === "block") {
      if (c === "*" && n === "/") {
        state = "code";
        out += "  ";
        i += 2;
      } else {
        out += c === "\n" ? "\n" : " ";
        i += 1;
      }
      continue;
    }
    // String states: preserve content, skip escaped characters.
    out += c;
    if (c === "\\" && i + 1 < source.length) {
      out += source[i + 1];
      i += 2;
      continue;
    }
    if (
      (state === "sq" && c === "'") ||
      (state === "dq" && c === '"') ||
      (state === "tpl" && c === "`")
    ) {
      state = "code";
    }
    i += 1;
  }
  return out;
}

interface Rule {
  name: string;
  pattern: RegExp;
}

const RULES: Rule[] = [
  {
    name: "X-Xavier-Token header literal",
    pattern: /["'`]X-Xavier-Token["'`]/,
  },
  {
    name: "Authorization header literal",
    pattern: /["'`]Authorization["'`]/,
  },
  {
    name: "Bearer credential construction",
    pattern: /\bBearer\s+\$\{|\bBearer\s+["'`]/,
  },
  {
    name: "token query parameter construction",
    pattern: /(?:[?&]token=|\btoken=\$\{|["'`]token=)/,
  },
  {
    name: "literal credential storage access",
    pattern:
      /(?:localStorage|sessionStorage)\s*\.\s*(?:getItem|setItem|removeItem)\s*\(\s*["'`](?:xavier\.rt|auth_token|xavier_token|xavier_desktop_token|xavier_api_token|swal_node_session_v1|auth-storage)/,
  },
  {
    name: "credential-named storage key access",
    pattern:
      /(?:localStorage|sessionStorage)\s*\.\s*(?:getItem|setItem|removeItem)\s*\(\s*[A-Za-z_$][\w$]*(?:TOKEN|AUTH|SESSION|CREDENTIAL|RT_KEY)[\w$]*/i,
  },
];

function lineNumberAt(source: string, index: number): number {
  return source.slice(0, index).split("\n").length;
}

describe("credential/origin binding guard", () => {
  const files = listSourceFiles(SRC_ROOT);

  it("scans a non-trivial number of source files", () => {
    expect(files.length).toBeGreaterThan(50);
  });

  it("only allowed primitive modules construct auth headers or read credential storage", () => {
    const violations: string[] = [];
    for (const file of files) {
      const rel = path.relative(SRC_ROOT, file).split(path.sep).join("/");
      if (ALLOWLIST[rel]) continue;
      const code = stripComments(fs.readFileSync(file, "utf8"));
      for (const rule of RULES) {
        const match = rule.pattern.exec(code);
        if (match) {
          violations.push(
            `${rel}:${lineNumberAt(code, match.index)} [${rule.name}] -> ${match[0]}`,
          );
        }
      }
    }
    expect(violations, `Direct credential handling outside the allowlist:\n${violations.join("\n")}`).toEqual([]);
  });

  it("has an explicit minimal allowlist whose entries exist", () => {
    const entries = Object.keys(ALLOWLIST);
    expect(entries.length).toBeLessThanOrEqual(4);
    for (const rel of entries) {
      expect(fs.existsSync(path.join(SRC_ROOT, rel))).toBe(true);
    }
  });
});
