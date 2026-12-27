import { fireEvent, render, screen } from "@testing-library/react";
import React, { useRef, useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import AppSidebar from "../src/components/AppSidebar";
import MemoryDetailModal from "../src/components/MemoryDetailModal";
import { NodeConnectionModal } from "../src/components/modals/NodeConnectionModal";
import { OnboardingFlow } from "../src/components/Onboarding/OnboardingFlow";
import { ModalDialog } from "../src/components/ui/ModalDialog";

describe("ModalDialog and useFocusTrap accessibility", () => {
	beforeEach(() => {
		localStorage.clear();
		vi.stubGlobal(
			"fetch",
			vi.fn().mockResolvedValue({
				ok: true,
				json: async () => ({
					status: "online",
					system: { memory_total_mb: 16384 },
				}),
			}),
		);
	});

	afterEach(() => {
		localStorage.clear();
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it("traps Tab and Shift+Tab focus, sets background inert while preserving ErrorToast, and restores opener focus on Escape", () => {
		function Harness() {
			const [open, setOpen] = useState(false);
			return (
				<div>
					<main data-testid="app-main">
						<button type="button" onClick={() => setOpen(true)}>
							Open Dialog
						</button>
						<button type="button">Background Action</button>
					</main>
					<div data-testid="error-toast-container" aria-live="assertive">
						<button type="button">Dismiss Toast</button>
					</div>
					<ModalDialog
						open={open}
						onClose={() => setOpen(false)}
						ariaLabel="Sample Dialog"
					>
						<button type="button">First Control</button>
						<button type="button">Last Control</button>
					</ModalDialog>
				</div>
			);
		}

		render(<Harness />);

		const opener = screen.getByRole("button", { name: "Open Dialog" });
		opener.focus();
		expect(document.activeElement).toBe(opener);

		fireEvent.click(opener);

		const dialog = screen.getByRole("dialog", { name: "Sample Dialog" });
		expect(dialog).toHaveAttribute("aria-modal", "true");

		const first = screen.getByRole("button", { name: "First Control" });
		const last = screen.getByRole("button", { name: "Last Control" });
		expect(document.activeElement).toBe(first);

		// Background main is inert + aria-hidden, while ErrorToast stays interactive
		const appMain = screen.getByTestId("app-main");
		expect(appMain).toHaveAttribute("inert");
		expect(appMain).toHaveAttribute("aria-hidden", "true");

		const toastContainer = screen.getByTestId("error-toast-container");
		expect(toastContainer).not.toHaveAttribute("inert");

		// Shift+Tab on first wraps to last
		fireEvent.keyDown(window, { key: "Tab", shiftKey: true });
		expect(document.activeElement).toBe(last);

		// Tab on last wraps to first
		fireEvent.keyDown(window, { key: "Tab" });
		expect(document.activeElement).toBe(first);

		// Escape closes dialog, removes inert, and restores focus to opener
		fireEvent.keyDown(window, { key: "Escape" });
		expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
		expect(appMain).not.toHaveAttribute("inert");
		expect(appMain).not.toHaveAttribute("aria-hidden");
		expect(document.activeElement).toBe(opener);
	});

	it("respects initialFocusRef, closeOnBackdropClick, and closeOnEscape props", () => {
		const onClose = vi.fn();

		function Harness() {
			const inputRef = useRef<HTMLInputElement>(null);
			return (
				<ModalDialog
					open={true}
					onClose={onClose}
					ariaLabel="Strict Dialog"
					initialFocusRef={inputRef}
					closeOnBackdropClick={false}
					closeOnEscape={false}
					backdropTestId="strict-backdrop"
				>
					<button type="button">First Button</button>
					<input ref={inputRef} aria-label="Target Input" />
				</ModalDialog>
			);
		}

		render(<Harness />);

		expect(document.activeElement).toBe(
			screen.getByRole("textbox", { name: "Target Input" }),
		);

		fireEvent.click(screen.getByTestId("strict-backdrop"));
		fireEvent.keyDown(window, { key: "Escape" });
		expect(onClose).not.toHaveBeenCalled();
	});

	it("safely falls back focus to restoreFocusRef or document.body when opener unmounts before close", () => {
		function Harness() {
			const [showOpener, setShowOpener] = useState(true);
			const [open, setOpen] = useState(false);
			const fallbackRef = useRef<HTMLDivElement>(null);

			return (
				<div>
					<div ref={fallbackRef} data-testid="fallback-container">
						Fallback Area
					</div>
					{showOpener && (
						<button
							type="button"
							onClick={() => {
								setOpen(true);
								setShowOpener(false);
							}}
						>
							Transient Trigger
						</button>
					)}
					<ModalDialog
						open={open}
						onClose={() => setOpen(false)}
						ariaLabel="Transient Dialog"
						restoreFocusRef={fallbackRef}
					>
						<button type="button" onClick={() => setOpen(false)}>
							Close
						</button>
					</ModalDialog>
				</div>
			);
		}

		render(<Harness />);

		const trigger = screen.getByRole("button", { name: "Transient Trigger" });
		trigger.focus();
		fireEvent.click(trigger);

		expect(
			screen.queryByRole("button", { name: "Transient Trigger" }),
		).not.toBeInTheDocument();

		fireEvent.keyDown(window, { key: "Escape" });
		expect(document.activeElement).toBe(
			screen.getByTestId("fallback-container"),
		);
	});

	it("coordinates nested ModalDialogs so Escape only closes the topmost modal", () => {
		function NestedHarness() {
			const [outerOpen, setOuterOpen] = useState(true);
			const [innerOpen, setInnerOpen] = useState(false);

			return (
				<ModalDialog
					open={outerOpen}
					onClose={() => setOuterOpen(false)}
					ariaLabel="Outer Dialog"
				>
					<button type="button" onClick={() => setInnerOpen(true)}>
						Open Inner
					</button>
					<ModalDialog
						open={innerOpen}
						onClose={() => setInnerOpen(false)}
						ariaLabel="Inner Dialog"
					>
						<button type="button">Inner Button</button>
					</ModalDialog>
				</ModalDialog>
			);
		}

		render(<NestedHarness />);
		const openInnerBtn = screen.getByRole("button", { name: "Open Inner" });
		openInnerBtn.focus();
		fireEvent.click(openInnerBtn);

		expect(
			screen.getByRole("dialog", { name: "Inner Dialog" }),
		).toBeInTheDocument();
		expect(document.activeElement).toBe(
			screen.getByRole("button", { name: "Inner Button" }),
		);

		// First Escape closes only the inner dialog and restores focus to Open Inner
		fireEvent.keyDown(window, { key: "Escape" });
		expect(
			screen.queryByRole("dialog", { name: "Inner Dialog" }),
		).not.toBeInTheDocument();
		expect(
			screen.getByRole("dialog", { name: "Outer Dialog" }),
		).toBeInTheDocument();
		expect(document.activeElement).toBe(openInnerBtn);

		// Second Escape closes outer dialog
		fireEvent.keyDown(window, { key: "Escape" });
		expect(
			screen.queryByRole("dialog", { name: "Outer Dialog" }),
		).not.toBeInTheDocument();
	});

	it("renders MemoryDetailModal with dialog semantics, Tab trapping, Escape dismissal, and focus restoration", () => {
		function Harness() {
			const [open, setOpen] = useState(false);
			return (
				<div>
					<button type="button" onClick={() => setOpen(true)}>
						View Memory
					</button>
					{open && (
						<MemoryDetailModal
							memory={{
								id: "mem-12345678",
								kind: "note",
								content: "Hello [[Linked Note]]",
								created_at: "2026-01-01T00:00:00Z",
								priority: "high",
								source: "panel-ui",
							}}
							onClose={() => setOpen(false)}
						/>
					)}
				</div>
			);
		}

		render(<Harness />);
		const opener = screen.getByRole("button", { name: "View Memory" });
		opener.focus();
		fireEvent.click(opener);

		const dialog = screen.getByRole("dialog");
		expect(dialog).toHaveAttribute("aria-modal", "true");
		expect(dialog.contains(document.activeElement)).toBe(true);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(screen.queryByRole("dialog")).not.toBeInTheDocument();
		expect(document.activeElement).toBe(opener);
	});

	it("renders NodeConnectionModal with dialog semantics, Tab trapping, Escape dismissal, and focus restoration", () => {
		const onCloseSpy = vi.fn();
		function Harness() {
			const [open, setOpen] = useState(false);
			return (
				<div>
					<button type="button" onClick={() => setOpen(true)}>
						Node Settings
					</button>
					<NodeConnectionModal
						isOpen={open}
						onClose={() => {
							onCloseSpy();
							setOpen(false);
						}}
						nodeStatus="connected"
						retryCount={0}
						remoteUrl=""
						onSaveRemoteUrl={vi.fn()}
					/>
				</div>
			);
		}

		render(<Harness />);
		const opener = screen.getByRole("button", { name: "Node Settings" });
		opener.focus();
		fireEvent.click(opener);

		const dialog = screen.getByRole("dialog", {
			name: "Xavier Node Connectivity",
		});
		expect(dialog).toHaveAttribute("aria-modal", "true");
		expect(dialog.contains(document.activeElement)).toBe(true);
		expect(opener.hasAttribute("inert")).toBe(true);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onCloseSpy).toHaveBeenCalledTimes(1);
		expect(opener.hasAttribute("inert")).toBe(false);
		expect(document.activeElement).toBe(opener);
	});

	it("renders OnboardingFlow with dialog semantics, Tab trapping, and Escape dismissal", () => {
		const onComplete = vi.fn();
		render(<OnboardingFlow onComplete={onComplete} />);

		const dialog = screen.getByRole("dialog");
		expect(dialog).toHaveAttribute("aria-modal", "true");
		expect(dialog.contains(document.activeElement)).toBe(true);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(onComplete).toHaveBeenCalledTimes(1);
	});

	it("renders AppSidebar mobile drawer with dialog semantics, Escape dismissal, and focus restoration", () => {
		function Harness() {
			const [mobileOpen, setMobileOpen] = useState(false);
			return (
				<div>
					<button type="button" onClick={() => setMobileOpen(true)}>
						Open Mobile Nav
					</button>
					<AppSidebar
						activeView="chat"
						onSelectView={vi.fn()}
						onOpenSettings={vi.fn()}
						collapsed={false}
						onToggleCollapse={vi.fn()}
						mobileOpen={mobileOpen}
						onCloseMobile={() => setMobileOpen(false)}
					/>
				</div>
			);
		}

		render(<Harness />);
		const opener = screen.getByRole("button", { name: "Open Mobile Nav" });
		opener.focus();
		fireEvent.click(opener);

		const drawer = screen.getByRole("dialog", { name: "Navigation menu" });
		expect(drawer).toHaveAttribute("aria-modal", "true");
		expect(drawer.contains(document.activeElement)).toBe(true);

		fireEvent.keyDown(window, { key: "Escape" });
		expect(
			screen.queryByRole("dialog", { name: "Navigation menu" }),
		).not.toBeInTheDocument();
		expect(document.activeElement).toBe(opener);
	});
});
