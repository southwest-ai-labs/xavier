import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { scanFileContent } from "../scripts/check-theme-tokens.mjs";

const PANEL_UI_ROOT = path.resolve(__dirname, "..");

describe("Theme Token Lint Guard", () => {
  it("passes with zero violations on all migrated core surfaces", () => {
    const migratedFiles = [
      "src/index.css",
      "src/components/TopStatusBar.tsx",
      "src/components/ChatHistory.tsx",
      "src/components/InputArea.tsx",
      "src/auth/LoginPage.tsx",
      "src/components/PasswordInput.tsx",
      "src/components/TwoFactorInput.tsx",
    ];

    for (const relPath of migratedFiles) {
      const content = fs.readFileSync(path.join(PANEL_UI_ROOT, relPath), "utf8");
      expect(scanFileContent(relPath, content)).toEqual([]);
    }
  });

  it("rejects raw #39ff14 and hardcoded dark backgrounds in migrated components", () => {
    const violations = scanFileContent(
      "src/components/TopStatusBar.tsx",
      `export function Pill() { return <div className="bg-[#0a0a0a]/80 text-[#39ff14]">ok</div>; }`,
    );
    expect(violations).toHaveLength(2);
    expect(violations.map((v: { rule: string }) => v.rule)).toEqual([
      "raw-neon-green",
      "hardcoded-dark-bg",
    ]);

    const loginViolations = scanFileContent(
      "src/auth/LoginPage.tsx",
      `<div className="bg-[#050505]"><div className="bg-black/60" /></div>`,
    );
    expect(loginViolations).toHaveLength(2);
  });

  it("allows #39ff14 in tokens.ts and inside .cyberpunk blocks in src/index.css, but rejects outside .cyberpunk", () => {
    expect(
      scanFileContent("src/lib/theme/tokens.ts", `accent: "#39ff14", background: "#050505"`),
    ).toEqual([]);

    const css = [
      ".cyberpunk {",
      "  --background: #050505;",
      "  --accent: #39ff14;",
      "}",
      ".central-btn {",
      "  background: #050505;",
      "  color: #39ff14;",
      "}",
    ].join("\n");

    const cssViolations = scanFileContent("src/index.css", css);
    expect(cssViolations).toHaveLength(2);
    expect(cssViolations.map((v: { line: number }) => v.line)).toEqual([6, 7]);
  });
});
