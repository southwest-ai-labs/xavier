import { motion } from "motion/react";
import type React from "react";
import { useEffect, useState } from "react";
import ParticleBackground from "../components/ParticleBackground";
import { PasswordInput } from "../components/PasswordInput";
import { TwoFactorInput } from "../components/TwoFactorInput";
import { useAuth } from "../hooks/useAuth";
import {
  getApiUrl,
  getEffectiveApiOrigin,
  getRemoteUrl,
  normalizeApiBaseUrl,
  setRemoteUrl,
} from "../api/client";
import { MAGIC_LINK_ORIGIN } from "../config/magicLink";
import { useAuthStore } from "./AuthProvider";
import { useTurnstile } from "./useTurnstile";

/** Response shape returned by the passwordless magic-link endpoint. */
interface MagicLinkResponse {
  ok: boolean;
  magic_url?: string;
  error?: string;
}

export const LoginPage: React.FC = () => {
  const [mode, setMode] = useState<"magic" | "password">("magic");
  const [email, setEmail] = useState("");
  const [password, setPassword] = useState("");
  const [totpCode, setTotpCode] = useState("");
  const [error, setError] = useState<string | null>(null);
  const [status, setStatus] = useState<string | null>(null);
  const [serverUrl, setServerUrl] = useState(() => getRemoteUrl());
  const [serverMessage, setServerMessage] = useState<string | null>(null);
  const [isLoading, setIsLoading] = useState(false);
  const {
    containerRef: turnstileRef,
    token: turnstileToken,
    reset: resetTurnstile,
  } = useTurnstile();

  const { login, requires2FA } = useAuth();
  const sessionError = useAuthStore((state) => state.sessionError);
  const displayedError = error ?? sessionError;
  const [, setOriginTick] = useState(0);
  const magicLinkAvailable = getEffectiveApiOrigin() === MAGIC_LINK_ORIGIN;
  const activeMode: "magic" | "password" = magicLinkAvailable ? mode : "password";

  useEffect(() => {
    const onOriginChanged = () => setOriginTick((tick) => tick + 1);
    window.addEventListener("xavier-api-origin-changed", onOriginChanged);
    return () =>
      window.removeEventListener("xavier-api-origin-changed", onOriginChanged);
  }, []);

  const handleSaveServerUrl = () => {
    const trimmed = serverUrl.trim();
    if (!trimmed) {
      setRemoteUrl(null);
      setServerUrl("");
      setServerMessage("Using default server resolution.");
      return;
    }
    const normalized = normalizeApiBaseUrl(trimmed);
    if (!normalized) {
      setServerMessage(
        "Enter a valid http(s) URL without credentials, query or fragment.",
      );
      return;
    }
    setRemoteUrl(normalized);
    setServerUrl(normalized);
    setServerMessage(`Server set to ${normalized}`);
  };

  const handleMagicSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    setStatus(null);
    if (getEffectiveApiOrigin() !== MAGIC_LINK_ORIGIN) {
      setError(
        `Magic link sign-in is only available on ${MAGIC_LINK_ORIGIN}.`,
      );
      return;
    }
    setIsLoading(true);
    try {
      const res = await fetch(
        `${MAGIC_LINK_ORIGIN}/auth/magic-link`,
        {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            email,
            turnstile_token: turnstileToken || undefined,
          }),
          redirect: "error",
        },
      );
      // A backend (or proxy) that omits the header must not crash the login
      // flow: read it defensively and fall back to the "unexpected response"
      // branch below.
      const contentType = res.headers?.get?.("content-type") ?? "";
      if (!contentType.toLowerCase().includes("application/json")) {
        setError(`Authentication service returned unexpected response (${res.status})`);
        return;
      }
      const data = (await res.json()) as MagicLinkResponse;
      if (res.ok && data.ok) {
        if (data.magic_url) {
          let tokenRejected = false;
          try {
            const url = new URL(data.magic_url, window.location.origin);
            const h = url.hash;
            if (h.startsWith("#/session")) {
              const q = h.indexOf("?");
              if (q >= 0) {
                const params = new URLSearchParams(h.slice(q + 1));
                const sessionToken = params.get("token");
                const mail = params.get("email");
                if (sessionToken) {
                  const verified = await useAuthStore
                    .getState()
                    .verifySessionToken(sessionToken, mail || undefined, {
                      // The magic-link service issued the token; only verify it
                      // when the effective API origin is that same origin.
                      issuingOrigin: MAGIC_LINK_ORIGIN,
                    });
                  if (!verified) {
                    tokenRejected = true;
                    setError(
                      "Magic link was issued by a different server than the configured Xavier API; refusing to use the credential.",
                    );
                  }
                }
              }
            }
          } catch {
            // Redirect still proceeds so the session route can handle verification
          }
          if (tokenRejected) return;
          setStatus("MAGIC LINK GENERATED - REDIRECTING...");
          window.location.href = data.magic_url;
        } else {
          setError("Magic link generated but no redirect URL was returned");
        }
      } else {
        setError(data.error ?? "Failed to generate magic link");
      }
    } catch (err) {
      setError(
        err instanceof Error ? err.message : "Failed to generate magic link",
      );
    } finally {
      setIsLoading(false);
    }
  };

  const handlePasswordSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    setIsLoading(true);
    setError(null);
    const token = turnstileToken ?? undefined;
    try {
      await login(email, password, totpCode || undefined, token);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to sign in");
    } finally {
      setIsLoading(false);
      resetTurnstile();
    }
  };

  return (
    <div className="w-full h-screen bg-[var(--background)] flex items-center justify-center text-[var(--foreground)] font-mono relative overflow-hidden">
      <ParticleBackground />
      <motion.div
        initial={{ opacity: 0, y: 20 }}
        animate={{ opacity: 1, y: 0 }}
        className="z-10 bg-[var(--surface-card)]/90 backdrop-blur-md p-8 rounded-2xl border border-[var(--border-subtle)] shadow-lg max-w-md w-full"
      >
        <h1 className="text-xl mb-2 font-bold tracking-widest text-[var(--accent)]">
          XAVIER LOGIN
        </h1>
        <p className="text-xs text-[var(--foreground-muted)] mb-6 leading-relaxed uppercase tracking-tighter">
          Connect to the secure cognitive core
        </p>

        <div className="mb-6 p-3 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] space-y-2">
          <label
            htmlFor="xavier-server-url"
            className="block text-[10px] text-[var(--foreground-muted)] uppercase tracking-widest"
          >
            Xavier Server URL
          </label>
          <div className="flex gap-2">
            <input
              id="xavier-server-url"
              type="url"
              value={serverUrl}
              onChange={(e) => setServerUrl(e.target.value)}
              placeholder="https://xavier.example.com"
              disabled={isLoading}
              className="flex-1 min-w-0 bg-[var(--surface-card)] border border-[var(--border-subtle)] text-[var(--foreground)] placeholder:text-[var(--foreground-muted)] rounded-lg p-2 text-xs focus:border-[var(--border-focus)] focus:outline-none transition-colors font-mono"
            />
            <button
              type="button"
              onClick={handleSaveServerUrl}
              disabled={isLoading}
              className="px-3 py-2 rounded-lg bg-[var(--surface-card)] hover:bg-[var(--surface-hover)] border border-[var(--border-subtle)] text-[var(--foreground)] text-[10px] uppercase tracking-widest disabled:opacity-50 transition-colors"
            >
              Save URL
            </button>
          </div>
          <p className="text-[9px] text-[var(--foreground-muted)] uppercase tracking-widest break-all">
            Active base: {getApiUrl("") || "same origin"}
          </p>
          {serverMessage && (
            <p className="text-[10px] text-[var(--accent)] break-all">{serverMessage}</p>
          )}
        </div>

        <div
          id="turnstile-container"
          ref={turnstileRef}
          data-testid="turnstile-container"
          className="my-1 flex justify-center min-h-[65px]"
        />

        {!magicLinkAvailable && (
          <div
            data-testid="magic-link-unavailable"
            className="mb-4 p-3 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] text-[10px] text-[var(--foreground-muted)] uppercase tracking-widest leading-relaxed"
          >
            Magic link sign-in is only available on {MAGIC_LINK_ORIGIN}. Use
            password and 2FA for this server.
          </div>
        )}

        {activeMode === "magic" ? (
          <form onSubmit={handleMagicSubmit} className="flex flex-col gap-4">
            <div className="flex flex-col gap-1 w-full">
              <label
                htmlFor="email-input"
                className="text-xs text-[var(--foreground-muted)] uppercase tracking-widest"
              >
                Email
              </label>
              <input
                id="email-input"
                className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] placeholder:text-[var(--foreground-muted)] rounded-lg p-3 text-sm focus:border-[var(--border-focus)] focus:outline-none transition-colors font-mono"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="operator@xavier.local"
                type="email"
                required
                autoComplete="email"
                disabled={isLoading}
              />
            </div>

            {displayedError && (
              <div className="text-red-600 dark:text-red-400 text-[10px] uppercase tracking-widest bg-red-500/10 border border-red-500/20 p-2 rounded-lg">
                {displayedError}
              </div>
            )}

            {status && (
              <div className="text-[var(--accent)] text-[10px] uppercase tracking-widest bg-[var(--accent)]/10 border border-[var(--accent)]/30 p-2 rounded-lg text-center">
                {status}
              </div>
            )}

            <button
              type="submit"
              disabled={isLoading}
              className="w-full bg-[var(--accent)] text-[var(--accent-foreground)] font-bold text-sm tracking-widest py-3 rounded-lg hover:brightness-110 transition-all mt-4 disabled:opacity-50"
            >
              {isLoading ? "GENERATING..." : "INITIALIZE SESSION"}
            </button>

            <div className="mt-4 flex flex-col items-center">
              <button
                type="button"
                onClick={() => {
                  setError(null);
                  setStatus(null);
                  setMode("password");
                }}
                className="text-[11px] text-[var(--accent)] hover:brightness-110 transition-colors underline uppercase tracking-wider"
              >
                Otros métodos de acceso (Contraseña / 2FA)
              </button>
            </div>
          </form>
        ) : (
          <form onSubmit={handlePasswordSubmit} className="flex flex-col gap-4">
            <div className="flex flex-col gap-1 w-full">
              <label
                htmlFor="email-input"
                className="text-xs text-[var(--foreground-muted)] uppercase tracking-widest"
              >
                Email
              </label>
              <input
                id="email-input"
                className="w-full bg-[var(--surface)] border border-[var(--border-subtle)] text-[var(--foreground)] placeholder:text-[var(--foreground-muted)] rounded-lg p-3 text-sm focus:border-[var(--border-focus)] focus:outline-none transition-colors font-mono"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="operator@xavier.local"
                type="email"
                required
                autoComplete="email"
                disabled={isLoading}
              />
            </div>

            <PasswordInput
              id="password-input"
              label="Password"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              required
              disabled={isLoading}
            />

            {requires2FA && (
              <motion.div
                initial={{ opacity: 0, height: 0 }}
                animate={{ opacity: 1, height: "auto" }}
                className="flex flex-col gap-2 mt-2"
              >
                <label className="text-xs text-[var(--accent)] uppercase tracking-widest text-center mb-2">
                  Enter 2FA Code
                </label>
                <TwoFactorInput
                  value={totpCode}
                  onChange={setTotpCode}
                  length={8}
                />
                <p className="text-[10px] text-[var(--foreground-muted)] text-center uppercase tracking-widest">
                  6-digit authenticator code, or an 8-digit backup code
                </p>
              </motion.div>
            )}

            {displayedError && (
              <div className="text-red-600 dark:text-red-400 text-[10px] uppercase tracking-widest bg-red-500/10 border border-red-500/20 p-2 rounded-lg">
                {displayedError}
              </div>
            )}

            <button
              type="submit"
              disabled={isLoading}
              className="w-full bg-[var(--accent)] text-[var(--accent-foreground)] font-bold text-sm tracking-widest py-3 rounded-lg hover:brightness-110 transition-all mt-4 disabled:opacity-50"
            >
              {isLoading ? "VERIFYING..." : "INITIALIZE SESSION"}
            </button>

            <div className="mt-4 flex flex-col gap-3 items-center">
              {magicLinkAvailable && (
                <button
                  type="button"
                  onClick={() => {
                    setError(null);
                    setStatus(null);
                    setMode("magic");
                  }}
                  className="text-[11px] text-[var(--foreground-muted)] hover:text-[var(--foreground)] transition-colors underline uppercase tracking-wider"
                >
                  ← Volver a acceso por Magic Link
                </button>
              )}
              <div className="flex gap-4 mt-2">
                <button
                  type="button"
                  onClick={() => (window.location.hash = "#/register")}
                  className="text-[10px] text-[var(--foreground-muted)] hover:text-[var(--accent)] transition-colors uppercase tracking-widest"
                >
                  Register new operator
                </button>
                <button
                  type="button"
                  onClick={() => (window.location.hash = "#/recovery")}
                  className="text-[10px] text-[var(--foreground-muted)] hover:text-[var(--accent)] transition-colors uppercase tracking-widest"
                >
                  Forgot access credentials?
                </button>
              </div>
            </div>
          </form>
        )}

        <p className="mt-8 text-[10px] text-[var(--foreground-muted)] text-center uppercase tracking-widest leading-relaxed">
          {activeMode === "magic"
            ? "No passwords. No accounts to recover. A one-time link is sent to your inbox."
            : "Protected by Argon2id cryptographic password hashing and RFC 6238 TOTP 2FA."}
        </p>
      </motion.div>
    </div>
  );
};
