import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";

const SRC_ROOT = path.resolve(process.cwd(), "src");

/**
 * Minimal allowlist of modules permitted to construct auth headers or touch
 * credential storage directly. Every other module must go through
 * `authorizedFetch` / `buildAuthorizedWebSocketUrl` /
 * `buildAuthorizedEventSourceUrl` from `src/api/client.ts`.
 *
 * Keep this list at most 4 entries.
 */
const ALLOWLIST: Record<string, string> = {
  "api/client.ts":
    "the single send-time primitive: resolves origin, binds/reads token only with provenance, builds auth headers and WebSocket/SSE token URLs",
  "auth/AuthProvider.tsx":
    "owns the origin-bound refresh token (xavier.rt) and rejects legacy plain tokens",
  "auth/nodeIdentity.ts":
    "owns the node-identity session credential (bound to the genesis origin) and sends it via authorizedFetch",
  "features/training-studio/colabDriveClient.ts":
    "Google Drive OAuth bearer token for the fixed googleapis.com origin (external credential, passed in memory)",
};

/**
 * Documented exported credential-adjacent surface for each allowlisted module.
 * Any new export whose name mentions token/credential/secret must be added
 * here; raw token getter names (e.g. getBoundApiToken) are rejected outright.
 */
const DOCUMENTED_TOKEN_EXPORTS: Record<string, string[]> = {
  "api/client.ts": [
    "BoundApiToken",
    "TokenResolutionOptions",
    "bindTokenOrigin",
    "bindApiToken",
    "bindLocalDesktopToken",
    "clearApiTokenBinding",
    "isApiTokenValidForCurrentOrigin",
    "sanitizeTokenForCurrentOrigin",
    "resolveAuthorizedTokenForOrigin",
    "resolveAuthorizedTokenForPath",
  ],
  "auth/AuthProvider.tsx": [],
  "auth/nodeIdentity.ts": [],
  "features/training-studio/colabDriveClient.ts": ["DriveAuthToken"],
};

const RAW_TOKEN_GETTER =
  /^(?:get|read|load|peek|dump|retrieve|export|obtain|return).*(?:token|credential|secret)/i;

const HEADER_NAME =
  /(?<![a-z0-9_])(?:authorization|x-xavier-token)(?![a-z0-9_])/i;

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

function lineNumberAt(source: string, index: number): number {
  return source.slice(0, Math.max(0, index)).split("\n").length;
}

interface LiteralPiece {
  value: string;
  start: number;
  end: number;
}

function decodeEscape(source: string, index: number): { text: string; next: number } {
  const n = source[index + 1];
  if (n === undefined) return { text: "", next: index + 1 };
  if (n === "x") {
    const hex = source.slice(index + 2, index + 4);
    if (/^[0-9a-fA-F]{2}$/.test(hex)) {
      return { text: String.fromCharCode(parseInt(hex, 16)), next: index + 4 };
    }
  }
  if (n === "u") {
    if (source[index + 2] === "{") {
      const close = source.indexOf("}", index + 3);
      if (close > 0) {
        const hex = source.slice(index + 3, close);
        if (/^[0-9a-fA-F]+$/.test(hex)) {
          return {
            text: String.fromCodePoint(parseInt(hex, 16)),
            next: close + 1,
          };
        }
      }
    }
    const hex = source.slice(index + 2, index + 6);
    if (/^[0-9a-fA-F]{4}$/.test(hex)) {
      return { text: String.fromCharCode(parseInt(hex, 16)), next: index + 6 };
    }
  }
  return { text: n, next: index + 2 };
}

function extractStringPieces(source: string): LiteralPiece[] {
  const pieces: LiteralPiece[] = [];
  let i = 0;
  while (i < source.length) {
    const quote = source[i];
    if (quote !== '"' && quote !== "'" && quote !== "`") {
      i += 1;
      continue;
    }
    let j = i + 1;
    let value = "";
    let closed = false;
    while (j < source.length) {
      const c = source[j];
      if (c === "\\") {
        const decoded = decodeEscape(source, j);
        value += decoded.text;
        j = decoded.next;
        continue;
      }
      if (c === quote) {
        closed = true;
        j += 1;
        break;
      }
      if (quote !== "`" && (c === "\n" || c === "\r")) {
        break;
      }
      value += c;
      j += 1;
    }
    if (closed) {
      pieces.push({
        value:
          quote === "`"
            ? value.replace(/\$\{|\}/g, "").replace(/["'`]/g, "")
            : value,
        start: i,
        end: j,
      });
      i = j;
      continue;
    }
    i += 1;
  }
  return pieces;
}

function isCombiningGap(gap: string): boolean {
  if (gap.length === 0) return true;
  const withoutWords = gap.replace(/(?:join|concat|String\.raw)/g, "");
  return !/[^+\-[\].,()\s]/.test(withoutWords);
}

/** Values that could be assembled from adjacent string fragments/templates/join calls. */
function constructedStringCandidates(source: string): string[] {
  const pieces = extractStringPieces(source);
  const candidates: string[] = [];
  let run = "";
  let prevEnd: number | null = null;
  let runStart = 0;
  for (const piece of pieces) {
    if (prevEnd !== null) {
      const gap = source.slice(prevEnd, piece.start);
      if (isCombiningGap(gap)) {
        run += piece.value;
      } else {
        candidates.push(run);
        run = piece.value;
        runStart = piece.start;
      }
    } else {
      run = piece.value;
      runStart = piece.start;
    }
    prevEnd = piece.end;
    void runStart;
  }
  if (prevEnd !== null) candidates.push(run);

  // Computed from character codes / base64 literals.
  for (const match of source.matchAll(/String\.fromCharCode\s*\(([^()]*)\)/g)) {
    const args = match[1].split(",").map((arg) => arg.trim());
    if (
      args.length > 0 &&
      args.every((arg) => /^(?:0x[0-9a-fA-F]+|\d+)$/.test(arg))
    ) {
      candidates.push(String.fromCharCode(...args.map(Number)));
    }
  }
  for (const match of source.matchAll(
    /\b(?:atob|Buffer\.from)\s*\(\s*["']([A-Za-z0-9+/=]+)["']/g,
  )) {
    try {
      candidates.push(Buffer.from(match[1], "base64").toString("utf8"));
    } catch {
      // ignore malformed base64 literal
    }
  }
  return candidates;
}

function extractExportedNames(source: string): string[] {
  const names = new Set<string>();
  const code = stripComments(source);
  for (const match of code.matchAll(
    /\bexport\s+(?:async\s+)?(?:function|const|let|var|class|interface|type|enum)\s+([A-Za-z_$][\w$]*)/g,
  )) {
    names.add(match[1]);
  }
  for (const match of code.matchAll(/\bexport\s+(?:type\s+)?\{([^}]*)\}/g)) {
    for (const part of match[1].split(",")) {
      const cleaned = part
        .replace(/^\s*type\s+/, "")
        .trim()
        .split(/\s+as\s+/);
      const exported = (cleaned[1] ?? cleaned[0] ?? "").trim();
      if (exported) names.add(exported);
    }
  }
  if (/\bexport\s+default\b/.test(code)) names.add("default");
  return [...names].sort();
}

interface Rule {
  name: string;
  pattern: RegExp;
}

const RULES: Rule[] = [
  {
    name: "credential header name in any case (anywhere)",
    pattern: /(?<![a-z0-9_])(?:authorization|x-xavier-token)(?![a-z0-9_])/i,
  },
  {
    name: "X-Xavier-Token header literal",
    pattern: /["'`]X-Xavier-Token["'`]/i,
  },
  {
    name: "Authorization header literal",
    pattern: /["'`]Authorization["'`]/i,
  },
  {
    name: "Bearer credential construction",
    pattern: /\bBearer\s+\$\{|\bBearer\s+["'`]/i,
  },
  {
    name: "token query parameter construction",
    pattern: /(?:[?&]token=|\btoken=\$\{|["'`]token=)/i,
  },
  {
    name: "literal credential storage access",
    pattern:
      /(?:localStorage|sessionStorage)\s*\.\s*(?:getItem|setItem|removeItem)\s*\(\s*["'`](?:xavier\.rt|auth_token|xavier_token|xavier_desktop_token|xavier_api_token|swal_node_session_v1|auth-storage)/i,
  },
  {
    name: "credential-named storage key access",
    pattern:
      /(?:localStorage|sessionStorage)\s*\.\s*(?:getItem|setItem|removeItem)\s*\(\s*[A-Za-z_$][\w$]*(?:TOKEN|AUTH|SESSION|CREDENTIAL|RT_KEY)[\w$]*/i,
  },
];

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
      const raw = fs.readFileSync(file, "utf8");
      const code = stripComments(raw);
      for (const rule of RULES) {
        const match = rule.pattern.exec(raw);
        if (match) {
          violations.push(
            `${rel}:${lineNumberAt(raw, match.index)} [${rule.name}] -> ${match[0]}`,
          );
        }
      }
      for (const candidate of constructedStringCandidates(code)) {
        if (HEADER_NAME.test(candidate)) {
          violations.push(
            `${rel} [constructed/encoded credential header name] -> ${candidate}`,
          );
        }
      }
    }
    expect(
      violations,
      `Direct credential handling outside the allowlist:\n${violations.join("\n")}`,
    ).toEqual([]);
  });

  it("has an explicit minimal allowlist whose entries exist and documented token exports are complete", () => {
    const entries = Object.keys(ALLOWLIST);
    expect(entries.length).toBeLessThanOrEqual(4);
    expect(Object.keys(DOCUMENTED_TOKEN_EXPORTS).sort()).toEqual([...entries].sort());
    for (const rel of entries) {
      const full = path.join(SRC_ROOT, rel);
      expect(fs.existsSync(full)).toBe(true);
      const exported = extractExportedNames(fs.readFileSync(full, "utf8"));
      for (const name of exported) {
        // A raw token getter is never allowed to leave an allowlisted module.
        expect(
          RAW_TOKEN_GETTER.test(name),
          `${rel} must not export raw token getter ${name}`,
        ).toBe(false);
      }
      const tokenExports = exported.filter((name) =>
        /token|credential|secret/i.test(name),
      );
      expect(tokenExports).toEqual([...DOCUMENTED_TOKEN_EXPORTS[rel]].sort());
    }
  });
});
