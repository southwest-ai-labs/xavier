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
import { AuthApiError, authClient, type RefreshResponse } from "../api/authClient";
import {
	bindApiToken,
	clearApiTokenBinding,
	getApiUrl,
	getEffectiveApiOrigin,
	getRemoteUrl,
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
		try {
			const parsed = JSON.parse(raw) as { origin?: unknown; token?: unknown };
			if (
				parsed &&
				typeof parsed === "object" &&
				typeof parsed.origin === "string" &&
				typeof parsed.token === "string"
			) {
				if (parsed.origin !== getEffectiveApiOrigin()) {
					// The stored refresh token belongs to another server origin.
					sessionStorage.removeItem(RT_KEY);
					return null;
				}
				return parsed.token;
			}
		} catch {
			// Legacy raw refresh token without origin binding: only accept it
			// when no remote server has been configured.
		}
		if (getRemoteUrl()) {
			sessionStorage.removeItem(RT_KEY);
			return null;
		}
		return raw;
	} catch {
		return null;
	}
};
const writeRt = (rt: string | null | undefined) => {
	try {
		if (rt) {
			sessionStorage.setItem(
				RT_KEY,
				JSON.stringify({ origin: getEffectiveApiOrigin(), token: rt }),
			);
		} else {
			sessionStorage.removeItem(RT_KEY);
		}
	} catch {
		// storage unavailable: session simply won't survive reloads
	}
};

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

type AuthStore = AuthState & {
	isVerifyingSession: boolean;
	loginWithCode: (email: string, code: string) => Promise<void>;
	setSession: (sessionToken: string, email?: string, tenant?: string) => void;
	verifySessionToken: (sessionToken: string, email?: string) => Promise<boolean>;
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

	loginWithCode: async (email, code) => {
		const response = await authClient.exchange(email, code);
		if (response.access_token) bindApiToken(response.access_token);
		else clearApiTokenBinding();
		writeRt(response.refresh_token);
		set({
			user: response.user,
			token: response.access_token ?? null,
			accessToken: response.access_token ?? null,
			refreshToken: response.refresh_token,
			isAuthenticated: true,
			isVerifyingSession: false,
			requires2FA: false,
		});
	},

	verifySessionToken: async (sessionToken: string, email?: string) => {
		if (!sessionToken || sessionToken.trim() === "") {
			return false;
		}
		try {
			// 1. Verify with backend /auth/status using the token as Bearer
			const res = await fetch(getApiUrl("/auth/status"), {
				headers: {
					Authorization: `Bearer ${sessionToken}`,
					"X-Xavier-Token": sessionToken,
				},
			});
			if (res.ok) {
				const data = (await res.json().catch(() => null)) as {
					status?: string;
					user_id?: string;
					email?: string;
					role?: string;
				} | null;
				if (data && (data.status === "authenticated" || data.user_id || data.email)) {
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
					bindApiToken(sessionToken);
					writeRt(sessionToken);
					try {
						localStorage.setItem("xavier_onboarding_completed", "true");
						localStorage.setItem("xavier_security_onboarding_completed", "true");
					} catch {}
					set({
						user,
						token: sessionToken,
						accessToken: sessionToken,
						refreshToken: sessionToken,
						isAuthenticated: true,
						isVerifyingSession: false,
						requires2FA: false,
					});
					return true;
				}
			}

			// 2. Fallback: if sessionToken is an exchange code
			if (email && sessionToken.length <= 32) {
				try {
					const loginRes = await authClient.exchange(email, sessionToken);
					if (loginRes.access_token) bindApiToken(loginRes.access_token);
					else clearApiTokenBinding();
					writeRt(loginRes.refresh_token);
					set({
						user: loginRes.user,
						token: loginRes.access_token ?? null,
						accessToken: loginRes.access_token ?? null,
						refreshToken: loginRes.refresh_token,
						isAuthenticated: true,
						isVerifyingSession: false,
						requires2FA: false,
					});
					return true;
				} catch {}
			}
		} catch {}
		clearApiTokenBinding();
		writeRt(null);
		set({
			user: null,
			token: null,
			accessToken: null,
			refreshToken: null,
			isAuthenticated: false,
			isVerifyingSession: false,
		});
		return false;
	},

	setSession: (sessionToken, email, _tenant) => {
		// SECURITY [C-1]: Never mark authenticated synchronously before backend verification.
		void get().verifySessionToken(sessionToken, email);
	},

	login: async (email, password, totpCode, turnstileToken) => {
		try {
			const response = await authClient.login(email, password, totpCode, turnstileToken);
			if (response.access_token) bindApiToken(response.access_token);
			else clearApiTokenBinding();
			writeRt(response.refresh_token);
			set({
				user: response.user,
				token: response.access_token ?? null,
				accessToken: response.access_token ?? null,
				refreshToken: response.refresh_token,
				isAuthenticated: true,
				isVerifyingSession: false,
				requires2FA: false,
			});
		} catch (error) {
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
		const rt = get().refreshToken ?? readRt();
		clearApiTokenBinding();
		writeRt(null);
		try {
			localStorage.removeItem("xavier_desktop_token");
		} catch {}
		await authClient.logout(rt);
		set({
			user: null,
			token: null,
			accessToken: null,
			refreshToken: null,
			isAuthenticated: false,
			isVerifyingSession: false,
			requires2FA: false,
			pendingBackupCodes: null,
		});
	},

	register: async (email, name, password) => {
		const _response = await authClient.register(email, name, password);
		// After registration, we might want to automatically log in or wait for the user to see the seed phrase
		// The requirement says: "Tras registro exitoso -> mostrar Seed Phrase UNA VEZ"
		// So we don't necessarily set isAuthenticated here.
	},

	refreshSession: async () => {
		try {
			const rt = get().refreshToken ?? readRt();
			// Cloudflare mesh web session token - verify against backend status before accepting
			if (rt && rt.startsWith("swal_sess_")) {
				await get().verifySessionToken(rt);
				return;
			}
			// /auth/refresh returns { access_token, refresh_token } or { token } in test mocks
			const response = (await authClient.refresh(rt)) as RefreshResponse & {
				token?: string;
			};
			const nextToken = response.access_token ?? response.token ?? null;
			const nextRt = response.refresh_token ?? response.token ?? null;
			if (!nextToken) {
				throw new Error("missing access token from /auth/refresh");
			}
			bindApiToken(nextToken);
			if (nextRt) writeRt(nextRt);
			set({
				token: nextToken,
				accessToken: nextToken,
				refreshToken: nextRt,
				isAuthenticated: true,
				isVerifyingSession: false,
			});
		} catch (_error) {
			// If refresh fails, allow a stored desktop token to authenticate ONLY after
			// backend /auth/status verification (never synthesize admin role client-side).
			if (typeof window !== "undefined") {
				let desktopToken: string | null = null;
				try {
					const raw = localStorage.getItem("xavier_desktop_token");
					if (raw && raw.trim().length > 0) {
						desktopToken = raw;
					}
				} catch {}
				if (desktopToken) {
					const verified = await get().verifySessionToken(desktopToken);
					if (verified) return;
					try {
						localStorage.removeItem("xavier_desktop_token");
					} catch {}
				}
			}
			clearApiTokenBinding();
			writeRt(null);
			set({
				user: null,
				token: null,
				accessToken: null,
				refreshToken: null,
				isAuthenticated: false,
				isVerifyingSession: false,
			});
		}
	},

	setPendingBackupCodes: (codes) => set({ pendingBackupCodes: codes }),
}));

export { useAuthStore };

const AuthContext = createContext<ReturnType<typeof useAuthStore> | null>(null);

let inFlightHashVerify: Promise<boolean> | null = null;

export const AuthProvider: React.FC<{ children: React.ReactNode }> = ({
	children,
}) => {
	const refreshSession = useAuthStore((state) => state.refreshSession);
	const verifySessionToken = useAuthStore((state) => state.verifySessionToken);

	useEffect(() => {
		// The effective API origin changed (operator switched servers): never
		// reuse the previous server's session — drop it and require re-login.
		const onOriginChanged = () => {
			clearApiTokenBinding();
			writeRt(null);
			useAuthStore.setState({
				user: null,
				token: null,
				accessToken: null,
				refreshToken: null,
				isAuthenticated: false,
				isVerifyingSession: false,
				requires2FA: false,
				pendingBackupCodes: null,
			});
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
			const verifyPromise = verifySessionToken(sessionToken, email).finally(() => {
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
