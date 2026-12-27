import fs from "node:fs";
import path from "node:path";
import { describe, expect, it } from "vitest";
import { scanFileContent } from "../scripts/check-button-a11y.mjs";

const PANEL_UI_ROOT = path.resolve(__dirname, "..");

describe("Button Accessibility Lint Guard", () => {
	it("passes with zero violations on all migrated files", () => {
		const migratedFiles = [
			"src/components/ui/IconButton.tsx",
			"src/pages/Settings/LeasesPage.tsx",
			"src/components/LeaseCard.tsx",
			"src/components/DraggableWidget.tsx",
			"src/components/MeshConfig.tsx",
			"src/components/MessagingConfigModal.tsx",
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
		const fixture = [
			"export function BadButtons({ copied, onClick }: { copied: boolean; onClick: () => void }) {",
			"  return (",
			"    <div>",
			"      <button onClick={onClick}><Trash2 className='w-4 h-4' /></button>",
			"      <button onClick={onClick} title='Refresh'><RefreshCw /></button>",
			"      <button onClick={onClick}>{copied ? <Check /> : <Copy />}</button>",
			"      <button type='button' onClick={onClick}><div className='thumb' /></button>",
			"      <button aria-label='' onClick={onClick}><X /></button>",
			"    </div>",
			"  );",
			"}",
		].join("\n");

		const violations = scanFileContent("src/components/BadButtons.tsx", fixture);
		expect(violations).toHaveLength(5);
		expect(violations.map((v: { line: number }) => v.line)).toEqual([
			4, 5, 6, 7, 8,
		]);
	});

	it("allows buttons with aria-label, aria-labelledby, visible text, or IconButton", () => {
		const fixture = [
			"export function GoodButtons({ onClick }: { onClick: () => void }) {",
			"  return (",
			"    <div>",
			"      <button type='button' aria-label='Close' onClick={onClick}><X aria-hidden='true' /></button>",
			"      <button type='button' aria-labelledby='lbl-1' onClick={onClick}><div aria-hidden='true' /></button>",
			"      <button type='button' onClick={onClick}><Save aria-hidden='true' /><span>Save</span></button>",
			"      <IconButton label='Delete item' onClick={onClick}><Trash2 /></IconButton>",
			"    </div>",
			"  );",
			"}",
		].join("\n");

		expect(scanFileContent("src/components/GoodButtons.tsx", fixture)).toEqual(
			[],
		);
	});
});
