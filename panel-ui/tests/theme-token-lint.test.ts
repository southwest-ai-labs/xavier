import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import {
  contrastRatio,
  scanFileContent,
  validateThemeTokens,
} from "../scripts/check-theme-tokens.mjs";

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
      "src/pages/Settings/Appearance.tsx",
      "src/components/ConfigModal.tsx",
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

  it("rejects low-opacity text utilities across all files including legacy baseline files", () => {
    const violations = scanFileContent(
      "src/components/XavierLandingView.tsx",
      `<span className="text-white/40">A</span><p className="text-foreground/45">B</p><div className="text-[var(--foreground)]/50">C</div>`,
    );
    expect(violations).toHaveLength(3);
    expect(violations.map((v: { rule: string }) => v.rule)).toEqual([
      "low-opacity-text-white",
      "low-opacity-text-foreground",
      "low-opacity-text-foreground",
    ]);
  });

  it("validates WCAG 2.2 AA contrast ratios and CSS/TS token parity for all themes", () => {
    const css = fs.readFileSync(path.join(PANEL_UI_ROOT, "src/index.css"), "utf8");
    const ts = fs.readFileSync(path.join(PANEL_UI_ROOT, "src/lib/theme/tokens.ts"), "utf8");

    expect(validateThemeTokens(css, ts)).toEqual([]);

    // Spot-check key contrast ratios
    expect(contrastRatio("#ffffff", "#2563eb")).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio("#60a5fa", "#212328")).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio("#9499a6", "#212328")).toBeGreaterThanOrEqual(4.5);
    expect(contrastRatio("#6f7480", "#212328")).toBeGreaterThanOrEqual(3.0);
    expect(contrastRatio("rgba(57, 255, 20, 0.48)", "#141414")).toBeGreaterThanOrEqual(3.0);
  });

  it("detects token drift and failing contrast pairs", () => {
    const css = fs.readFileSync(path.join(PANEL_UI_ROOT, "src/index.css"), "utf8");
    const ts = fs.readFileSync(path.join(PANEL_UI_ROOT, "src/lib/theme/tokens.ts"), "utf8");

    // Simulate token drift in tokens.ts
    const driftedTs = ts.replace('foregroundMuted: "#9499a6"', 'foregroundMuted: "#8c909b"');
    const driftViolations = validateThemeTokens(css, driftedTs);
    expect(driftViolations.some((v: { rule: string }) => v.rule === "theme-token-drift")).toBe(
      true,
    );

    // Simulate failing contrast pair (#3b82f6 accent with #ffffff foreground = 3.68:1)
    const failingCss = css.replace("--accent: #2563eb;", "--accent: #3b82f6;");
    const failingTs = ts.replace('accent: "#2563eb"', 'accent: "#3b82f6"');
    const contrastViolations = validateThemeTokens(failingCss, failingTs);
    expect(
      contrastViolations.some(
        (v: { rule: string; match: string }) =>
          v.rule === "wcag-text-contrast" && v.match === "studio-dark:--accent-foreground on --accent",
      ),
    ).toBe(true);
  });
});
