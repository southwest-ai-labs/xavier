import React from "react";

export interface IconButtonProps
	extends Omit<
		React.ButtonHTMLAttributes<HTMLButtonElement>,
		"aria-label" | "title"
	> {
	/** Required programmatic accessible name exposed via aria-label. */
	label: string;
	/** Optional visual tooltip exposed via the native title attribute. */
	tooltip?: string;
}

export const IconButton = React.forwardRef<HTMLButtonElement, IconButtonProps>(
	function IconButton(
		{ label, tooltip, type = "button", children, ...props },
		ref,
	) {
		return (
			<button
				ref={ref}
				type={type}
				aria-label={label}
				title={tooltip}
				{...props}
			>
				<span
					aria-hidden="true"
					className="inline-flex items-center justify-center"
				>
					{children}
				</span>
			</button>
		);
	},
);

export default IconButton;
