// Auth-required state for the Maloca panel. When a call returns 401 the API layer
// asks for a token here; the AuthPrompt component renders the form and resolves it.
// The token is bound to the current server origin in the shared in-memory credential
// store (via the authorizedFetch primitive); there is no separate localStorage
// credential store. It is never logged.

import { bindApiToken, getEffectiveApiOrigin } from "../api/client";

type Listener = (open: boolean) => void;

let pending: Promise<string | null> | null = null;
let settle: ((token: string | null) => void) | null = null;
const listeners = new Set<Listener>();

function notify(open: boolean) {
  for (const l of listeners) l(open);
}

/** Resolves with the saved token, or null if the user dismissed the prompt. Shared across concurrent 401s. */
export function requestMalocaToken(): Promise<string | null> {
  if (!pending) {
    pending = new Promise<string | null>((resolve) => {
      settle = resolve;
    });
    notify(true);
  }
  return pending;
}

function close(token: string | null) {
  const resolve = settle;
  pending = null;
  settle = null;
  notify(false);
  resolve?.(token);
}

export function submitMalocaToken(raw: string): boolean {
  const token = raw.trim();
  if (!token) return false;
  const origin = getEffectiveApiOrigin();
  if (!origin) return false;
  bindApiToken(token, origin);
  close(token);
  return true;
}

export function cancelMalocaToken() {
  close(null);
}

export function isMalocaAuthPending(): boolean {
  return pending !== null;
}

export function subscribeMalocaAuth(listener: Listener): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}
