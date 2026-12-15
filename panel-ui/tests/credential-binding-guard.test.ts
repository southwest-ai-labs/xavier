import fs from "node:fs";
import path from "node:path";
import ts from "typescript";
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

/**
 * Documented allowlist of exported functions that return (or build a URL/string
 * carrying) a token/credential/secret. Any new such export must be added here
 * after review.
 */
const DOCUMENTED_TOKEN_RETURNING_FUNCTIONS: Record<string, string[]> = {
  "api/client.ts": [
    "bindTokenOrigin",
    "bindApiToken",
    "bindLocalDesktopToken",
    "clearApiTokenBinding",
    "isApiTokenValidForCurrentOrigin",
    "sanitizeTokenForCurrentOrigin",
    "resolveAuthorizedTokenForOrigin",
    "resolveAuthorizedTokenForPath",
    "buildAuthorizedWebSocketUrl",
    "buildAuthorizedEventSourceUrl",
  ],
  "auth/AuthProvider.tsx": [],
  // `performNodeLogin` returns the node session (including its token) and
  // `getSavedNodeSession` is the documented safe projection without the token.
  "auth/nodeIdentity.ts": ["performNodeLogin", "getSavedNodeSession"],
  "features/training-studio/colabDriveClient.ts": [],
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

const TOKEN_RETURN_PATTERN = /token|credential|secret/i;

interface ModuleExportInfo {
  names: string[];
  hasExportStar: boolean;
  tokenReturningFunctions: string[];
}

const GUARD_COMPILER_OPTIONS: ts.CompilerOptions = {
  target: ts.ScriptTarget.ES2021,
  module: ts.ModuleKind.ESNext,
  moduleResolution: ts.ModuleResolutionKind.NodeJs,
  jsx: ts.JsxEmit.ReactJSX,
  allowJs: false,
  skipLibCheck: true,
  noEmit: true,
  strict: false,
  esModuleInterop: true,
  allowSyntheticDefaultImports: true,
};

const guardPrograms = new Map<string, ts.Program>();

function getGuardProgram(fullPath: string): ts.Program {
  let program = guardPrograms.get(fullPath);
  if (!program) {
    program = ts.createProgram({
      rootNames: [fullPath],
      options: GUARD_COMPILER_OPTIONS,
    });
    guardPrograms.set(fullPath, program);
  }
  return program;
}

/**
 * Enumerate the real exports of a module through a TypeScript program and
 * type checker. This resolves aliases (`export { x as y }`), default exports,
 * expression-bodied arrows and indirect returns through local variables.
 * Flags `export *` (including `export * as ns`) and every exported function
 * that returns or is named as a token/credential/secret.
 */
function analyzeModuleExports(
  relOrFull: string,
  rootDir: string = SRC_ROOT,
): ModuleExportInfo {
  const full = path.isAbsolute(relOrFull)
    ? relOrFull
    : path.join(rootDir, relOrFull);
  const program = getGuardProgram(full);
  const sourceFile = program.getSourceFile(full);
  if (!sourceFile) {
    throw new Error(`expected source file not found: ${full}`);
  }
  const checker = program.getTypeChecker();
  const names = new Set<string>();
  const tokenReturning = new Set<string>();
  let hasExportStar = false;

  for (const stmt of sourceFile.statements) {
    if (ts.isExportDeclaration(stmt)) {
      if (!stmt.exportClause || ts.isNamespaceExport(stmt.exportClause)) {
        hasExportStar = true;
      }
    }
  }

  const resolveAlias = (symbol: ts.Symbol): ts.Symbol => {
    let current = symbol;
    const seen = new Set<ts.Symbol>();
    while (current.flags & ts.SymbolFlags.Alias) {
      if (seen.has(current)) break;
      seen.add(current);
      const next = checker.getAliasedSymbol(current);
      if (!next || next === current) break;
      current = next;
    }
    return current;
  };

  const expressionIsTokenish = (
    expr: ts.Expression,
    seen: Set<ts.Symbol> = new Set(),
  ): boolean => {
    const text = stripComments(expr.getText(expr.getSourceFile()));
    if (TOKEN_RETURN_PATTERN.test(text)) return true;
    if (ts.isIdentifier(expr)) {
      let sym = checker.getSymbolAtLocation(expr);
      if (!sym) return false;
      sym = resolveAlias(sym);
      if (seen.has(sym)) return false;
      seen.add(sym);
      if (TOKEN_RETURN_PATTERN.test(sym.getName())) return true;
      for (const decl of sym.getDeclarations() ?? []) {
        if (ts.isVariableDeclaration(decl) && decl.initializer) {
          if (expressionIsTokenish(decl.initializer, seen)) return true;
        } else if (ts.isBindingElement(decl) && decl.initializer) {
          if (expressionIsTokenish(decl.initializer, seen)) return true;
        }
      }
      return false;
    }
    if (
      ts.isParenthesizedExpression(expr) ||
      ts.isAsExpression(expr) ||
      ts.isTypeAssertionExpression(expr) ||
      ts.isNonNullExpression(expr) ||
      ts.isSatisfiesExpression(expr)
    ) {
      return expressionIsTokenish(expr.expression, seen);
    }
    if (ts.isCallExpression(expr)) {
      const sym = checker.getSymbolAtLocation(expr.expression);
      if (sym) {
        const resolved = resolveAlias(sym);
        if (TOKEN_RETURN_PATTERN.test(resolved.getName())) return true;
      }
      return expr.arguments.some((arg) => expressionIsTokenish(arg, seen));
    }
    if (ts.isConditionalExpression(expr)) {
      return (
        expressionIsTokenish(expr.whenTrue, seen) ||
        expressionIsTokenish(expr.whenFalse, seen)
      );
    }
    if (ts.isBinaryExpression(expr)) {
      return (
        expressionIsTokenish(expr.left, seen) ||
        expressionIsTokenish(expr.right, seen)
      );
    }
    if (ts.isTemplateExpression(expr)) {
      return expr.templateSpans.some((span) =>
        expressionIsTokenish(span.expression, seen),
      );
    }
    if (ts.isPropertyAccessExpression(expr)) {
      return expressionIsTokenish(expr.expression, seen);
    }
    return false;
  };

  const bodyReturnsTokenish = (
    fn: ts.FunctionLikeDeclaration,
  ): boolean => {
    const body = fn.body;
    if (!body) return false;
    if (!ts.isBlock(body)) {
      return expressionIsTokenish(body);
    }
    let found = false;
    const visit = (node: ts.Node) => {
      if (found) return;
      if (ts.isReturnStatement(node) && node.expression) {
        if (expressionIsTokenish(node.expression)) {
          found = true;
          return;
        }
      }
      ts.forEachChild(node, visit);
    };
    visit(body);
    return found;
  };

  const moduleSymbol = checker.getSymbolAtLocation(sourceFile);
  if (!moduleSymbol) {
    return {
      names: [],
      hasExportStar,
      tokenReturningFunctions: [],
    };
  }

  const inspectExport = (exportName: string, exportSymbol: ts.Symbol) => {
    const target = resolveAlias(exportSymbol);
    let flagged = false;
    const seenSymbols = new Set<ts.Symbol>();

    const nameIsTokenish = (resolvedName: string) =>
      TOKEN_RETURN_PATTERN.test(exportName) ||
      TOKEN_RETURN_PATTERN.test(resolvedName);

    const inspectCallable = (
      fn: ts.FunctionLikeDeclaration,
      resolvedName: string,
    ): boolean => {
      if (nameIsTokenish(resolvedName)) return true;
      if (fn.type && TOKEN_RETURN_PATTERN.test(fn.type.getText())) return true;
      const signature = checker.getSignatureFromDeclaration(fn);
      if (
        signature &&
        TOKEN_RETURN_PATTERN.test(checker.typeToString(signature.getReturnType()))
      ) {
        return true;
      }
      return bodyReturnsTokenish(fn);
    };

    const inspectSymbol = (symbol: ts.Symbol, depth: number) => {
      if (flagged || depth > 8) return;
      const resolved = resolveAlias(symbol);
      if (seenSymbols.has(resolved)) return;
      seenSymbols.add(resolved);
      const resolvedName = resolved.getName();
      for (const decl of resolved.getDeclarations() ?? []) {
        // Only inspect declarations owned by the module itself. Re-exports of
        // helpers from other modules (e.g. WebAuthn PRF helpers) are covered
        // where they are defined, not by textual false positives on words like
        // "PublicKeyCredential".
        if (decl.getSourceFile() !== sourceFile) continue;
        if (ts.isFunctionDeclaration(decl) || ts.isMethodDeclaration(decl)) {
          if (inspectCallable(decl, resolvedName)) {
            flagged = true;
            return;
          }
        } else if (ts.isVariableDeclaration(decl)) {
          const init = decl.initializer;
          if (!init) continue;
          if (ts.isArrowFunction(init) || ts.isFunctionExpression(init)) {
            if (
              inspectCallable(init, resolvedName) ||
              (ts.isIdentifier(decl.name) &&
                TOKEN_RETURN_PATTERN.test(decl.name.text))
            ) {
              flagged = true;
              return;
            }
          } else if (ts.isIdentifier(init)) {
            const initSymbol = checker.getSymbolAtLocation(init);
            if (initSymbol) {
              inspectSymbol(initSymbol, depth + 1);
              if (flagged) return;
            }
          }
        } else if (ts.isExportAssignment(decl)) {
          const expr = decl.expression;
          if (ts.isArrowFunction(expr) || ts.isFunctionExpression(expr)) {
            if (inspectCallable(expr, resolvedName)) {
              flagged = true;
              return;
            }
          } else if (ts.isIdentifier(expr)) {
            const exprSymbol = checker.getSymbolAtLocation(expr);
            if (exprSymbol) {
              inspectSymbol(exprSymbol, depth + 1);
              if (flagged) return;
            }
          }
        }
      }
    };

    inspectSymbol(target, 0);
    if (flagged) tokenReturning.add(exportName);
  };

  for (const symbol of checker.getExportsOfModule(moduleSymbol)) {
    const exportName = symbol.getName();
    names.add(exportName);
    inspectExport(exportName, symbol);
  }

  return {
    names: [...names].sort(),
    hasExportStar,
    tokenReturningFunctions: [...tokenReturning].sort(),
  };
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
      const { names: exported } = analyzeModuleExports(rel);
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

  it("allowlisted modules never use export * and document every token-returning exported function", () => {
    expect(
      Object.keys(DOCUMENTED_TOKEN_RETURNING_FUNCTIONS).sort(),
    ).toEqual(Object.keys(ALLOWLIST).sort());
    for (const rel of Object.keys(ALLOWLIST)) {
      const info = analyzeModuleExports(rel);
      expect(info.hasExportStar, `${rel} must not use export *`).toBe(false);
      const documented = DOCUMENTED_TOKEN_RETURNING_FUNCTIONS[rel] ?? [];
      const unexpected = info.tokenReturningFunctions.filter(
        (fn) => !documented.includes(fn),
      );
      expect(
        unexpected,
        `${rel} exports undocumented token-returning functions`,
      ).toEqual([]);
    }
  });

  describe("negative fixtures for missed export forms", () => {
    const FIXTURES = path.resolve(
      process.cwd(),
      "tests/fixtures/credential-guard",
    );

    it("catches a token-returning function exported through an alias", () => {
      const info = analyzeModuleExports(path.join(FIXTURES, "alias.ts"));
      expect(info.tokenReturningFunctions).toContain("harmlessAlias");
    });

    it("catches a token-returning default export", () => {
      const info = analyzeModuleExports(
        path.join(FIXTURES, "default-export.ts"),
      );
      expect(info.tokenReturningFunctions).toContain("default");
    });

    it("catches an expression-bodied arrow returning a token", () => {
      const info = analyzeModuleExports(
        path.join(FIXTURES, "expression-arrow.ts"),
      );
      expect(info.tokenReturningFunctions).toContain("harmlessArrow");
    });

    it("catches an indirect token return via a local variable", () => {
      const info = analyzeModuleExports(
        path.join(FIXTURES, "indirect-return.ts"),
      );
      expect(info.tokenReturningFunctions).toContain("harmlessIndirect");
    });
  });
});
