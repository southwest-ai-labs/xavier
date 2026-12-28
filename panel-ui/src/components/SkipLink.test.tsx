import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import SkipLink from "./SkipLink";

afterEach(() => {
	cleanup();
	window.location.hash = "";
});

describe("SkipLink", () => {
	it("moves focus to #main-content without mutating the active hash route", () => {
		window.location.hash = "#/maloca";

		render(
			<div>
				<SkipLink />
				<main id="main-content" tabIndex={-1}>
					Workspace
				</main>
			</div>,
		);

		const main = document.getElementById("main-content");
		expect(main).not.toBeNull();
		const scrollSpy = vi.fn();
		if (main) {
			main.scrollIntoView = scrollSpy;
		}

		const skipLink = screen.getByRole("link", {
			name: "Skip to main content",
		});
		expect(skipLink.getAttribute("href")).toBe("#main-content");

		fireEvent.click(skipLink);

		expect(scrollSpy).toHaveBeenCalledTimes(1);
		expect(document.activeElement).toBe(main);
		expect(window.location.hash).toBe("#/maloca");
	});

	it("preserves #/wallet hash route when activated", () => {
		window.location.hash = "#/wallet";

		render(
			<div>
				<SkipLink targetId="main-content" label="Skip to main content" />
				<main id="main-content" tabIndex={-1}>
					Wallet
				</main>
			</div>,
		);

		fireEvent.click(screen.getByRole("link", { name: "Skip to main content" }));

		expect(document.activeElement?.id).toBe("main-content");
		expect(window.location.hash).toBe("#/wallet");
	});
});
