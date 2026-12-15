// Auth-required state for the Maloca panel. When a call returns 401 the API layer
// asks for a token here for the origin that answered; the AuthPrompt component
// renders the form and resolves it. Pending state is tracked per origin so
// concurrent 401s from different servers never share a resolution. The token is
// bound to the 401 origin only while that origin is still effective; there is no
// separate localStorage credential store. It is never logged.

import { bindApiToken, getEffectiveApiOrigin } from "../api/client";

type Listener = (origin: string | null) => void;

interface PendingEntry {
  origin: string;
  promise: Promise<string | null>;
  settle: (token: string | null) => void;
}

const pendingByOrigin = new Map<string, PendingEntry>();
const listeners = new Set<Listener>();

/**
 * The single pending origin the prompt should display right now: the effective
 * API origin when it has a pending 401, otherwise the oldest pending origin.
 */
export function getPendingMalocaOrigin(): string | null {
  if (pendingByOrigin.size === 0) return null;
  const current = getEffectiveApiOrigin();
  if (current && pendingByOrigin.has(current)) return current;
  return pendingByOrigin.keys().next().value ?? null;
}

function notify() {
  const origin = getPendingMalocaOrigin();
  for (const l of listeners) l(origin);
}

if (typeof window !== "undefined") {
  window.addEventListener("xavier-api-origin-changed", () => {
    notify();
  });
}

/** Resolves with the saved token, or null if the user dismissed the prompt.
 * Pending state is keyed by the origin of the 401; concurrent requests to the
 * same origin share one prompt, different origins never share a resolution. */
export function requestMalocaToken(origin: string): Promise<string | null> {
  const cleanOrigin = (origin ?? "").trim();
  if (!cleanOrigin) return Promise.resolve(null);
  const existing = pendingByOrigin.get(cleanOrigin);
  if (existing) return existing.promise;
  let settle!: (token: string | null) => void;
  const promise = new Promise<string | null>((resolve) => {
    settle = resolve;
  });
  pendingByOrigin.set(cleanOrigin, {
    origin: cleanOrigin,
    promise,
    settle,
  });
  notify();
  return promise;
}

function closeOrigin(origin: string, token: string | null) {
  const entry = pendingByOrigin.get(origin);
  if (!entry) return;
  pendingByOrigin.delete(origin);
  notify();
  entry.settle(token);
}

/** Explicit origin lookup: there is no implicit "current origin" fallback. */
function selectPendingEntry(origin: string): PendingEntry | null {
  const clean = (origin ?? "").trim();
  if (!clean) return null;
  return pendingByOrigin.get(clean) ?? null;
}

export function submitMalocaToken(raw: string, origin: string): boolean {
  const token = raw.trim();
  if (!token) return false;
  const entry = selectPendingEntry(origin);
  if (!entry) return false;
  const current = getEffectiveApiOrigin();
  if (!current || current !== entry.origin) {
    // Origin switched while the prompt was open: reject without binding or retrying.
    closeOrigin(entry.origin, null);
    return false;
  }
  // Provenance is immutable: if this token is already recorded for another
  // origin, binding fails and the prompt resolves with null (never retried).
  if (!bindApiToken(token, entry.origin)) {
    closeOrigin(entry.origin, null);
    return false;
  }
  closeOrigin(entry.origin, token);
  return true;
}

export function cancelMalocaToken(origin?: string) {
  if (typeof origin === "string") {
    closeOrigin(origin.trim(), null);
    return;
  }
  for (const key of [...pendingByOrigin.keys()]) {
    closeOrigin(key, null);
  }
}

export function isMalocaAuthPending(): boolean {
  return pendingByOrigin.size > 0;
}

export function subscribeMalocaAuth(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
