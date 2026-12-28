import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { scanFileContent } from "../scripts/check-focus-outlines.mjs";

const PANEL_UI_ROOT = path.resolve(__dirname, "..");

describe("Focus Outline Lint Guard", () => {
  it("passes with zero violations across all 9 remediated component files and src/index.css", () => {
    const remediatedFiles = [
      "src/index.css",
      "src/auth/LoginPage.tsx",
      "src/components/ColabAuthButton.tsx",
      "src/components/Mesh/FamilyHealthRecords.tsx",
      "src/components/MessagingConfigModal.tsx",
      "src/components/RoadmapGraphView.tsx",
      "src/components/Telecom/AgentResponderSelect.tsx",
      "src/pages/Settings/Appearance.tsx",
      "src/pages/Settings/Providers.tsx",
      "src/pages/Settings/Security.tsx",
    ];

    for (const relPath of remediatedFiles) {
      const content = fs.readFileSync(path.join(PANEL_UI_ROOT, relPath), "utf8");
      expect(scanFileContent(relPath, content)).toEqual([]);
    }
  });

  it("rejects bare outline-none, focus:outline-none, and CSS outline: none", () => {
    const tsxViolations = scanFileContent(
      "src/components/BadButton.tsx",
      [
        `export function Bad() {`,
        `  return (`,
        `    <>`,
        `      <button className="px-3 py-1 outline-none">A</button>`,
        `      <button className="px-3 py-1 focus:outline-none">B</button>`,
        `    </>`,
        `  );`,
        `}`,
      ].join("\n"),
    );
    expect(tsxViolations).toHaveLength(2);
    expect(tsxViolations.map((v: { rule: string }) => v.rule)).toEqual([
      "bare-outline-none",
      "bare-outline-none",
    ]);

    const cssViolations = scanFileContent(
      "src/bad.css",
      `.btn:focus { outline: none; }`,
    );
    expect(cssViolations).toHaveLength(1);
    expect(cssViolations[0].rule).toBe("bare-css-outline-none");
  });

  it("allows outline-none when paired with a replacement focus indicator", () => {
    const compensated = [
      `<input className="border outline-none focus:border-[var(--border-focus)]" />`,
      `<button className="focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]" />`,
      `<button className="focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--border-focus)]" />`,
    ].join("\n");
    expect(scanFileContent("src/components/GoodControls.tsx", compensated)).toEqual([]);
  });
});
