import { ChevronDown } from "lucide-react";
import { motion } from "motion/react";
import type React from "react";
import { useEffect, useState } from "react";
import ParticleBackground from "../components/ParticleBackground";
import { PasswordInput } from "../components/PasswordInput";
import { TwoFactorInput } from "../components/TwoFactorInput";
import { FormError } from "../components/ui/FormError";
import { InlineAlert } from "../components/ui/InlineAlert";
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

function getServerSummary(activeBase: string): string {
  if (!activeBase) return "Same origin";
  try {
    return new URL(activeBase).host || activeBase;
  } catch {
    return activeBase;
  }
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
  const [serverSettingsOpen, setServerSettingsOpen] = useState(false);
  const [isLoading, setIsLoading] = useState(false);
  const {
    enabled: turnstileEnabled,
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
  const activeApiBase = getApiUrl("");
  const serverSummary = getServerSummary(activeApiBase);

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
    <div className="relative min-h-screen w-full flex items-center justify-center bg-[var(--background,#111215)] text-[var(--foreground,#e5e7eb)] font-sans overflow-y-auto overflow-x-hidden px-4 py-8">
      <ParticleBackground />
      <motion.main
        initial={{ opacity: 0, y: 16 }}
        animate={{ opacity: 1, y: 0 }}
        className="relative z-10 w-full max-w-[420px] rounded-2xl bg-[var(--surface,#191a1e)]/95 border border-[var(--border-subtle,rgba(255,255,255,0.08))] shadow-2xl shadow-black/60 backdrop-blur-md p-8 sm:p-10"
      >
        <header className="mb-8">
          <h1 className="text-2xl font-semibold tracking-tight text-[var(--foreground,#e5e7eb)]">
            Xavier
          </h1>
          <p className="mt-1.5 text-sm text-[var(--foreground-muted,#8c909b)]">
            Sign in to your workspace
          </p>
        </header>

        {activeMode === "magic" ? (
          <form onSubmit={handleMagicSubmit} className="space-y-5">
            <div>
              <label
                htmlFor="email-input"
                className="block text-sm font-medium text-[var(--foreground,#e5e7eb)]/85 mb-2"
              >
                Email
              </label>
              <input
                id="email-input"
                className="w-full rounded-lg bg-[var(--background,#111215)] border border-[var(--border-subtle,rgba(255,255,255,0.08))] px-3.5 py-2.5 text-sm text-[var(--foreground,#e5e7eb)] placeholder-[var(--foreground-muted,#8c909b)]/70 transition-colors focus:border-[var(--border-focus,#3b82f6)] focus:outline-none focus:ring-2 focus:ring-[var(--border-focus,#3b82f6)]/20"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="operator@xavier.local"
                type="email"
                required
                autoComplete="email"
                disabled={isLoading}
                aria-invalid={Boolean(displayedError)}
                aria-describedby={displayedError ? "login-magic-error" : undefined}
              />
            </div>

            {turnstileEnabled && (
              <div
                id="turnstile-container"
                ref={turnstileRef}
                data-testid="turnstile-container"
                className="flex justify-center min-h-[65px]"
              />
            )}

            <FormError
              id="login-magic-error"
              message={displayedError}
              className="text-red-400 text-xs bg-red-500/10 border border-red-500/20 px-3 py-2.5 rounded-lg leading-relaxed"
            />

            <InlineAlert
              variant="status"
              message={status}
              className="text-emerald-400 text-xs bg-emerald-500/10 border border-emerald-500/25 px-3 py-2.5 rounded-lg text-center"
            />

            <div className="pt-1">
              <button
                type="submit"
                disabled={isLoading}
                className="w-full rounded-lg bg-[var(--accent,#3b82f6)] hover:bg-[#2563eb] px-4 py-2.5 text-sm font-medium text-[var(--accent-foreground,#ffffff)] shadow-sm shadow-blue-600/20 transition-all focus:outline-none focus:ring-2 focus:ring-[var(--border-focus,#3b82f6)]/40 focus:ring-offset-2 focus:ring-offset-[var(--surface,#191a1e)] disabled:opacity-50"
              >
                {isLoading ? "Sending link..." : "Sign in"}
              </button>
            </div>

            <div className="mt-6 flex flex-col items-center gap-4">
              <button
                type="button"
                onClick={() => {
                  setError(null);
                  setStatus(null);
                  setMode("password");
                }}
                className="text-sm text-[var(--foreground-muted,#8c909b)] hover:text-[var(--foreground,#e5e7eb)] transition-colors"
              >
                Otros métodos de acceso (Contraseña / 2FA)
              </button>
              <p className="text-center text-xs leading-relaxed text-[var(--foreground-muted,#8c909b)]">
                No passwords. No accounts to recover. A one-time link is sent to
                your inbox.
              </p>
            </div>
          </form>
        ) : (
          <form onSubmit={handlePasswordSubmit} className="space-y-5">
            <div>
              <label
                htmlFor="email-input"
                className="block text-sm font-medium text-[var(--foreground,#e5e7eb)]/85 mb-2"
              >
                Email
              </label>
              <input
                id="email-input"
                className="w-full rounded-lg bg-[var(--background,#111215)] border border-[var(--border-subtle,rgba(255,255,255,0.08))] px-3.5 py-2.5 text-sm text-[var(--foreground,#e5e7eb)] placeholder-[var(--foreground-muted,#8c909b)]/70 transition-colors focus:border-[var(--border-focus,#3b82f6)] focus:outline-none focus:ring-2 focus:ring-[var(--border-focus,#3b82f6)]/20"
                value={email}
                onChange={(e) => setEmail(e.target.value)}
                placeholder="operator@xavier.local"
                type="email"
                required
                autoComplete="email"
                disabled={isLoading}
                aria-invalid={Boolean(displayedError)}
                aria-describedby={displayedError ? "login-password-error" : undefined}
              />
            </div>

            <PasswordInput
              id="password-input"
              label="Password"
              variant="studio"
              placeholder="••••••••••••"
              value={password}
              onChange={(e) => setPassword(e.target.value)}
              autoComplete="current-password"
              required
              disabled={isLoading}
              aria-invalid={Boolean(displayedError)}
              aria-describedby={displayedError ? "login-password-error" : undefined}
            />

            {requires2FA && (
              <motion.div
                initial={{ opacity: 0, height: 0 }}
                animate={{ opacity: 1, height: "auto" }}
                className="flex flex-col gap-2 pt-1"
              >
                <p className="text-sm font-medium text-[var(--accent,#3b82f6)] text-center">
                  Enter 2FA Code
                </p>
                <TwoFactorInput
                  id="login-totp-input"
                  value={totpCode}
                  onChange={setTotpCode}
                  length={8}
                  aria-invalid={Boolean(displayedError)}
                  aria-describedby={displayedError ? "login-password-error" : undefined}
                />
                <p className="text-xs text-[var(--foreground-muted,#8c909b)] text-center">
                  6-digit authenticator code, or an 8-digit backup code
                </p>
              </motion.div>
            )}

            {turnstileEnabled && (
              <div
                id="turnstile-container"
                ref={turnstileRef}
                data-testid="turnstile-container"
                className="flex justify-center min-h-[65px]"
              />
            )}

            <FormError
              id="login-password-error"
              message={displayedError}
              className="text-red-400 text-xs bg-red-500/10 border border-red-500/20 px-3 py-2.5 rounded-lg leading-relaxed"
            />

            <div className="pt-1">
              <button
                type="submit"
                disabled={isLoading}
                className="w-full rounded-lg bg-[var(--accent,#3b82f6)] hover:bg-[#2563eb] px-4 py-2.5 text-sm font-medium text-[var(--accent-foreground,#ffffff)] shadow-sm shadow-blue-600/20 transition-all focus:outline-none focus:ring-2 focus:ring-[var(--border-focus,#3b82f6)]/40 focus:ring-offset-2 focus:ring-offset-[var(--surface,#191a1e)] disabled:opacity-50"
              >
                {isLoading ? "Signing in..." : "Sign in"}
              </button>
            </div>

            <div className="mt-6 flex flex-col gap-3 items-center">
              {magicLinkAvailable && (
                <button
                  type="button"
                  onClick={() => {
                    setError(null);
                    setStatus(null);
                    setMode("magic");
                  }}
                  className="text-xs text-[var(--foreground-muted,#8c909b)] hover:text-[var(--foreground,#e5e7eb)] transition-colors"
                >
                  ← Volver a acceso por Magic Link
                </button>
              )}
              <div className="flex items-center justify-center gap-6 text-sm">
                <button
                  type="button"
                  onClick={() => (window.location.hash = "#/register")}
                  className="text-[var(--foreground-muted,#8c909b)] hover:text-[var(--foreground,#e5e7eb)] transition-colors"
                >
                  Create account
                </button>
                <button
                  type="button"
                  onClick={() => (window.location.hash = "#/recovery")}
                  className="text-[var(--foreground-muted,#8c909b)] hover:text-[var(--foreground,#e5e7eb)] transition-colors"
                >
                  Forgot password?
                </button>
              </div>
            </div>

            {!magicLinkAvailable && (
              <p
                data-testid="magic-link-unavailable"
                className="mt-4 text-center text-xs leading-relaxed text-[var(--foreground-muted,#8c909b)]"
              >
                Password and 2FA sign-in for this server. Magic link is
                available on {MAGIC_LINK_ORIGIN}.
              </p>
            )}
          </form>
        )}

        <div className="mt-7 pt-5 border-t border-[var(--border-subtle,rgba(255,255,255,0.08))]">
          <button
            type="button"
            id="server-settings-toggle"
            aria-expanded={serverSettingsOpen}
            aria-controls="server-settings-panel"
            onClick={() => setServerSettingsOpen((open) => !open)}
            className="w-full flex items-center justify-between gap-2 text-xs text-[var(--foreground-muted,#8c909b)] hover:text-[var(--foreground,#e5e7eb)] transition-colors focus:outline-none"
          >
            <span className="truncate">
              Server settings · {serverSummary}
            </span>
            <ChevronDown
              size={14}
              aria-hidden="true"
              className={`shrink-0 transition-transform duration-200 ${serverSettingsOpen ? "rotate-180" : ""}`}
            />
          </button>

          {serverSettingsOpen && (
            <div id="server-settings-panel" className="mt-3 space-y-2">
              <label
                htmlFor="xavier-server-url"
                className="block text-xs font-medium text-[var(--foreground-muted,#8c909b)]"
              >
                Xavier server URL
              </label>
              <div className="flex gap-2">
                <input
                  id="xavier-server-url"
                  type="url"
                  value={serverUrl}
                  onChange={(e) => setServerUrl(e.target.value)}
                  placeholder="https://xavier.example.com"
                  disabled={isLoading}
                  className="flex-1 min-w-0 rounded-lg bg-[var(--background,#111215)] border border-[var(--border-subtle,rgba(255,255,255,0.08))] px-3 py-1.5 text-xs text-[var(--foreground,#e5e7eb)] placeholder-[var(--foreground-muted,#8c909b)]/70 focus:border-[var(--border-focus,#3b82f6)] focus:outline-none focus:ring-2 focus:ring-[var(--border-focus,#3b82f6)]/20"
                />
                <button
                  type="button"
                  onClick={handleSaveServerUrl}
                  disabled={isLoading}
                  className="rounded-lg bg-[var(--surface-hover,rgba(255,255,255,0.05))] hover:bg-[var(--surface-active,rgba(255,255,255,0.09))] border border-[var(--border-subtle,rgba(255,255,255,0.08))] px-3 py-1.5 text-xs font-medium text-[var(--foreground,#e5e7eb)] transition-colors disabled:opacity-50"
                >
                  Save
                </button>
              </div>
              <p className="text-[11px] text-[var(--foreground-muted,#8c909b)] break-all">
                Active base: {activeApiBase || "same origin"}
              </p>
              {serverMessage && (
                <p className="text-xs text-[var(--accent,#3b82f6)] break-all">
                  {serverMessage}
                </p>
              )}
            </div>
          )}
        </div>
      </motion.main>
    </div>
  );
};
