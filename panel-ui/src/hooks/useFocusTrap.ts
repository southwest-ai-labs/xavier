import type { RefObject } from "react";
import { useEffect, useLayoutEffect, useRef } from "react";

const FOCUSABLE_SELECTOR = [
	"a[href]",
	"area[href]",
	"button:not([disabled])",
	'input:not([disabled]):not([type="hidden"])',
	"select:not([disabled])",
	"textarea:not([disabled])",
	"details > summary:first-of-type",
	"iframe",
	"audio[controls]",
	"video[controls]",
	'[contenteditable]:not([contenteditable="false"])',
	'[tabindex]:not([tabindex="-1"])',
].join(",");

/**
 * Shared stack of active focus traps so nested dialogs coordinate cleanly:
 * only the topmost trap handles Tab wrapping and Escape dismissal.
 */
const activeTrapStack: symbol[] = [];

interface InertRecord {
	count: number;
	hadInertAttr: boolean;
	prevAriaHidden: string | null;
}

const inertRecords = new WeakMap<HTMLElement, InertRecord>();

function isElementVisible(el: HTMLElement): boolean {
	if (
		el.hasAttribute("hidden") ||
		el.getAttribute("aria-hidden") === "true" ||
		el.closest("[hidden], [inert]") !== null
	) {
		return false;
	}
	if (
		typeof window !== "undefined" &&
		typeof window.getComputedStyle === "function"
	) {
		const style = window.getComputedStyle(el);
		if (style.display === "none" || style.visibility === "hidden") {
			return false;
		}
	}
	return true;
}

export function getFocusableElements(container: HTMLElement): HTMLElement[] {
	const candidates = Array.from(
		container.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR),
	);
	return candidates.filter((el) => {
		if (!isElementVisible(el)) return false;
		const tabIndexAttr = el.getAttribute("tabindex");
		if (tabIndexAttr !== null && Number.parseInt(tabIndexAttr, 10) < 0) {
			return false;
		}
		return true;
	});
}

function shouldSkipInert(el: HTMLElement): boolean {
	const tag = el.tagName;
	if (tag === "SCRIPT" || tag === "STYLE" || tag === "LINK" || tag === "META") {
		return true;
	}
	// Preserve live toast notifications above modals so users can read and dismiss them,
	// and keep the modal's own decorative backdrop clickable while aria-hidden.
	if (
		el.getAttribute("data-testid") === "error-toast-container" ||
		el.getAttribute("aria-live") === "assertive" ||
		el.getAttribute("data-modal-backdrop") === "true"
	) {
		return true;
	}
	return false;
}

function markBackgroundInert(container: HTMLElement): () => void {
	const marked: HTMLElement[] = [];
	let current: HTMLElement | null = container;

	while (current && current !== document.body && current.parentElement) {
		const parent: HTMLElement = current.parentElement;
		for (const child of Array.from(parent.children)) {
			if (!(child instanceof HTMLElement)) continue;
			if (child === current) continue;
			if (shouldSkipInert(child)) continue;

			const existing = inertRecords.get(child);
			if (existing) {
				existing.count += 1;
			} else {
				inertRecords.set(child, {
					count: 1,
					hadInertAttr: child.hasAttribute("inert"),
					prevAriaHidden: child.getAttribute("aria-hidden"),
				});
				child.setAttribute("inert", "");
				(child as HTMLElement & { inert?: boolean }).inert = true;
				child.setAttribute("aria-hidden", "true");
			}
			marked.push(child);
		}
		current = parent;
	}

	return () => {
		for (const el of marked) {
			const record = inertRecords.get(el);
			if (!record) continue;
			record.count -= 1;
			if (record.count <= 0) {
				inertRecords.delete(el);
				if (!record.hadInertAttr) {
					el.removeAttribute("inert");
					(el as HTMLElement & { inert?: boolean }).inert = false;
				}
				if (record.prevAriaHidden === null) {
					el.removeAttribute("aria-hidden");
				} else {
					el.setAttribute("aria-hidden", record.prevAriaHidden);
				}
			}
		}
	};
}

function restoreFocusSafely(
	previous: HTMLElement | null,
	fallbackRef?: RefObject<HTMLElement | null>,
): void {
	if (
		previous &&
		previous !== document.body &&
		previous.isConnected &&
		!previous.hasAttribute("disabled") &&
		previous.closest("[inert]") === null
	) {
		previous.focus({ preventScroll: true });
		return;
	}

	const fallback = fallbackRef?.current;
	if (fallback?.isConnected) {
		if (!fallback.hasAttribute("tabindex")) {
			fallback.setAttribute("tabindex", "-1");
		}
		fallback.focus({ preventScroll: true });
		return;
	}

	if (document.body) {
		if (!document.body.hasAttribute("tabindex")) {
			document.body.setAttribute("tabindex", "-1");
		}
		document.body.focus({ preventScroll: true });
	}
}

export interface UseFocusTrapOptions {
	/** Whether the focus trap is currently active. */
	active: boolean;
	/** Ref to the dialog container element that traps focus. */
	containerRef: RefObject<HTMLElement | null>;
	/** Called when Escape is pressed while this trap is topmost. */
	onClose?: () => void;
	/** Whether Escape dismisses the dialog (default: true). */
	closeOnEscape?: boolean;
	/** Optional element to receive initial focus when opened. */
	initialFocusRef?: RefObject<HTMLElement | null>;
	/** Optional fallback container to focus if the opener unmounted before close. */
	restoreFocusRef?: RefObject<HTMLElement | null>;
}

/**
 * Traps Tab/Shift+Tab focus within an active dialog container, handles Escape
 * dismissal for the topmost stacked modal, marks background sibling roots
 * `inert` + `aria-hidden="true"`, and safely restores focus on close.
 */
export function useFocusTrap({
	active,
	containerRef,
	onClose,
	closeOnEscape = true,
	initialFocusRef,
	restoreFocusRef,
}: UseFocusTrapOptions): void {
	const onCloseRef = useRef(onClose);
	onCloseRef.current = onClose;

	const closeOnEscapeRef = useRef(closeOnEscape);
	closeOnEscapeRef.current = closeOnEscape;

	const previousFocusRef = useRef<HTMLElement | null>(null);
	const wasActiveRef = useRef(false);

	useLayoutEffect(() => {
		if (!active) return;
		const container = containerRef.current;
		if (!container) return;

		const trapId = Symbol("focus-trap");
		previousFocusRef.current =
			document.activeElement instanceof HTMLElement
				? document.activeElement
				: null;
		wasActiveRef.current = true;

		activeTrapStack.push(trapId);
		const releaseInert = markBackgroundInert(container);

		// Move initial focus inside the container unless focus is already inside it.
		const initialTarget = initialFocusRef?.current;
		if (initialTarget?.isConnected && container.contains(initialTarget)) {
			initialTarget.focus({ preventScroll: true });
		} else if (!container.contains(document.activeElement)) {
			const focusables = getFocusableElements(container);
			if (focusables.length > 0) {
				focusables[0].focus({ preventScroll: true });
			} else {
				if (!container.hasAttribute("tabindex")) {
					container.setAttribute("tabindex", "-1");
				}
				container.focus({ preventScroll: true });
			}
		}

		const handleKeyDown = (event: KeyboardEvent) => {
			if (activeTrapStack[activeTrapStack.length - 1] !== trapId) {
				return;
			}

			if (event.key === "Escape") {
				if (closeOnEscapeRef.current && onCloseRef.current) {
					event.preventDefault();
					event.stopPropagation();
					onCloseRef.current();
				}
				return;
			}

			if (event.key !== "Tab") return;

			const focusables = getFocusableElements(container);
			if (focusables.length === 0) {
				event.preventDefault();
				if (!container.hasAttribute("tabindex")) {
					container.setAttribute("tabindex", "-1");
				}
				container.focus({ preventScroll: true });
				return;
			}

			const first = focusables[0];
			const last = focusables[focusables.length - 1];
			const currentActive = document.activeElement;

			if (!container.contains(currentActive)) {
				event.preventDefault();
				(event.shiftKey ? last : first).focus();
				return;
			}

			if (
				event.shiftKey &&
				(currentActive === first || currentActive === container)
			) {
				event.preventDefault();
				last.focus();
			} else if (!event.shiftKey && currentActive === last) {
				event.preventDefault();
				first.focus();
			}
		};

		window.addEventListener("keydown", handleKeyDown);

		return () => {
			window.removeEventListener("keydown", handleKeyDown);
			const idx = activeTrapStack.lastIndexOf(trapId);
			if (idx !== -1) {
				activeTrapStack.splice(idx, 1);
			}
			// Release inert before passive focus restoration so the opener is focusable again.
			releaseInert();
		};
	}, [active, containerRef, initialFocusRef]);

	// Restore focus in passive effect cleanup so React's mutation-phase selection
	// restoration cannot pull focus back into an exiting AnimatePresence node.
	useEffect(() => {
		if (!active) return;
		return () => {
			if (!wasActiveRef.current) return;
			wasActiveRef.current = false;
			const prev = previousFocusRef.current;
			previousFocusRef.current = null;
			restoreFocusSafely(prev, restoreFocusRef);
		};
	}, [active, restoreFocusRef]);
}
