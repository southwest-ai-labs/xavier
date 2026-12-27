import React from "react";

export interface IconButtonProps
  extends Omit<React.ButtonHTMLAttributes<HTMLButtonElement>, "aria-label"> {
  "aria-label": string;
}

/**
 * Accessible icon-only button enforcing a 24x24 CSS px minimum hit target
 * (WCAG 2.2 SC 2.5.8 / Technique C42) with a consistent focus-visible ring.
 */
export const IconButton = React.forwardRef<HTMLButtonElement, IconButtonProps>(
  function IconButton(
    { className = "", type = "button", children, ...props },
    ref,
  ) {
    return (
      <button
        ref={ref}
        type={type}
        className={`min-w-6 min-h-6 inline-flex items-center justify-center rounded-md transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 ${className}`.trim()}
        {...props}
      >
        {children}
      </button>
    );
  },
);

export default IconButton;
