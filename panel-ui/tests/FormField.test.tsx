import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { CreateNetworkWizard } from "../src/components/Mesh/CreateNetworkWizard";
import { PasswordInput } from "../src/components/PasswordInput";
import { PureRagFilterSidebar } from "../src/components/PureRag/PureRagFilterSidebar";
import { PureRagTopSearchBar } from "../src/components/PureRag/PureRagTopSearchBar";
import { TwoFactorInput } from "../src/components/TwoFactorInput";
import { FormField } from "../src/components/ui/FormField";

afterEach(cleanup);

describe("FormField", () => {
	it("associates label and control via React useId() when id is omitted", () => {
		render(<FormField label="Workspace Name"><input type="text" /></FormField>);
		const input = screen.getByLabelText("Workspace Name");
		expect(input.tagName).toBe("INPUT");
		expect(input.id).toBeTruthy();
		expect(document.querySelector(`label[for="${CSS.escape(input.id)}"]`)?.textContent).toBe("Workspace Name");
	});

	it("preserves explicit id override", () => {
		render(<FormField id="edit-node-label" label="Label"><input type="text" id="edit-node-label" /></FormField>);
		expect(screen.getByLabelText("Label").id).toBe("edit-node-label");
	});

	it("supports srOnlyLabel for compact search and chat inputs", () => {
		render(<FormField label="Search memories" srOnlyLabel><input type="text" placeholder="Search..." /></FormField>);
		const input = screen.getByLabelText("Search memories");
		expect(document.querySelector(`label[for="${CSS.escape(input.id)}"]`)?.className).toContain("sr-only");
	});

	it("supports render-prop children for wrapped inputs", () => {
		render(<FormField label="Target Node ID">{(id) => <div><input id={id} type="text" /><button type="button">Load</button></div>}</FormField>);
		const input = screen.getByLabelText("Target Node ID");
		expect(input.tagName).toBe("INPUT");
		expect(input.id).toBeTruthy();
	});
});

describe("PasswordInput and TwoFactorInput accessible naming", () => {
	it("associates PasswordInput label via useId() fallback when id is omitted", () => {
		render(<PasswordInput label="Master Password" />);
		const input = screen.getByLabelText("Master Password");
		expect(input.tagName).toBe("INPUT");
		expect(input.id).toBeTruthy();
	});

	it("gives TwoFactorInput a default accessible name when no label or id is provided", () => {
		render(<TwoFactorInput value="" onChange={vi.fn()} />);
		expect(screen.getByRole("textbox", { name: "Two-factor authentication code" }).id).toBeTruthy();
	});

	it("wires explicit id, label, and aria-describedby on TwoFactorInput", () => {
		render(
			<div>
				<TwoFactorInput id="otp-setup" label="6-digit verification code" aria-describedby="otp-hint" value="" onChange={vi.fn()} />
				<p id="otp-hint">Enter the code from your authenticator app.</p>
			</div>,
		);
		const input = screen.getByLabelText("6-digit verification code");
		expect(input.id).toBe("otp-setup");
		expect(input.getAttribute("aria-describedby")).toBe("otp-hint");
	});
});

describe("PureRAG and CreateNetworkWizard accessible controls", () => {
	it("exposes programmatic labels for all PureRagFilterSidebar controls and search bar", () => {
		const filters = { workspaceId: "", project: "", userId: "", minSimilarity: 50, modality: "all" as const, kinds: [], timeHorizon: "all", sortBy: "relevance_and_recency" as const };
		render(
			<div>
				<PureRagTopSearchBar query="" onQueryChange={vi.fn()} isLoading={false} totalMatches={0} latencyMs={null} onClear={vi.fn()} />
				<PureRagFilterSidebar filters={filters} onFilterChange={vi.fn()} onReset={vi.fn()} />
			</div>,
		);
		for (const [label, tag] of [
			["Buscar en la memoria RAG", "INPUT"],
			["Criterio de Ranking y Orden", "SELECT"],
			["Espacio de Trabajo (Workspace)", "INPUT"],
			["Proyecto", "INPUT"],
			["Usuario Compartido / Autor", "INPUT"],
			["Similitud Mínima", "INPUT"],
			["Horizonte Temporal", "SELECT"],
		]) {
			expect(screen.getByLabelText(label).tagName).toBe(tag);
		}
	});

	it("labels CreateNetworkWizard policy checkboxes with aria-labelledby", () => {
		render(<CreateNetworkWizard isOpen onClose={vi.fn()} onComplete={vi.fn()} />);
		fireEvent.change(screen.getByLabelText(/Network Name/i), { target: { value: "Test Mesh" } });
		fireEvent.click(screen.getByRole("button", { name: /Next/i }));
		fireEvent.click(screen.getByRole("button", { name: /Next/i }));
		expect(screen.getByRole("checkbox", { name: "Automated Sync" })).toBeTruthy();
		expect(screen.getByRole("checkbox", { name: "Allow Peer Relay" })).toBeTruthy();
	});
});
