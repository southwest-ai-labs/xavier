/**
 * @file AuthProvider.tsx
 * @description Canonical client-side authentication provider and state manager for the application.
 *
 * This file contains the primary authentication store (`useAuthStore`) using Zustand
 * and the corresponding React context provider (`AuthProvider`). It manages authentication state
 * (tokens, user profile, 2FA status) and core authentication flows (login, register, logout, session refresh).
 *
 * It communicates with the backend's authentication module (prefixed under `/auth/*`) via the `authClient` API client.
 *
 * Canonical for:
 * - App.tsx routes (default root, login, register, 2FA setup/backup, recovery, master-key)
 * - Shared state access via `useAuthStore` across the React component tree
 */

import type React from "react";
import { createContext, useEffect } from "react";
import { create } from "zustand";
import {
	AuthApiError,
	authClient,
	type RefreshResponse,
} from "../api/authClient";
import {
	authorizedFetch,
	bindApiToken,
	bindLocalDesktopToken,
	bindTokenOrigin,
	clearApiTokenBinding,
	getEffectiveApiOrigin,
	isApiTokenValidForCurrentOrigin,
	isTrustedDesktopOrigin,
	REMOTE_URL_KEY,
	sanitizeTokenForCurrentOrigin,
} from "../api/client";
import type { AuthState, User } from "../types";

// SECURITY: the panel authenticates purely via the /auth/* session (cookie/token flow) —
// never by embedding a raw API token into the built JS bundle. A prior panel deploy shipped
// a build-time master-key env var inlined into the production bundle (a real leak vector,
// since anyone with the built JS could read the master key in plaintext); that env var and
// every read of it have been removed. `token` (used as X-Xavier-Token on panel/* routes) is
// now always sourced from `accessToken`, the operator's raw JWT minted by /auth/login or
// /auth/refresh — see src/types.ts's AuthState.token comment.
// Persistence: ONLY the refresh token is kept, in sessionStorage (`xavier.rt`), so a page
// reload can restore the session via /auth/refresh. sessionStorage is per-tab and cleared when
// the tab closes; the token is rotated on every refresh and removed on logout or failed refresh.
// The access token (JWT) is never persisted — it lives in memory only.
const RT_KEY = "xavier.rt";
const readRt = (): string | null => {
	try {
		const raw = sessionStorage.getItem(RT_KEY);
		if (!raw) return null;
		let parsed: unknown;
		try {
			parsed = JSON.parse(raw);
		} catch {
			// Legacy plain refresh token without origin provenance: it cannot be
			// bound safely, so reject it, delete it and require re-login.
			sessionStorage.removeItem(RT_KEY);
			return null;
		}
		if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
			const { origin, token } = parsed as { origin?: unknown; token?: unknown };
			if (
				typeof origin === "string" &&
				typeof token === "string" &&
				token.trim().length > 0
			) {
				if (origin !== getEffectiveApiOrigin()) {
					// The stored refresh token belongs to another server origin.
					sessionStorage.removeItem(RT_KEY);
					return null;
				}
				bindTokenOrigin(token, origin);
				return token;
			}
		}
		// Malformed bound shape: fail closed and drop it.
		sessionStorage.removeItem(RT_KEY);
		return null;
	} catch {
		return null;
	}
};
const writeRt = (rt: string | null | undefined, origin: string) => {
	try {
		if (rt) {
			const boundOrigin = origin.trim();
			if (!boundOrigin || boundOrigin !== getEffectiveApiOrigin()) {
				// Credentials minted for a previous origin must never be stored
				// as active credentials for the current one.
				sessionStorage.removeItem(RT_KEY);
				return;
			}
			bindTokenOrigin(rt, boundOrigin);
			sessionStorage.setItem(
				RT_KEY,
				JSON.stringify({ origin: boundOrigin, token: rt }),
			);
		} else {
			sessionStorage.removeItem(RT_KEY);
		}
	} catch {
		// storage unavailable: session simply won't survive reloads
	}
};

const clearedSessionState = {
	user: null,
	token: null,
	accessToken: null,
	refreshToken: null,
	isAuthenticated: false,
	isVerifyingSession: false,
	requires2FA: false,
	pendingBackupCodes: null,
	sessionError: null,
};

/** Drop the current tab session and never keep credentials for another origin. */
function discardSession(set: (partial: Partial<AuthStore>) => void) {
	clearApiTokenBinding();
	writeRt(null, "");
	set(clearedSessionState);
}

/**
 * A response arrived after the active origin changed: record its tokens as
 * belonging to the origin they were requested from, discard the response, and
 * leave any session belonging to the current origin untouched.
 */
function discardCredentialsFromOrigin(
	accessToken: string | null | undefined,
	refreshToken: string | null | undefined,
	requestOrigin: string,
	get: () => AuthStore,
	set: (partial: Partial<AuthStore>) => void,
) {
	if (accessToken) bindApiToken(accessToken, requestOrigin);
	if (refreshToken) bindTokenOrigin(refreshToken, requestOrigin);
	const currentToken = get().accessToken ?? get().token;
	if (!currentToken || !isApiTokenValidForCurrentOrigin(currentToken)) {
		discardSession(set);
	}
}

function getInitialSession(): {
	token: string | null;
	user: User | null;
	refreshToken: string | null;
	isAuthenticated: boolean;
	isVerifyingSession: boolean;
} {
	// SECURITY [C-1]: Never trust client-side storage (`xavier_desktop_token`,
	// `xavier.rt`, `auth-storage`, `xavier_token`), `__TAURI_INTERNALS__`, or
	// URL hash params synchronously at startup. Session authentication and user
	// role MUST be verified by the backend (`/auth/refresh` or `/auth/status`).
	const inBrowser = typeof window !== "undefined";
	const refreshToken = inBrowser ? readRt() : null;
	return {
		token: null,
		user: null,
		refreshToken,
		isAuthenticated: false,
		isVerifyingSession: inBrowser,
	};
}

const initialSession = getInitialSession();

type SessionVerificationProvenance = "session" | "desktop";

type SessionVerificationOptions = {
	/** Explicit origin that issued the session token. Must equal the effective API origin. */
	issuingOrigin: string;
	provenance?: SessionVerificationProvenance;
};

type AuthStore = AuthState & {
	isVerifyingSession: boolean;
	sessionError: string | null;
	loginWithCode: (email: string, code: string) => Promise<void>;
	setSession: (
		sessionToken: string,
		email: string | undefined,
		tenant: string | undefined,
		issuingOrigin: string,
	) => void;
	verifySessionToken: (
		sessionToken: string,
		email?: string,
		options?: SessionVerificationOptions,
	) => Promise<boolean>;
};

const useAuthStore = create<AuthStore>((set, get) => ({
	user: initialSession.user,
	token: initialSession.token,
	accessToken: initialSession.token,
	refreshToken: initialSession.refreshToken,
	isAuthenticated: initialSession.isAuthenticated,
	isVerifyingSession: initialSession.isVerifyingSession,
	requires2FA: false,
	pendingBackupCodes: null,
	sessionError: null,

	loginWithCode: async (email, code) => {
		const requestOrigin = getEffectiveApiOrigin();
		const response = await authClient.exchange(email, code);
		if (getEffectiveApiOrigin() !== requestOrigin) {
			discardCredentialsFromOrigin(
				response.access_token,
				response.refresh_token,
				requestOrigin,
				get,
				set,
			);
			throw new Error("API origin changed during login; credentials discarded");
		}
		if (response.access_token)
			bindApiToken(response.access_token, requestOrigin);
		else clearApiTokenBinding();
		writeRt(response.refresh_token, requestOrigin);
		set({
			user: response.user,
			token: response.access_token ?? null,
			accessToken: response.access_token ?? null,
			refreshToken: response.refresh_token,
			isAuthenticated: true,
			isVerifyingSession: false,
			requires2FA: false,
			sessionError: null,
		});
	},

	verifySessionToken: async (
		sessionToken: string,
		email?: string,
		options?: SessionVerificationOptions,
	) => {
		if (!sessionToken || sessionToken.trim() === "") {
			set({ isVerifyingSession: false });
			return false;
		}
		const issuingOrigin = (options?.issuingOrigin ?? "").trim();
		const requestOrigin = getEffectiveApiOrigin();
		const reject = (message: string) => {
			// Never send or bind a credential whose issuing origin does not
			// equal the effective API origin; surface the rejection in the UI
			// and make sure startup is never left on the "verifying" screen.
			set({ sessionError: message, isVerifyingSession: false });
			return false;
		};
		if (!issuingOrigin || !requestOrigin || issuingOrigin !== requestOrigin) {
			return reject(
				"Session token was issued by a different server; refusing to send it.",
			);
		}
		const provenance: SessionVerificationProvenance =
			options?.provenance ?? "session";
		if (provenance === "desktop" && !isTrustedDesktopOrigin(issuingOrigin)) {
			// Desktop tokens are local credentials bound to the captured native sidecar origin.
			return reject(
				"Desktop credentials may only be sent to the native local sidecar.",
			);
		}
		const cleanToken = sessionToken.trim();
		let safeToken = "";
		if (provenance === "desktop") {
			if (!bindLocalDesktopToken(cleanToken, issuingOrigin)) {
				return reject("Desktop credential does not belong to this server.");
			}
			safeToken = sanitizeTokenForCurrentOrigin(cleanToken);
		} else {
			// Explicit issuing-origin proof: bind only to the issuing origin and
			// reject a token already bound to a different server.
			bindTokenOrigin(cleanToken, issuingOrigin);
			safeToken = sanitizeTokenForCurrentOrigin(cleanToken);
		}
		if (!safeToken) {
			return reject(
				"Session token belongs to a different server; refusing to send it.",
			);
		}
		set({ sessionError: null });
		try {
			// 1. Verify with backend /auth/status using the token as Bearer
			const res = await authorizedFetch("/auth/status", {
				token: safeToken,
				auth: "both",
			});
			if (getEffectiveApiOrigin() !== issuingOrigin) {
				bindApiToken(safeToken, issuingOrigin);
				set({ isVerifyingSession: false });
				return false;
			}
			if (res.ok) {
				const data = (await res.json().catch(() => null)) as {
					status?: string;
					user_id?: string;
					email?: string;
					role?: string;
				} | null;
				if (getEffectiveApiOrigin() !== issuingOrigin) {
					bindApiToken(safeToken, issuingOrigin);
					set({ isVerifyingSession: false });
					return false;
				}
				if (
					data &&
					(data.status === "authenticated" || data.user_id || data.email)
				) {
					const now = Math.floor(Date.now() / 1000);
					const verifiedEmail = data.email || email || "operator@xavier.local";
					const user: User = {
						id: data.user_id || "operator",
						email: verifiedEmail,
						name: verifiedEmail.split("@")[0],
						role: (data.role as any) || "operator",
						created_at: now,
						updated_at: now,
					};
					bindApiToken(safeToken, issuingOrigin);
					writeRt(safeToken, issuingOrigin);
					try {
						localStorage.setItem("xavier_onboarding_completed", "true");
						localStorage.setItem(
							"xavier_security_onboarding_completed",
							"true",
						);
					} catch {}
					set({
						user,
						token: safeToken,
						accessToken: safeToken,
						refreshToken: safeToken,
						isAuthenticated: true,
						isVerifyingSession: false,
						requires2FA: false,
						sessionError: null,
					});
					return true;
				}
			}

			// 2. Fallback: if sessionToken is an exchange code
			if (email && safeToken.length <= 32) {
				if (getEffectiveApiOrigin() !== issuingOrigin) {
					bindApiToken(safeToken, issuingOrigin);
					set({ isVerifyingSession: false });
					return false;
				}
				try {
					const loginRes = await authClient.exchange(email, safeToken);
					if (getEffectiveApiOrigin() !== issuingOrigin) {
						discardCredentialsFromOrigin(
							loginRes.access_token,
							loginRes.refresh_token,
							issuingOrigin,
							get,
							set,
						);
						set({ isVerifyingSession: false });
						return false;
					}
					if (loginRes.access_token)
						bindApiToken(loginRes.access_token, issuingOrigin);
					else clearApiTokenBinding();
					writeRt(loginRes.refresh_token, issuingOrigin);
					set({
						user: loginRes.user,
						token: loginRes.access_token ?? null,
						accessToken: loginRes.access_token ?? null,
						refreshToken: loginRes.refresh_token,
						isAuthenticated: true,
						isVerifyingSession: false,
						requires2FA: false,
						sessionError: null,
					});
					return true;
				} catch {}
			}
		} catch {}
		if (getEffectiveApiOrigin() !== issuingOrigin) {
			bindApiToken(safeToken, issuingOrigin);
			set({ isVerifyingSession: false });
			return false;
		}
		discardSession(set);
		return false;
	},

	setSession: (sessionToken, email, _tenant, issuingOrigin) => {
		// SECURITY [C-1]: Never mark authenticated synchronously before backend verification.
		void get().verifySessionToken(sessionToken, email, { issuingOrigin });
	},

	login: async (email, password, totpCode, turnstileToken) => {
		const requestOrigin = getEffectiveApiOrigin();
		try {
			const response = await authClient.login(
				email,
				password,
				totpCode,
				turnstileToken,
			);
			if (getEffectiveApiOrigin() !== requestOrigin) {
				discardCredentialsFromOrigin(
					response.access_token,
					response.refresh_token,
					requestOrigin,
					get,
					set,
				);
				throw new Error(
					"API origin changed during login; credentials discarded",
				);
			}
			if (response.access_token)
				bindApiToken(response.access_token, requestOrigin);
			else clearApiTokenBinding();
			writeRt(response.refresh_token, requestOrigin);
			set({
				user: response.user,
				token: response.access_token ?? null,
				accessToken: response.access_token ?? null,
				refreshToken: response.refresh_token,
				isAuthenticated: true,
				isVerifyingSession: false,
				requires2FA: false,
				sessionError: null,
			});
		} catch (error) {
			if (getEffectiveApiOrigin() !== requestOrigin) {
				discardCredentialsFromOrigin(null, null, requestOrigin, get, set);
				throw error;
			}
			// `mfa_required` (no/empty code sent yet) and `mfa_invalid` (wrong code) both mean
			// "keep the TOTP field open" — see login_handler in src/auth2/mod.rs.
			if (
				error instanceof AuthApiError &&
				(error.code === "mfa_required" || error.code === "mfa_invalid")
			) {
				set({ requires2FA: true });
			}
			throw error;
		}
	},

	logout: async () => {
		// logout_handler needs the refresh token in the body to revoke it server-side.
		const rawRt = get().refreshToken ?? readRt();
		// Send-time origin check: never send a refresh token to a new server.
		const rt = rawRt ? sanitizeTokenForCurrentOrigin(rawRt) : rawRt;
		const originMismatch = Boolean(rawRt) && !rt;
		clearApiTokenBinding();
		writeRt(null, "");
		try {
			localStorage.removeItem("xavier_desktop_token");
		} catch {}
		if (!originMismatch) {
			await authClient.logout(rt ?? null);
		}
		set(clearedSessionState);
	},

	register: async (email, name, password) => {
		const _response = await authClient.register(email, name, password);
		// After registration, we might want to automatically log in or wait for the user to see the seed phrase
		// The requirement says: "Tras registro exitoso -> mostrar Seed Phrase UNA VEZ"
		// So we don't necessarily set isAuthenticated here.
	},

	refreshSession: async () => {
		const requestOrigin = getEffectiveApiOrigin();
		const rawRt = get().refreshToken ?? readRt();
		const rt = rawRt ? sanitizeTokenForCurrentOrigin(rawRt) : rawRt;
		if (rawRt && !rt) {
			// The stored refresh token belongs to another origin: send nothing.
			discardSession(set);
			return;
		}
		try {
			// Cloudflare mesh web session token - verify against backend status before accepting
			if (rt && rt.startsWith("swal_sess_")) {
				await get().verifySessionToken(rt, undefined, {
					issuingOrigin: requestOrigin,
				});
				return;
			}
			// /auth/refresh returns { access_token, refresh_token } or { token } in test mocks
			const response = (await authClient.refresh(rt)) as RefreshResponse & {
				token?: string;
			};
			const nextToken = response.access_token ?? response.token ?? null;
			const nextRt = response.refresh_token ?? response.token ?? null;
			if (getEffectiveApiOrigin() !== requestOrigin) {
				discardCredentialsFromOrigin(
					nextToken,
					nextRt,
					requestOrigin,
					get,
					set,
				);
				return;
			}
			if (!nextToken) {
				throw new Error("missing access token from /auth/refresh");
			}
			bindApiToken(nextToken, requestOrigin);
			if (nextRt) writeRt(nextRt, requestOrigin);
			set({
				token: nextToken,
				accessToken: nextToken,
				refreshToken: nextRt,
				isAuthenticated: true,
				isVerifyingSession: false,
				sessionError: null,
			});
		} catch (_error) {
			if (getEffectiveApiOrigin() !== requestOrigin) {
				discardCredentialsFromOrigin(null, null, requestOrigin, get, set);
				return;
			}
			// If refresh fails, allow a stored desktop token to authenticate ONLY after
			// backend /auth/status verification (never synthesize admin role client-side)
			// and ONLY against a loopback origin: it is a local desktop credential.
			if (
				typeof window !== "undefined" &&
				isTrustedDesktopOrigin(requestOrigin)
			) {
				let desktopToken: string | null = null;
				try {
					const raw = localStorage.getItem("xavier_desktop_token");
					if (raw && raw.trim().length > 0) {
						desktopToken = raw;
					}
				} catch {}
				if (desktopToken) {
					const verified = await get().verifySessionToken(
						desktopToken,
						undefined,
						{ provenance: "desktop", issuingOrigin: requestOrigin },
					);
					if (verified) return;
					try {
						localStorage.removeItem("xavier_desktop_token");
					} catch {}
					if (getEffectiveApiOrigin() !== requestOrigin) return;
				}
			}
			discardSession(set);
		}
	},

	setPendingBackupCodes: (codes) => set({ pendingBackupCodes: codes }),
}));

export { useAuthStore };

const dropSessionForOriginChange = () => {
	clearApiTokenBinding();
	writeRt(null, "");
	useAuthStore.setState(clearedSessionState);
};

// Register at module scope so the session is dropped on a cross-tab remote-URL
// change even before (or without) AuthProvider mounting its effects.
if (typeof window !== "undefined") {
	window.addEventListener("storage", (event: StorageEvent) => {
		// key === null covers storage.clear().
		if (event.key !== null && event.key !== REMOTE_URL_KEY) return;
		dropSessionForOriginChange();
	});
}

const AuthContext = createContext<ReturnType<typeof useAuthStore> | null>(null);

let inFlightHashVerify: Promise<boolean> | null = null;

export const AuthProvider: React.FC<{ children: React.ReactNode }> = ({
	children,
}) => {
	const refreshSession = useAuthStore((state) => state.refreshSession);
	const verifySessionToken = useAuthStore((state) => state.verifySessionToken);

	useEffect(() => {
		// The effective API origin changed in this tab (operator switched servers):
		// never reuse the previous server's session — drop it and require re-login.
		// Cross-tab changes are handled by the module-scope `storage` listener.
		const onOriginChanged = () => {
			dropSessionForOriginChange();
		};
		window.addEventListener("xavier-api-origin-changed", onOriginChanged);
		return () =>
			window.removeEventListener("xavier-api-origin-changed", onOriginChanged);
	}, []);

	useEffect(() => {
		const parseAndVerifyHash = async (): Promise<boolean> => {
			if (inFlightHashVerify) {
				await inFlightHashVerify;
				return true;
			}
			const h = window.location.hash;
			if (!h.startsWith("#/session")) return false;
			const q = h.indexOf("?");
			if (q < 0) return false;
			const params = new URLSearchParams(h.slice(q + 1));
			const sessionToken = params.get("token");
			const email = params.get("email") || undefined;
			if (!sessionToken) return false;
			try {
				window.history.replaceState(null, "", window.location.pathname);
			} catch {}
			const verifyPromise = verifySessionToken(sessionToken, email, {
				// A `#/session?token=` link is issued by the origin that served this page.
				issuingOrigin: window.location.origin,
			}).finally(() => {
				if (inFlightHashVerify === verifyPromise) {
					inFlightHashVerify = null;
				}
			});
			inFlightHashVerify = verifyPromise;
			await verifyPromise;
			return true;
		};

		const init = async () => {
			const handledHash = await parseAndVerifyHash();
			if (!handledHash) {
				await refreshSession();
			}
		};
		void init();

		const handleHashChange = () => {
			void parseAndVerifyHash();
		};
		window.addEventListener("hashchange", handleHashChange);
		return () => window.removeEventListener("hashchange", handleHashChange);
	}, [refreshSession, verifySessionToken]);

	return (
		<AuthContext.Provider value={useAuthStore}>{children}</AuthContext.Provider>
	);
};
