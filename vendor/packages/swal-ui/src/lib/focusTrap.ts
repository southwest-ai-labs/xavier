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
	if (
		el.getAttribute("aria-live") === "assertive" ||
		el.hasAttribute("data-swal-toast")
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
	fallback?: HTMLElement | null,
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

export interface FocusTrapOptions {
	/** Whether the trap is active (default: true). */
	active?: boolean;
	/** Called when Escape is pressed while this trap is topmost. */
	onEscape?: () => void;
	/** Optional element (or getter) to receive initial focus. */
	initialFocus?: HTMLElement | null | (() => HTMLElement | null);
	/** Optional fallback element if the triggering element unmounts before close. */
	restoreFocus?: HTMLElement | null;
}

/**
 * Svelte 5 action that traps Tab/Shift+Tab focus inside a dialog element,
 * marks background sibling roots `inert` + `aria-hidden="true"`, handles Escape
 * dismissal for the topmost stacked modal, and restores focus safely on destroy.
 */
export function focusTrap(
	node: HTMLElement,
	initialOptions: FocusTrapOptions = {},
): {
	update: (nextOptions?: FocusTrapOptions) => void;
	destroy: () => void;
} {
	let options: FocusTrapOptions = { active: true, ...initialOptions };
	let cleanupActive: (() => void) | null = null;

	function resolveInitialFocus(): HTMLElement | null {
		if (typeof options.initialFocus === "function") {
			return options.initialFocus();
		}
		return options.initialFocus ?? null;
	}

	function activate() {
		if (cleanupActive) return;

		const trapId = Symbol("swal-focus-trap");
		const previousActiveElement =
			document.activeElement instanceof HTMLElement
				? document.activeElement
				: null;

		activeTrapStack.push(trapId);
		const releaseInert = markBackgroundInert(node);

		const target = resolveInitialFocus();
		if (target?.isConnected && node.contains(target)) {
			target.focus({ preventScroll: true });
		} else if (!node.contains(document.activeElement)) {
			const focusables = getFocusableElements(node);
			if (focusables.length > 0) {
				focusables[0].focus({ preventScroll: true });
			} else {
				if (!node.hasAttribute("tabindex")) {
					node.setAttribute("tabindex", "-1");
				}
				node.focus({ preventScroll: true });
			}
		}

		const handleKeyDown = (event: KeyboardEvent) => {
			if (activeTrapStack[activeTrapStack.length - 1] !== trapId) {
				return;
			}

			if (event.key === "Escape") {
				if (options.onEscape) {
					event.preventDefault();
					event.stopPropagation();
					options.onEscape();
				}
				return;
			}

			if (event.key !== "Tab") return;

			const focusables = getFocusableElements(node);
			if (focusables.length === 0) {
				event.preventDefault();
				if (!node.hasAttribute("tabindex")) {
					node.setAttribute("tabindex", "-1");
				}
				node.focus({ preventScroll: true });
				return;
			}

			const first = focusables[0];
			const last = focusables[focusables.length - 1];
			const currentActive = document.activeElement;

			if (!node.contains(currentActive)) {
				event.preventDefault();
				(event.shiftKey ? last : first).focus();
				return;
			}

			if (
				event.shiftKey &&
				(currentActive === first || currentActive === node)
			) {
				event.preventDefault();
				last.focus();
			} else if (!event.shiftKey && currentActive === last) {
				event.preventDefault();
				first.focus();
			}
		};

		window.addEventListener("keydown", handleKeyDown);

		cleanupActive = () => {
			window.removeEventListener("keydown", handleKeyDown);
			const idx = activeTrapStack.lastIndexOf(trapId);
			if (idx !== -1) {
				activeTrapStack.splice(idx, 1);
			}
			releaseInert();
			restoreFocusSafely(previousActiveElement, options.restoreFocus);
			cleanupActive = null;
		};
	}

	function deactivate() {
		if (cleanupActive) {
			cleanupActive();
		}
	}

	if (options.active !== false) {
		activate();
	}

	return {
		update(nextOptions: FocusTrapOptions = {}) {
			options = { active: true, ...nextOptions };
			if (options.active !== false) {
				activate();
			} else {
				deactivate();
			}
		},
		destroy() {
			deactivate();
		},
	};
}
