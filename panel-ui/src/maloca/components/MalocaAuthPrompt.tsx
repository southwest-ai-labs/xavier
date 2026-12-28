import React, { useEffect, useId, useLayoutEffect, useRef, useState } from "react";
import {
  cancelMalocaToken,
  getPendingMalocaOrigin,
  submitMalocaToken,
  subscribeMalocaAuth,
} from "../authPrompt";

/** Asks for the Xavier token after a 401. Rendered once by MalocaView. */
interface PromptDraft {
  origin: string | null;
  value: string;
}

export function MalocaAuthPrompt() {
  // Origin and typed value live in one state object so the value is never
  // paired with a different origin for even a single render.
  const [draft, setDraft] = useState<PromptDraft>(() => ({
    origin: getPendingMalocaOrigin(),
    value: "",
  }));
  const inputRef = useRef<HTMLInputElement>(null);
  const titleId = useId();
  const descId = useId();
  const { origin, value } = draft;

  useEffect(
    () =>
      subscribeMalocaAuth((nextOrigin) => {
        setDraft((prev) =>
          prev.origin === nextOrigin
            ? prev
            : { origin: nextOrigin, value: "" },
        );
      }),
    [],
  );
  // Layout effect: a deferred focus() can run on the first keystroke and drop it.
  useLayoutEffect(() => {
    if (origin) inputRef.current?.focus();
  }, [origin]);

  if (!origin) return null;

  const onSubmit = (e: React.FormEvent) => {
    e.preventDefault();
    // Reject synchronously if the pending/displayed origin no longer matches
    // the origin this draft belongs to.
    if (getPendingMalocaOrigin() !== origin) return;
    submitMalocaToken(value, origin);
  };

  return (
    <div className="absolute inset-0 z-50 flex items-center justify-center bg-[var(--surface)] p-4">
      <form
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={descId}
        onSubmit={onSubmit}
        onKeyDown={(e) => {
          if (e.key === "Escape") cancelMalocaToken(origin);
        }}
        className="w-full max-w-md rounded-2xl border border-[var(--border-subtle)] bg-[var(--surface)] p-6 flex flex-col gap-4"
      >
        <h2 id={titleId} className="text-lg font-bold text-[var(--foreground)]">
          Token required
        </h2>
        <p id={descId} className="text-sm text-[var(--foreground)]">
          This data is private. Enter your Xavier access token for{" "}
          <span data-testid="maloca-auth-origin" className="font-mono">
            {origin}
          </span>
          . It is stored only on this device and sent only to that server.
        </p>
        <label htmlFor={`${titleId}-token`} className="text-xs text-[var(--foreground)] uppercase tracking-widest">
          Access token
        </label>
        <input
          id={`${titleId}-token`}
          ref={inputRef}
          type="password"
          autoComplete="off"
          value={value}
          onChange={(e) =>
            setDraft((prev) => ({ ...prev, value: e.target.value }))
          }
          className="w-full bg-white/5 border border-[var(--border-subtle)] rounded-lg p-3 text-sm focus:border-[var(--border-focus)] focus:outline-none font-mono"
        />
        <div className="flex justify-end gap-2">
          <button
            type="button"
            onClick={() => cancelMalocaToken(origin)}
            className="px-4 py-2 text-xs font-mono rounded-lg text-[var(--foreground)] hover:text-[var(--foreground)] focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={!value.trim()}
            className="px-4 py-2 text-xs font-mono rounded-lg bg-[color-mix(in_srgb,var(--accent)_10%,transparent)] text-[var(--accent)] border border-[color-mix(in_srgb,var(--accent)_30%,transparent)] disabled:opacity-40 focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)]"
          >
            Save and retry
          </button>
        </div>
      </form>
    </div>
  );
}
