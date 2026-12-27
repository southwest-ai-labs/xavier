import { AnimatePresence, motion } from "motion/react";
import type React from "react";
import { useRef } from "react";
import { useFocusTrap } from "../../hooks/useFocusTrap";

export type ModalDialogVariant = "modal" | "drawer-left" | "drawer-right";

interface ModalDialogBaseProps {
	/** Controls whether the dialog is open and trapping focus. */
	open: boolean;
	/** Called on Escape or backdrop click (when enabled). */
	onClose?: () => void;
	/** Optional ID of an element describing the dialog content. */
	ariaDescribedBy?: string;
	/** Centered modal or slide-over drawer layout variant. */
	variant?: ModalDialogVariant;
	/** CSS positioning mode for the overlay backdrop (default: "fixed"). */
	position?: "fixed" | "absolute";
	/** Optional element to focus immediately when the dialog opens. */
	initialFocusRef?: React.RefObject<HTMLElement | null>;
	/** Optional fallback element to focus if the opener unmounts before close. */
	restoreFocusRef?: React.RefObject<HTMLElement | null>;
	/** Whether clicking the backdrop dismisses the dialog (default: true). */
	closeOnBackdropClick?: boolean;
	/** Whether pressing Escape dismisses the dialog (default: true). */
	closeOnEscape?: boolean;
	/** Whether to animate entrance/exit with motion (default: true). */
	animate?: boolean;
	/** Additional classes for the overlay backdrop container. */
	backdropClassName?: string;
	/** Additional classes for the dialog panel container. */
	panelClassName?: string;
	/** Optional data-testid for the overlay backdrop container. */
	backdropTestId?: string;
	/** Optional data-testid for the dialog panel element. */
	panelTestId?: string;
	children: React.ReactNode;
}

type ModalDialogAccessibleName =
	| { ariaLabel: string; ariaLabelledBy?: string }
	| { ariaLabelledBy: string; ariaLabel?: string };

export type ModalDialogProps = ModalDialogBaseProps & ModalDialogAccessibleName;

const VARIANT_BACKDROP_LAYOUT: Record<ModalDialogVariant, string> = {
	modal: "flex items-center justify-center p-4",
	"drawer-left": "flex justify-start",
	"drawer-right": "flex justify-end",
};

const VARIANT_ANIMATION: Record<
	ModalDialogVariant,
	{
		initial: Record<string, number>;
		animate: Record<string, number>;
		exit: Record<string, number>;
	}
> = {
	modal: {
		initial: { opacity: 0, scale: 0.96, y: 8 },
		animate: { opacity: 1, scale: 1, y: 0 },
		exit: { opacity: 0, scale: 0.96, y: 8 },
	},
	"drawer-left": {
		initial: { x: -24, opacity: 0 },
		animate: { x: 0, opacity: 1 },
		exit: { x: -24, opacity: 0 },
	},
	"drawer-right": {
		initial: { x: 24, opacity: 0 },
		animate: { x: 0, opacity: 1 },
		exit: { x: 24, opacity: 0 },
	},
};

/**
 * Shared accessible modal & slide-over drawer primitive.
 * Enforces `role="dialog"`, `aria-modal="true"`, accessible naming,
 * Tab focus trapping, Escape dismissal, background `inert` state,
 * and safe focus restoration.
 */
export function ModalDialog({
	open,
	onClose,
	ariaLabel,
	ariaLabelledBy,
	ariaDescribedBy,
	variant = "modal",
	position = "fixed",
	initialFocusRef,
	restoreFocusRef,
	closeOnBackdropClick = true,
	closeOnEscape = true,
	animate = false,
	backdropClassName = "",
	panelClassName = "",
	backdropTestId,
	panelTestId,
	children,
}: ModalDialogProps) {
	const panelRef = useRef<HTMLDivElement>(null);

	useFocusTrap({
		active: open,
		containerRef: panelRef,
		onClose,
		closeOnEscape,
		initialFocusRef,
		restoreFocusRef,
	});

	const handleBackdropClick = (event: React.MouseEvent<HTMLDivElement>) => {
		if (closeOnBackdropClick && event.target === event.currentTarget) {
			onClose?.();
		}
	};

	const positionClass = position === "absolute" ? "absolute" : "fixed";
	const layoutClass = VARIANT_BACKDROP_LAYOUT[variant];
	const resolvedBackdropClass = [
		positionClass,
		"inset-0",
		"z-50",
		layoutClass,
		"bg-[var(--background)]/75 backdrop-blur-sm",
		backdropClassName,
	]
		.filter(Boolean)
		.join(" ");

	const resolvedPanelClass = ["relative z-10 outline-none", panelClassName]
		.filter(Boolean)
		.join(" ");

	const dialogProps = {
		ref: panelRef,
		role: "dialog" as const,
		"aria-modal": true as const,
		"aria-label": ariaLabel,
		"aria-labelledby": ariaLabelledBy,
		"aria-describedby": ariaDescribedBy,
		"data-testid": panelTestId,
		tabIndex: -1,
		className: resolvedPanelClass,
		onClick: (event: React.MouseEvent<HTMLDivElement>) =>
			event.stopPropagation(),
	};

	if (!animate) {
		if (!open) return null;
		return (
			// biome-ignore lint/a11y/noStaticElementInteractions: backdrop click dismisses modal while Escape provides keyboard dismissal
			// biome-ignore lint/a11y/useKeyWithClickEvents: keyboard dismissal is handled via useFocusTrap Escape listener
			<div
				data-testid={backdropTestId}
				className={resolvedBackdropClass}
				onClick={handleBackdropClick}
			>
				<div {...dialogProps}>{children}</div>
			</div>
		);
	}

	const motionSpec = VARIANT_ANIMATION[variant];

	return (
		<AnimatePresence>
			{open && (
				<motion.div
					key="modal-dialog-backdrop"
					initial={{ opacity: 0 }}
					animate={{ opacity: 1 }}
					exit={{ opacity: 0 }}
					transition={{ duration: 0.18 }}
					data-testid={backdropTestId}
					className={resolvedBackdropClass}
					onClick={handleBackdropClick}
				>
					<motion.div
						key="modal-dialog-panel"
						initial={motionSpec.initial}
						animate={motionSpec.animate}
						exit={motionSpec.exit}
						transition={{ duration: 0.2, ease: [0.22, 1, 0.36, 1] }}
						{...dialogProps}
					>
						{children}
					</motion.div>
				</motion.div>
			)}
		</AnimatePresence>
	);
}

export default ModalDialog;
