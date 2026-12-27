import type React from "react";
import { useId } from "react";

interface TwoFactorInputProps {
  value: string;
  onChange: (value: string) => void;
  /**
   * Max characters accepted. Default 6 fits a live TOTP code (src/auth2/mod.rs
   * `build_totp`: 6 digits). LoginPage passes 8 because `/auth/login` also
   * accepts a one-shot 8-digit backup code in the same field (see the
   * `consume_backup_code` fallback in `login_handler`) — without this, typing
   * a backup code here silently truncated to 6 digits and could never match.
   */
  length?: number;
  id?: string;
  label?: string;
  "aria-label"?: string;
  "aria-describedby"?: string;
}

export const TwoFactorInput: React.FC<TwoFactorInputProps> = ({
  value,
  onChange,
  length = 6,
  id,
  label,
  "aria-label": ariaLabel,
  "aria-describedby": ariaDescribedBy,
}) => {
  const generatedId = useId();
  const inputId = id ?? generatedId;

  const handleChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const val = e.target.value.replace(/\D/g, "").slice(0, length);
    onChange(val);
  };

  const slots = Array.from({ length }, (_, pos) => ({
    slotKey: `otp-slot-${pos}`,
    pos,
  }));

  return (
    <div className="relative flex gap-2 justify-center flex-wrap">
      {label && (
        <label htmlFor={inputId} className="sr-only">
          {label}
        </label>
      )}
      {slots.map(({ slotKey, pos }) => (
        <div
          key={slotKey}
          aria-hidden="true"
          className={`w-10 h-12 border ${
            value.length === pos ? "border-[var(--border-focus)]" : "border-[var(--border-subtle)]"
          } bg-[var(--surface)] rounded-lg flex items-center justify-center text-lg font-bold text-[var(--accent)]`}
        >
          {value[pos] || ""}
        </div>
      ))}
      <input
        id={inputId}
        type="text"
        value={value}
        onChange={handleChange}
        className="absolute opacity-0 w-0 h-0"
        // biome-ignore lint/a11y/noAutofocus: OTP input focuses automatically when 2FA step appears
        autoFocus
        maxLength={length}
        aria-label={label ? ariaLabel : (ariaLabel ?? "Two-factor authentication code")}
        aria-describedby={ariaDescribedBy}
      />
    </div>
  );
};
