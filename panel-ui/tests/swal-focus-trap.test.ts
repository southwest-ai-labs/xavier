import { afterEach, describe, expect, it, vi } from "vitest";
import { focusTrap } from "../../vendor/packages/swal-ui/src/lib/focusTrap";

describe("swal-ui focusTrap Svelte action", () => {
	afterEach(() => {
		document.body.innerHTML = "";
		vi.restoreAllMocks();
	});

	it("traps Tab and Shift+Tab inside dialog, marks background inert, handles Escape, and restores focus", () => {
		const bg = document.createElement("main");
		const opener = document.createElement("button");
		opener.textContent = "Open Modal";
		bg.appendChild(opener);
		document.body.appendChild(bg);

		opener.focus();
		expect(document.activeElement).toBe(opener);

		const dialog = document.createElement("div");
		dialog.setAttribute("role", "dialog");
		const firstBtn = document.createElement("button");
		firstBtn.textContent = "First";
		const lastBtn = document.createElement("button");
		lastBtn.textContent = "Last";
		dialog.appendChild(firstBtn);
		dialog.appendChild(lastBtn);
		document.body.appendChild(dialog);

		const onEscape = vi.fn();
		const action = focusTrap(dialog, { active: true, onEscape });

		expect(document.activeElement).toBe(firstBtn);
		expect(bg.hasAttribute("inert")).toBe(true);
		expect(bg.getAttribute("aria-hidden")).toBe("true");

		// Shift+Tab from first wraps to last
		window.dispatchEvent(
			new KeyboardEvent("keydown", { key: "Tab", shiftKey: true, cancelable: true }),
		);
		expect(document.activeElement).toBe(lastBtn);

		// Tab from last wraps to first
		window.dispatchEvent(
			new KeyboardEvent("keydown", { key: "Tab", cancelable: true }),
		);
		expect(document.activeElement).toBe(firstBtn);

		// Escape calls onEscape
		window.dispatchEvent(
			new KeyboardEvent("keydown", { key: "Escape", cancelable: true }),
		);
		expect(onEscape).toHaveBeenCalledTimes(1);

		action.destroy();
		expect(bg.hasAttribute("inert")).toBe(false);
		expect(bg.hasAttribute("aria-hidden")).toBe(false);
		expect(document.activeElement).toBe(opener);
	});

	it("keeps initial focus on combobox input when initialFocus getter is provided", () => {
		const opener = document.createElement("button");
		opener.textContent = "Trigger Palette";
		document.body.appendChild(opener);
		opener.focus();

		const palette = document.createElement("div");
		const closeBtn = document.createElement("button");
		closeBtn.textContent = "Close";
		const combobox = document.createElement("input");
		combobox.setAttribute("role", "combobox");
		palette.appendChild(closeBtn);
		palette.appendChild(combobox);
		document.body.appendChild(palette);

		const action = focusTrap(palette, {
			active: true,
			initialFocus: () => combobox,
		});

		expect(document.activeElement).toBe(combobox);

		action.destroy();
		expect(document.activeElement).toBe(opener);
	});

	it("falls back safely to document.body when the triggering element unmounts before destroy", () => {
		const opener = document.createElement("button");
		opener.textContent = "Ephemeral Trigger";
		document.body.appendChild(opener);
		opener.focus();

		const dialog = document.createElement("div");
		const btn = document.createElement("button");
		btn.textContent = "Inside";
		dialog.appendChild(btn);
		document.body.appendChild(dialog);

		const action = focusTrap(dialog, { active: true });
		opener.remove();

		action.destroy();
		expect(document.activeElement).toBe(document.body);
	});
});
