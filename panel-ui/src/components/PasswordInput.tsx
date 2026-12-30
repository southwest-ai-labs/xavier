import { Eye, EyeOff } from "lucide-react";
import type React from "react";
import { useId, useState } from "react";
import { IconButton } from "./ui/IconButton";

interface PasswordInputProps
  extends React.InputHTMLAttributes<HTMLInputElement> {
  label?: string;
  variant?: "default" | "studio";
}

export const PasswordInput: React.FC<PasswordInputProps> = ({
  label,
  variant = "default",
  className,
  id,
  ...props
}) => {
  const [show, setShow] = useState(false);
  const generatedId = useId();
  const inputId = id ?? generatedId;
  const isStudio = variant === "studio";

  return (
    <div className={isStudio ? "w-full" : "flex flex-col gap-1 w-full"}>
      {label && (
        <label
          htmlFor={inputId}
          className={
            isStudio
              ? "block text-sm font-medium text-[var(--foreground,#e5e7eb)]/85 mb-2"
              : "text-xs text-[var(--foreground-muted)] uppercase tracking-widest"
          }
        >
          {label}
        </label>
      )}
      <div className="relative">
        <input
          {...props}
          id={inputId}
          type={show ? "text" : "password"}
          className={
            isStudio
              ? `w-full rounded-lg bg-[var(--background,#111215)] border border-[var(--border-subtle,rgba(255,255,255,0.08))] pl-3.5 pr-10 py-2.5 text-sm text-[var(--foreground,#e5e7eb)] placeholder-[var(--foreground-muted,#8c909b)]/70 transition-colors focus:border-[var(--border-focus,#3b82f6)] focus:outline-none focus:ring-2 focus:ring-[var(--border-focus,#3b82f6)]/20 ${className || ""}`
              : `w-full bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] placeholder:text-[var(--foreground-muted)] rounded-lg py-3 pl-3 pr-10 text-sm focus:border-[var(--border-focus)] focus:outline-none transition-colors font-mono ${className || ""}`
          }
        />
        <IconButton
          onClick={() => setShow(!show)}
          className={
            isStudio
              ? "absolute inset-y-0 right-0 flex items-center justify-center min-w-9 text-[var(--foreground-muted,#8c909b)] hover:text-[var(--foreground,#e5e7eb)] focus-visible:ring-[var(--border-focus,#3b82f6)]/50 rounded-r-lg"
              : "absolute inset-y-0 right-0 flex items-center justify-center min-w-9 text-[var(--foreground-muted)] hover:text-[var(--foreground)] rounded-r-lg"
          }
          title={show ? "Hide password" : "Show password"}
          aria-label={show ? "Hide password" : "Show password"}
          aria-pressed={show}
        >
          {show ? (
            <EyeOff size={isStudio ? 16 : 18} aria-hidden="true" />
          ) : (
            <Eye size={isStudio ? 16 : 18} aria-hidden="true" />
          )}
        </IconButton>
      </div>
    </div>
  );
};
