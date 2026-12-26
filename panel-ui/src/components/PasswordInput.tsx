import { Eye, EyeOff } from "lucide-react";
import type React from "react";
import { useState } from "react";

interface PasswordInputProps
  extends React.InputHTMLAttributes<HTMLInputElement> {
  label?: string;
}

export const PasswordInput: React.FC<PasswordInputProps> = ({
  label,
  ...props
}) => {
  const [show, setShow] = useState(false);

  return (
    <div className="flex flex-col gap-1 w-full">
      {label && (
        <label
          htmlFor={props.id}
          className="text-xs text-[var(--foreground-muted)] uppercase tracking-widest"
        >
          {label}
        </label>
      )}
      <div className="relative">
        <input
          {...props}
          type={show ? "text" : "password"}
          className={`w-full bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] placeholder:text-[var(--foreground-muted)] rounded-lg p-3 text-sm focus:border-[var(--border-focus)] focus:outline-none transition-colors font-mono ${props.className || ""}`}
        />
        <button
          type="button"
          onClick={() => setShow(!show)}
          className="absolute right-3 top-1/2 -translate-y-1/2 text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--border-focus)]/50 rounded-sm"
          title={show ? "Hide password" : "Show password"}
          aria-label={show ? "Hide password" : "Show password"}
          aria-pressed={show}
        >
          {show ? (
            <EyeOff size={18} aria-hidden="true" />
          ) : (
            <Eye size={18} aria-hidden="true" />
          )}
        </button>
      </div>
    </div>
  );
};
