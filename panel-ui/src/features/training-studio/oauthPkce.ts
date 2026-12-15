/**
 * oauthPkce.ts — Google OAuth 2.0 Authorization Code + PKCE for a PUBLIC web client.
 *
 * Guarantees:
 *   - Requests exactly the minimal scope `https://www.googleapis.com/auth/drive.file`
 *     (the panel can only see files it created/opened, never the rest of the Drive).
 *   - NEVER handles a client secret: there is no `client_secret` field in the token
 *     exchange body. Google's public-client flow validates the PKCE verifier instead.
 *   - Fails closed: a missing/malformed `VITE_GOOGLE_OAUTH_CLIENT_ID`, a non-secure
 *     context, a state mismatch, or a token whose granted scopes do not include
 *     `drive.file` all abort before any Drive call happens.
 *   - The DEFAULTS are reported honestly: when the build has no client id the panel
 *     says "no configurado" instead of pretending an integration exists.
 *
 * `VITE_GOOGLE_OAUTH_CLIENT_ID` is a public OAuth client identifier (it is embedded in
 * every browser redirect URL, by design). It must never hold a secret or an API token;
 * `useApiToken.ts` documents the same rule for `VITE_*` values in this panel.
 */

import { REQUIRED_DRIVE_OAUTH_SCOPE } from "./types.js";

export const GOOGLE_OAUTH_AUTHORIZE_ENDPOINT =
  "https://accounts.google.com/o/oauth2/v2/auth";

export const GOOGLE_OAUTH_TOKEN_ENDPOINT = "https://oauth2.googleapis.com/token";

/** sessionStorage key for the pending PKCE verifier/state pair. */
export const PKCE_PENDING_STORAGE_KEY = "xavier_studio_pkce_pending";

/** A PKCE roundtrip must complete within 10 minutes (RFC 7636 recommends a short TTL). */
export const PKCE_MAX_AGE_MS = 10 * 60 * 1000;

/**
 * Google web OAuth client ids look like
 * `123456789012-abcdefghijklmnopqrstuvwxyz012345.apps.googleusercontent.com`.
 */
const GOOGLE_WEB_CLIENT_ID_PATTERN =
  /^\d{6,}-[a-z0-9_-]{16,}\.apps\.googleusercontent\.com$/i;

export interface StudioOAuthEnv {
  readonly VITE_GOOGLE_OAUTH_CLIENT_ID?: string;
}

export type StudioOAuthAvailability =
  | {
      readonly available: true;
      readonly clientId: string;
      readonly redirectUri: string;
    }
  | { readonly available: false; readonly reason: string };

export interface ResolveOAuthInput {
  readonly env: StudioOAuthEnv;
  readonly locationHref: string;
  readonly isSecureContext: boolean;
}

function originPath(href: string): string | null {
  try {
    const url = new URL(href);
    // redirect_uri must be a stable, registered URL: never carry query/hash.
    return `${url.origin}${url.pathname}`;
  } catch {
    return null;
  }
}

/**
 * Decides whether the real PKCE flow can run in this build/runtime.
 * Returns an explicit reason when it cannot, so the UI can be honest.
 */
export function resolveStudioOAuthAvailability(
  input: ResolveOAuthInput,
): StudioOAuthAvailability {
  const clientId = (input.env.VITE_GOOGLE_OAUTH_CLIENT_ID ?? "").trim();
  if (clientId.length === 0) {
    return {
      available: false,
      reason:
        "VITE_GOOGLE_OAUTH_CLIENT_ID no está definido en este build: la conexión a Google Drive (drive.file) no está configurada y no se envía nada a terceros.",
    };
  }
  if (!GOOGLE_WEB_CLIENT_ID_PATTERN.test(clientId)) {
    return {
      available: false,
      reason:
        "VITE_GOOGLE_OAUTH_CLIENT_ID no tiene formato de cliente OAuth web de Google: se rechaza para no redirigir datos a un destino no verificado.",
    };
  }

  let url: URL;
  try {
    url = new URL(input.locationHref);
  } catch {
    return {
      available: false,
      reason:
        "La URL actual del panel no es válida: no se puede construir el redirect_uri de OAuth.",
    };
  }

  const isLocalhostHost = url.hostname === "localhost" || url.hostname === "127.0.0.1";
  if (url.protocol !== "https:" && !isLocalhostHost) {
    return {
      available: false,
      reason:
        "OAuth PKCE exige HTTPS (o localhost) para operar con WebCrypto y un redirect_uri registrado.",
    };
  }
  if (!input.isSecureContext) {
    return {
      available: false,
      reason:
        "El contexto actual no es seguro (window.isSecureContext = false): WebCrypto PKCE no está disponible.",
    };
  }

  const redirectUri = originPath(input.locationHref);
  if (!redirectUri) {
    return {
      available: false,
      reason: "No se pudo derivar el redirect_uri de OAuth desde la URL actual.",
    };
  }

  return { available: true, clientId, redirectUri };
}

export interface PkcePair {
  readonly verifier: string;
  readonly challenge: string;
}

function toBase64Url(bytes: Uint8Array): string {
  let binary = "";
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return globalThis
    .btoa(binary)
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/, "");
}

/**
 * Builds a PKCE verifier/challenge pair (S256). `randomBytes` exists only so tests can
 * pin the RFC 7636 Appendix B vector; production always uses `crypto.getRandomValues`.
 */
export async function createPkcePair(randomBytes?: Uint8Array): Promise<PkcePair> {
  const bytes =
    randomBytes ?? globalThis.crypto.getRandomValues(new Uint8Array(32));
  if (bytes.byteLength < 32) {
    throw new Error(
      "PKCE code_verifier necesita al menos 32 bytes aleatorios (RFC 7636 §4.1).",
    );
  }
  const verifier = toBase64Url(bytes);
  if (!/^[A-Za-z0-9\-._~]{43,128}$/.test(verifier)) {
    throw new Error("PKCE code_verifier generado fuera del alfabeto permitido.");
  }
  const digest = await globalThis.crypto.subtle.digest(
    "SHA-256",
    new TextEncoder().encode(verifier),
  );
  return { verifier, challenge: toBase64Url(new Uint8Array(digest)) };
}

/** Random `state` value used to bind the redirect back to this browser session. */
export function createOAuthState(randomBytes?: Uint8Array): string {
  const bytes =
    randomBytes ?? globalThis.crypto.getRandomValues(new Uint8Array(16));
  return toBase64Url(bytes);
}

export interface AuthorizationRequestInput {
  readonly clientId: string;
  readonly redirectUri: string;
  readonly challenge: string;
  readonly state: string;
  readonly loginHint?: string;
}

/** Builds the Google consent URL for the minimal `drive.file` scope only. */
export function buildPkceAuthorizationUrl(
  input: AuthorizationRequestInput,
): string {
  if (!GOOGLE_WEB_CLIENT_ID_PATTERN.test(input.clientId.trim())) {
    throw new Error(
      "client_id de OAuth inválido: se esperaba un cliente web .apps.googleusercontent.com.",
    );
  }
  if (!/^[A-Za-z0-9_-]{43}$/.test(input.challenge)) {
    throw new Error(
      "code_challenge inválido: se esperaba el digest base64url (43 chars) de SHA-256.",
    );
  }
  if (input.state.trim().length < 16) {
    throw new Error("state de OAuth demasiado corto: no se puede proteger el redirect.");
  }
  const redirectUri = originPath(input.redirectUri);
  if (!redirectUri) {
    throw new Error("redirect_uri inválido para el flujo OAuth PKCE.");
  }

  const url = new URL(GOOGLE_OAUTH_AUTHORIZE_ENDPOINT);
  url.searchParams.set("client_id", input.clientId.trim());
  url.searchParams.set("redirect_uri", redirectUri);
  url.searchParams.set("response_type", "code");
  url.searchParams.set("scope", REQUIRED_DRIVE_OAUTH_SCOPE);
  url.searchParams.set("code_challenge", input.challenge);
  url.searchParams.set("code_challenge_method", "S256");
  url.searchParams.set("state", input.state);
  url.searchParams.set("include_granted_scopes", "true");
  url.searchParams.set("prompt", "consent");
  if (input.loginHint && input.loginHint.trim().length > 0) {
    url.searchParams.set("login_hint", input.loginHint.trim());
  }
  return url.toString();
}

export interface PendingPkce {
  readonly verifier: string;
  readonly state: string;
  readonly createdAt: number;
}

export interface StorageLike {
  getItem(key: string): string | null;
  setItem(key: string, value: string): void;
  removeItem(key: string): void;
}

function defaultStorage(): StorageLike | null {
  try {
    if (typeof sessionStorage === "undefined") return null;
    return sessionStorage;
  } catch {
    return null;
  }
}

/** Persists the pending verifier/state for the redirect roundtrip (session only). */
export function storePendingPkce(
  pending: PendingPkce,
  storage: StorageLike | null = defaultStorage(),
): boolean {
  if (!storage) return false;
  try {
    storage.setItem(PKCE_PENDING_STORAGE_KEY, JSON.stringify(pending));
    return true;
  } catch {
    return false;
  }
}

/** Reads and clears the pending verifier/state. Expired or malformed entries are dropped. */
export function takePendingPkce(
  now: number = Date.now(),
  storage: StorageLike | null = defaultStorage(),
): PendingPkce | null {
  if (!storage) return null;
  let raw: string | null = null;
  try {
    raw = storage.getItem(PKCE_PENDING_STORAGE_KEY);
    storage.removeItem(PKCE_PENDING_STORAGE_KEY);
  } catch {
    return null;
  }
  if (!raw) return null;
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch {
    return null;
  }
  const candidate = parsed as Partial<PendingPkce> | null;
  if (
    !candidate ||
    typeof candidate.verifier !== "string" ||
    typeof candidate.state !== "string" ||
    typeof candidate.createdAt !== "number"
  ) {
    return null;
  }
  if (now - candidate.createdAt > PKCE_MAX_AGE_MS) return null;
  return {
    verifier: candidate.verifier,
    state: candidate.state,
    createdAt: candidate.createdAt,
  };
}

export interface PkceRedirectResult {
  readonly code: string;
  readonly state: string;
}

/**
 * Validates the OAuth redirect (`?code=...&state=...`).
 * Throws on `error`, missing code, or state mismatch (CSRF) — never continues silently.
 */
export function parsePkceRedirect(
  search: string,
  expectedState: string,
): PkceRedirectResult {
  const params = new URLSearchParams(search);
  const error = params.get("error");
  if (error) {
    const description = params.get("error_description") ?? "";
    throw new Error(
      `Google OAuth rechazó la autorización (${error})${description ? `: ${description}` : ""}.`,
    );
  }
  const code = (params.get("code") ?? "").trim();
  const state = (params.get("state") ?? "").trim();
  if (code.length === 0) {
    throw new Error("El redirect de OAuth no trae `code`: no hay nada que canjear.");
  }
  if (expectedState.length === 0 || state !== expectedState) {
    throw new Error(
      "El `state` del redirect de OAuth no coincide con el emitido por este panel: se aborta por posible CSRF.",
    );
  }
  return { code, state };
}

export interface TokenExchangeInput {
  readonly clientId: string;
  readonly code: string;
  readonly codeVerifier: string;
  readonly redirectUri: string;
  readonly fetchImpl?: typeof fetch;
}

export interface DriveTokenResult {
  readonly accessToken: string;
  readonly grantedScopes: readonly string[];
  readonly expiresInSeconds: number;
}

/**
 * Public-client code exchange: `client_secret` is never sent, only `code_verifier`.
 * The returned token is rejected unless it carries the minimal `drive.file` scope.
 */
export async function exchangePkceAuthorizationCode(
  input: TokenExchangeInput,
): Promise<DriveTokenResult> {
  if (!GOOGLE_WEB_CLIENT_ID_PATTERN.test(input.clientId.trim())) {
    throw new Error("client_id de OAuth inválido para el canje del código.");
  }
  if (input.code.trim().length === 0) {
    throw new Error("Código de autorización vacío: no se canjea nada.");
  }
  if (!/^[A-Za-z0-9\-._~]{43,128}$/.test(input.codeVerifier)) {
    throw new Error("code_verifier inválido para el canje del código.");
  }

  const fetchImpl = input.fetchImpl ?? globalThis.fetch;
  const body = new URLSearchParams({
    grant_type: "authorization_code",
    code: input.code,
    code_verifier: input.codeVerifier,
    client_id: input.clientId.trim(),
    redirect_uri: input.redirectUri,
  });

  const response = await fetchImpl(GOOGLE_OAUTH_TOKEN_ENDPOINT, {
    method: "POST",
    headers: { "Content-Type": "application/x-www-form-urlencoded" },
    body: body.toString(),
    credentials: "omit",
  });
  if (!response.ok) {
    throw new Error(
      `El canje del código OAuth falló (HTTP ${response.status}): no se obtuvo acceso a Google Drive.`,
    );
  }

  const data = (await response.json()) as {
    access_token?: unknown;
    expires_in?: unknown;
    scope?: unknown;
    error?: unknown;
  };
  if (typeof data.error === "string" && data.error.length > 0) {
    throw new Error(`Google OAuth devolvió un error: ${data.error}.`);
  }

  const accessToken =
    typeof data.access_token === "string" ? data.access_token.trim() : "";
  if (accessToken.length < 20) {
    throw new Error("El canje OAuth no devolvió un access_token utilizable.");
  }

  const grantedScopes =
    typeof data.scope === "string"
      ? data.scope.split(/\s+/).filter((scope) => scope.length > 0)
      : [];
  if (grantedScopes.length !== 1 || !grantedScopes.includes(REQUIRED_DRIVE_OAUTH_SCOPE)) {
    throw new Error(
      `El token no incluye el scope mínimo '${REQUIRED_DRIVE_OAUTH_SCOPE}': se descarta para no operar sobre Drive completo.`,
    );
  }

  const expiresInSeconds =
    typeof data.expires_in === "number" && Number.isFinite(data.expires_in)
      ? data.expires_in
      : 0;

  return { accessToken, grantedScopes, expiresInSeconds };
}
