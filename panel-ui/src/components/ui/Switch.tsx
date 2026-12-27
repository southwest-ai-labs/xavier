import React from "react";

export interface SwitchProps
  extends Omit<
    React.ButtonHTMLAttributes<HTMLButtonElement>,
    "role" | "aria-checked" | "aria-label"
  > {
  checked: boolean;
  onCheckedChange?: (checked: boolean) => void;
  "aria-label": string;
  trackClassName?: string;
  thumbClassName?: string;
}

/**
 * Accessible toggle switch primitive enforcing a minimum 24px target height
 * (WCAG 2.2 SC 2.5.8 / Technique C42) with native role="switch" semantics.
 */
export const Switch = React.forwardRef<HTMLButtonElement, SwitchProps>(
  function Switch(
    {
      checked,
      onCheckedChange,
      onClick,
      className = "",
      trackClassName = "",
      thumbClassName = "",
      disabled,
      ...props
    },
    ref,
  ) {
    const handleClick = (event: React.MouseEvent<HTMLButtonElement>) => {
      onClick?.(event);
      if (!event.defaultPrevented && !disabled) {
        onCheckedChange?.(!checked);
      }
    };

    const defaultTrack = checked
      ? "bg-[var(--accent)]"
      : "bg-[var(--foreground)]/15";

    return (
      <button
        ref={ref}
        type="button"
        role="switch"
        aria-checked={checked}
        disabled={disabled}
        onClick={handleClick}
        className={`relative inline-flex min-h-6 min-w-11 h-6 w-11 shrink-0 cursor-pointer items-center rounded-full transition-colors duration-200 ease-in-out focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 disabled:cursor-not-allowed disabled:opacity-50 ${trackClassName || defaultTrack} ${className}`.trim()}
        {...props}
      >
        <span
          aria-hidden="true"
          className={`pointer-events-none block h-4 w-4 rounded-full shadow-sm transition-transform duration-200 ease-in-out ${
            checked ? "translate-x-6" : "translate-x-1"
          } ${thumbClassName || "bg-[var(--background)]"}`.trim()}
        />
      </button>
    );
  },
);

export default Switch;
