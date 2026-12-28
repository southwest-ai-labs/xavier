import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { type ContextItem, ShareContextModal } from "./ShareContextModal";

afterEach(() => {
	cleanup();
});

const testContexts: ContextItem[] = [
	{
		id: "ctx-1",
		title: "SWAL Mesh Spec",
		kind: "rag",
		summary: "Iroh QUIC wire framing and encryption.",
		content: "Full spec content",
		tokens: 320,
		score: 0.95,
		clearance: "Secret",
	},
	{
		id: "ctx-2",
		title: "EspacioStore Vault",
		kind: "code",
		summary: "Isolated SQLite storage per space.",
		content: "pub struct EspacioStore {}",
		tokens: 180,
		score: 0.88,
		clearance: "Internal",
	},
];

describe("ShareContextModal", () => {
	it("renders context items as native buttons with aria-pressed and confirms selection", () => {
		const onClose = vi.fn();
		const onSelectContext = vi.fn();

		render(
			<ShareContextModal
				isOpen={true}
				onClose={onClose}
				onSelectContext={onSelectContext}
				contexts={testContexts}
			/>,
		);

		const firstCard = screen.getByRole("button", { name: /SWAL Mesh Spec/i });
		const secondCard = screen.getByRole("button", {
			name: /EspacioStore Vault/i,
		});

		expect(firstCard.tagName).toBe("BUTTON");
		expect(firstCard.getAttribute("type")).toBe("button");
		expect(firstCard.getAttribute("aria-pressed")).toBe("false");
		expect(secondCard.getAttribute("aria-pressed")).toBe("false");

		secondCard.focus();
		expect(document.activeElement).toBe(secondCard);
		fireEvent.click(secondCard);

		expect(firstCard.getAttribute("aria-pressed")).toBe("false");
		expect(secondCard.getAttribute("aria-pressed")).toBe("true");

		const confirmButton = screen.getByRole("button", {
			name: /Adjuntar Contexto/i,
		});
		fireEvent.click(confirmButton);

		expect(onSelectContext).toHaveBeenCalledTimes(1);
		expect(onSelectContext).toHaveBeenCalledWith(
			expect.objectContaining({
				name: "Context: EspacioStore Vault",
				isContext: true,
			}),
		);
		expect(onClose).toHaveBeenCalledTimes(1);
	});
});
