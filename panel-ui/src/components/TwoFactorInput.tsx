import type React from "react";
import { useEffect, useRef } from "react";

interface TwoFactorInputProps {
  id?: string;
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
  "aria-invalid"?: React.AriaAttributes["aria-invalid"];
  "aria-describedby"?: string;
  "aria-label"?: string;
}

export const TwoFactorInput: React.FC<TwoFactorInputProps> = ({
  id,
  value,
  onChange,
  length = 6,
  "aria-invalid": ariaInvalid,
  "aria-describedby": ariaDescribedBy,
  "aria-label": ariaLabel,
}) => {
  const inputRef = useRef<HTMLInputElement>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const handleChange = (e: React.ChangeEvent<HTMLInputElement>) => {
    const val = e.target.value.replace(/\D/g, "").slice(0, length);
    onChange(val);
  };

  const slots = Array.from({ length }, (_, pos) => `digit-${pos}`);

  return (
    <div className="flex gap-2 justify-center flex-wrap">
      {slots.map((slotKey, i) => (
        <div
          key={slotKey}
          aria-hidden="true"
          className={`w-10 h-12 border ${
            value.length === i ? "border-[var(--border-focus)]" : "border-[var(--border-subtle)]"
          } bg-[var(--surface)] rounded-lg flex items-center justify-center text-lg font-bold text-[var(--accent)]`}
        >
          {value[i] || ""}
        </div>
      ))}
      <input
        ref={inputRef}
        id={id}
        type="text"
        value={value}
        onChange={handleChange}
        className="absolute opacity-0 w-0 h-0"
        maxLength={length}
        aria-invalid={ariaInvalid}
        aria-describedby={ariaDescribedBy}
        aria-label={ariaLabel ?? "Two-factor authentication code"}
      />
    </div>
  );
};
