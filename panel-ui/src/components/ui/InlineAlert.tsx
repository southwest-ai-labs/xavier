import type React from "react";

export type InlineAlertVariant = "error" | "status";

export interface InlineAlertProps extends React.HTMLAttributes<HTMLDivElement> {
	/**
	 * Semantic urgency of the inline alert:
	 * - `"error"` renders `role="alert"` with `aria-live="assertive"` (WCAG 2.2 ARIA19).
	 * - `"status"` renders `role="status"` with `aria-live="polite"` (WCAG 2.2 ARIA22).
	 */
	variant?: InlineAlertVariant;
	/**
	 * Optional message content. When omitted, `children` is rendered instead.
	 */
	message?: React.ReactNode;
	/**
	 * When true, keeps the live-region container mounted in the DOM even when
	 * `message` and `children` are empty so assistive technologies reliably
	 * observe subsequent text mutations (WCAG 2.2 SC 4.1.3).
	 */
	persistent?: boolean;
	children?: React.ReactNode;
}

const DEFAULT_VARIANT_CLASSES: Record<InlineAlertVariant, string> = {
	error:
		"rounded-xl border border-red-500/20 bg-red-500/10 p-3 text-xs text-red-400",
	status:
		"rounded-xl border border-emerald-500/25 bg-emerald-500/10 p-3 text-xs text-emerald-400",
};

export const InlineAlert: React.FC<InlineAlertProps> = ({
	variant = "error",
	message,
	persistent = false,
	className,
	children,
	...rest
}) => {
	const content =
		message !== undefined && message !== null && message !== ""
			? message
			: children;
	const hasContent =
		content !== undefined && content !== null && content !== false && content !== "";

	const role = variant === "error" ? "alert" : "status";
	const ariaLive = variant === "error" ? "assertive" : "polite";

	if (!hasContent) {
		if (!persistent) {
			return null;
		}
		return (
			<div
				{...rest}
				role={role}
				aria-live={ariaLive}
				aria-atomic="true"
				className="sr-only"
			/>
		);
	}

	return (
		<div
			{...rest}
			role={role}
			aria-live={ariaLive}
			aria-atomic="true"
			className={className ?? DEFAULT_VARIANT_CLASSES[variant]}
		>
			{content}
		</div>
	);
};

export default InlineAlert;
