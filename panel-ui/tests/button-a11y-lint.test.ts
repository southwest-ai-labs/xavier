import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { scanFileContent } from "../scripts/check-button-a11y.mjs";

const PANEL_UI_ROOT = path.resolve(__dirname, "..");

describe("Button Accessibility Lint Guard", () => {
	it("passes with zero violations on primitives and all migrated files", () => {
		const migratedFiles = [
			"src/components/ui/IconButton.tsx",
			"src/components/ui/Switch.tsx",
			"src/pages/Settings/LeasesPage.tsx",
			"src/components/LeaseCard.tsx",
			"src/components/MeshConfig.tsx",
			"src/components/PureRag/PureRagDetailCard.tsx",
			"src/components/PureRag/PureRagTopSearchBar.tsx",
			"src/components/Telecom/FileSandboxModal.tsx",
			"src/maloca/components/IntrospectionTab.tsx",
			"src/components/AppSidebar.tsx",
		];
		for (const relPath of migratedFiles) {
			const content = fs.readFileSync(path.join(PANEL_UI_ROOT, relPath), "utf8");
			expect(scanFileContent(relPath, content)).toEqual([]);
		}
	});

	it("rejects unlabeled icon-only, title-only, ternary-icon, and decorative-only buttons", () => {
		const fixture = `export function BadButtons({ copied, onClick }: { copied: boolean; onClick: () => void }) {
  return (
    <div>
      <button onClick={onClick}><Trash2 className='w-4 h-4' /></button>
      <button onClick={onClick} title='Refresh'><RefreshCw /></button>
      <button onClick={onClick}>{copied ? <Check /> : <Copy />}</button>
      <button type='button' onClick={onClick}><div className='thumb' /></button>
      <button aria-label='' onClick={onClick}><X /></button>
    </div>
  );
}`;
		const violations = scanFileContent("src/components/BadButtons.tsx", fixture);
		expect(violations.map((v: { line: number }) => v.line)).toEqual([4, 5, 6, 7, 8]);
	});

	it("allows buttons with aria-label, aria-labelledby, spread props, visible text, or IconButton", () => {
		const fixture = `export function GoodButtons({ onClick, ...props }: { onClick: () => void }) {
  return (
    <div>
      <button type='button' aria-label='Close' onClick={onClick}><X aria-hidden='true' /></button>
      <button type='button' aria-labelledby='lbl-1' onClick={onClick}><div aria-hidden='true' /></button>
      <button type='button' {...props}><span aria-hidden='true' /></button>
      <button type='button' onClick={onClick}><Save aria-hidden='true' /><span>Save</span></button>
      <IconButton aria-label='Delete item' onClick={onClick}><Trash2 aria-hidden='true' /></IconButton>
    </div>
  );
}`;
		expect(scanFileContent("src/components/GoodButtons.tsx", fixture)).toEqual([]);
	});
});
