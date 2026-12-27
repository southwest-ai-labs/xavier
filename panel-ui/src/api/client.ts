import type {
  Agent,
  BulkActionResponse,
  BulkImportItem,
  BulkImportResponse,
  BulkLifecycleAction,
  ClearanceLevel,
  MemoryEntry,
  MemoryLifecycleState,
  MemoryRestoreResponse,
  MemoryRevisionsResponse,
  MeshRole,
  MeshStatus,
  PairingCodeResponse,
  SecretAuditLog,
  SecretLease,
} from "../types";

export const REMOTE_URL_KEY = "xavier_remote_url";
export const BUILD_TIME_API_URL_KEY = "VITE_XAVIER_API_URL";
export const DEFAULT_LOCAL_TAURI_URL = "http://127.0.0.1:8006";

/** Hostnames for which plaintext `http://` is allowed (local desktop sidecar / loopback). */
const LOOPBACK_HOSTNAMES = new Set(["127.0.0.1", "localhost", "[::1]", "::1"]);

export function isLoopbackHostname(hostname: string): boolean {
  return LOOPBACK_HOSTNAMES.has(hostname.toLowerCase());
}

/** True only for http(s) origins whose hostname is loopback (any port). */
export function isLoopbackOrigin(origin: string): boolean {
  if (!origin) return false;
  try {
    const parsed = new URL(origin);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return false;
    return isLoopbackHostname(parsed.hostname);
  } catch {
    return false;
  }
}

/**
 * Trusted origin for local desktop credentials (Tauri `get_auth_token` and the
 * legacy `xavier_desktop_token` storage key).
 *
 * Captured ONCE at module load from the Tauri-injected
 * `window.__XAVIER_API_BASE__` when it is a string that normalizes to a
 * loopback http(s) URL. The value is a module-private constant: it is never
 * re-read and has no setter, so a later reassignment of the window property
 * cannot widen trust. When no native base was captured, desktop tokens are
 * never sent (fail closed).
 */
const TRUSTED_DESKTOP_ORIGIN: string = (() => {
  if (typeof window === "undefined") return "";
  const raw = (window as unknown as { __XAVIER_API_BASE__?: unknown })
    .__XAVIER_API_BASE__;
  if (typeof raw !== "string") return "";
  const normalized = normalizeApiBaseUrl(raw);
  if (!normalized || !isLoopbackOrigin(normalized)) return "";
  try {
    return new URL(normalized).origin;
  } catch {
    return "";
  }
})();

export function isTrustedDesktopOrigin(origin: string): boolean {
  return TRUSTED_DESKTOP_ORIGIN !== "" && origin === TRUSTED_DESKTOP_ORIGIN;
}

/**
 * Normalizes a configurable Xavier base URL. Accepts only absolute http(s)
 * URLs without embedded credentials, query strings or fragments; returns ""
 * for anything else so callers fail closed instead of fetching a malformed or
 * unsafe target.
 *
 * Remote servers MUST use https://: plaintext http:// is accepted only for
 * loopback (127.0.0.1, localhost, [::1]) so a bearer token can never cross the
 * network in clear text.
 */
export function normalizeApiBaseUrl(raw: string | null | undefined): string {
  const trimmed = raw?.trim() ?? "";
  if (!trimmed) return "";
  try {
    const parsed = new URL(trimmed);
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") return "";
    if (parsed.protocol === "http:" && !isLoopbackHostname(parsed.hostname)) {
      return "";
    }
    if (!parsed.hostname) return "";
    if (parsed.username || parsed.password) return "";
    if (parsed.search || parsed.hash) return "";
    const path = parsed.pathname.replace(/\/+$/, "");
    return `${parsed.origin}${path}`;
  } catch {
    return "";
  }
}

export const getRemoteUrl = (): string => {
  if (typeof window === "undefined") return "";
  try {
    return localStorage.getItem(REMOTE_URL_KEY) || "";
  } catch {
    return "";
  }
};

export const setRemoteUrl = (url: string | null): void => {
  if (typeof window === "undefined") return;
  const previousOrigin = getEffectiveApiOrigin();
  if (url && url.trim().length > 0) {
    localStorage.setItem(REMOTE_URL_KEY, url.trim());
  } else {
    localStorage.removeItem(REMOTE_URL_KEY);
  }
  const nextOrigin = getEffectiveApiOrigin();
  if (previousOrigin !== nextOrigin) {
    invalidateApiTokenForOriginChange();
  }
};

/**
 * Origin a saved API token (or refresh token) was issued for. During local
 * development/statically served bundles the effective origin is the page
 * origin; with a configured base URL it is that URL's origin.
 */
export function getEffectiveApiOrigin(): string {
  const base = getApiBaseUrl();
  if (base) {
    try {
      return new URL(base).origin;
    } catch {
      return "";
    }
  }
  if (typeof window !== "undefined" && window.location?.origin) {
    return window.location.origin;
  }
  return "";
}

export interface BoundApiToken {
  origin: string;
  token: string;
}

// In-memory binding for the active session access token. The token itself is
// never persisted here; only the `{origin, token}` pair lives in memory (and
// the refresh token in sessionStorage under the same shape).
let boundApiToken: BoundApiToken | null = null;
// Tokens known to have belonged to a specific origin. Once a token is bound,
// it can never be sent to another origin even if a component still holds it.
const tokenOrigins = new Map<string, string>();

/**
 * Record which server origin a token (access or refresh) belongs to. A token
 * already bound to an origin is never rebound to a different one.
 */
export function bindTokenOrigin(token: string, origin: string): void {
  const clean = token.trim();
  if (!clean || !origin) return;
  if (!tokenOrigins.has(clean)) {
    tokenOrigins.set(clean, origin);
  }
}

/**
 * Bind the current session token to the explicit server origin that issued it.
 * Callers must pass the issuing origin; there is no "current origin" fallback.
 * Provenance is immutable: a token already recorded for a different origin is
 * refused (returns false) and nothing is activated for the requested origin.
 * Returns true when provenance was accepted (newly recorded or already mapped
 * to the same origin), even if the origin is not the currently effective one.
 */
export function bindApiToken(token: string, origin: string): boolean {
  const clean = token.trim();
  if (!clean) {
    clearApiTokenBinding();
    return false;
  }
  const boundOrigin = origin.trim();
  if (!boundOrigin) return false;
  const existing = tokenOrigins.get(clean);
  if (existing !== undefined && existing !== boundOrigin) {
    if (boundApiToken?.token === clean && boundApiToken.origin !== existing) {
      boundApiToken = null;
    }
    return false;
  }
  bindTokenOrigin(clean, boundOrigin);
  if (tokenOrigins.get(clean) !== boundOrigin) return false;
  if (boundOrigin !== getEffectiveApiOrigin()) {
    if (boundApiToken?.token === clean) boundApiToken = null;
    return true;
  }
  boundApiToken = { origin: boundOrigin, token: clean };
  return true;
}

/**
 * Bind a local desktop credential (Tauri sidecar token or legacy desktop
 * token) ONLY to the exact native sidecar origin captured at module load from
 * `window.__XAVIER_API_BASE__`. Other loopback ports/hostnames, non-loopback
 * origins, a missing native base and tokens already bound to another origin
 * are rejected (returns false).
 */
export function bindLocalDesktopToken(token: string, origin: string): boolean {
  const clean = token.trim();
  const target = origin.trim();
  if (!clean || !target || !isTrustedDesktopOrigin(target)) return false;
  const existing = tokenOrigins.get(clean);
  if (existing !== undefined && existing !== target) return false;
  return bindApiToken(clean, target) && tokenOrigins.get(clean) === target;
}

export function clearApiTokenBinding(): void {
  boundApiToken = null;
}

/**
 * True only when the token's provenance is known and equals the current
 * effective API origin. Unknown tokens are invalid (unknown means not sent).
 */
export function isApiTokenValidForCurrentOrigin(token: string): boolean {
  if (!token) return false;
  const currentOrigin = getEffectiveApiOrigin();
  if (!currentOrigin) return false;
  if (
    boundApiToken &&
    boundApiToken.token === token &&
    boundApiToken.origin !== currentOrigin
  ) {
    bindTokenOrigin(boundApiToken.token, boundApiToken.origin);
    boundApiToken = null;
  }
  const boundOrigin =
    tokenOrigins.get(token) ??
    (boundApiToken && boundApiToken.token === token
      ? boundApiToken.origin
      : undefined);
  return boundOrigin !== undefined && boundOrigin === currentOrigin;
}

/**
 * Send-time guard: returns `token` only when its bound origin matches the
 * current effective API origin. A token known to belong elsewhere is cleared
 * and `""` is returned so callers send no credential (fail-closed).
 */
export function sanitizeTokenForCurrentOrigin(
  token: string | null | undefined,
): string {
  const clean = token?.trim() ?? "";
  if (!clean) return "";
  if (!isApiTokenValidForCurrentOrigin(clean)) {
    if (boundApiToken?.token === clean) {
      bindTokenOrigin(boundApiToken.token, boundApiToken.origin);
      boundApiToken = null;
    }
    return "";
  }
  return clean;
}

function invalidateApiTokenForOriginChange(): void {
  if (boundApiToken) {
    bindTokenOrigin(boundApiToken.token, boundApiToken.origin);
    boundApiToken = null;
  }
  if (typeof window !== "undefined" && window.dispatchEvent) {
    window.dispatchEvent(
      new CustomEvent("xavier-api-origin-changed", {
        detail: { origin: getEffectiveApiOrigin() },
      }),
    );
  }
}

/** Build-time default remote URL for static/desktop/mobile bundles (VITE_XAVIER_API_URL). */
export const getBuildTimeApiUrl = (): string => {
  try {
    return normalizeApiBaseUrl(import.meta.env.VITE_XAVIER_API_URL);
  } catch {
    return "";
  }
};

/**
 * Resolves the API base URL with fail-closed precedence:
 * 1. operator runtime setting in localStorage (`xavier_remote_url`)
 * 2. build-time `VITE_XAVIER_API_URL`
 * 3. Tauri-injected local sidecar base (`window.__XAVIER_API_BASE__`)
 * 4. desktop Tauri local sidecar default; web builds stay same-origin ("")
 */
export const getApiBaseUrl = (): string => {
  if (typeof window === "undefined") return "";
  let stored = "";
  try {
    stored = normalizeApiBaseUrl(localStorage.getItem(REMOTE_URL_KEY));
  } catch {
    stored = "";
  }
  if (stored) return stored;

  const buildUrl = getBuildTimeApiUrl();
  if (buildUrl) return buildUrl;

  const isTauri = "__TAURI_INTERNALS__" in window;
  if (!isTauri) return "";

  const injected = normalizeApiBaseUrl(
    (window as unknown as { __XAVIER_API_BASE__?: string }).__XAVIER_API_BASE__,
  );
  return injected || DEFAULT_LOCAL_TAURI_URL;
};

export const getApiUrl = (path: string) => {
  const base = getApiBaseUrl();
  if (!base) return path;
  if (!path) return base;
  const cleanPath = path.startsWith("/") ? path : `/${path}`;
  return `${base}${cleanPath}`;
};

export type AuthHeaderMode = "xavier" | "bearer" | "both" | "none";

export interface TokenResolutionOptions {
  /**
   * Explicit provenance for a candidate token. Only honored when it equals the
   * request target origin; it binds the token to that origin before the send.
   */
  provenanceOrigin?: string;
}

export interface AuthorizedRequestInit extends RequestInit {
  /** Credential candidate. Omit to use the in-memory token bound to the resolved origin. */
  token?: string | null;
  /** Which auth header(s) to attach. Defaults to `"xavier"` (X-Xavier-Token). */
  auth?: AuthHeaderMode;
  /** Override the base URL (used by callers with a dedicated endpoint such as node identity). */
  baseUrl?: string;
  /** Explicit provenance for a candidate token (must equal the resolved origin). */
  provenanceOrigin?: string;
}

export interface AuthorizedUrlOptions {
  token?: string | null;
  baseUrl?: string;
  provenanceOrigin?: string;
}

/**
 * Resolve a request target and its effective origin in one synchronous step.
 * Relative targets resolve against the current effective API base (or the
 * current page origin when no base is configured); absolute http(s) targets
 * resolve against their own origin.
 */
export function resolveAuthorizedTarget(
  path: string,
  options: { baseUrl?: string } = {},
): { url: string; origin: string } {
  const base = options.baseUrl !== undefined ? options.baseUrl : getApiBaseUrl();
  const pageOrigin =
    typeof window !== "undefined" && window.location?.origin
      ? window.location.origin
      : "";
  const absoluteScheme = /^[a-z][a-z0-9+.-]*:/i.test(path);
  const networkPath = /^[\\/]{2}/.test(path);
  if (absoluteScheme || networkPath) {
    // Absolute URLs and network-path references (`//host/path`) never inherit
    // the page/API origin: resolve them and take the origin from the URL.
    try {
      const resolved = new URL(path, base || pageOrigin || undefined);
      const origin =
        resolved.protocol === "http:" || resolved.protocol === "https:"
          ? resolved.origin
          : "";
      return { url: resolved.href, origin };
    } catch {
      return { url: path, origin: "" };
    }
  }
  let url = path;
  if (base) {
    const cleanPath = path.startsWith("/") ? path : `/${path}`;
    url = `${base}${cleanPath}`;
  }
  let origin = "";
  try {
    const resolved = new URL(url, pageOrigin || undefined);
    if (resolved.protocol === "http:" || resolved.protocol === "https:") {
      origin = resolved.origin;
    }
  } catch {
    origin = "";
  }
  return { url, origin };
}

/**
 * The single send-time credential resolver. Returns a token only when the
 * candidate (or the active in-memory bound token) belongs to `origin`.
 * An unknown-origin candidate is rejected unless the caller supplies explicit
 * provenance for this exact origin; tokens are never pinned on first send.
 */
export function resolveAuthorizedTokenForOrigin(
  origin: string,
  candidate?: string | null,
  options: TokenResolutionOptions = {},
): string {
  if (!origin) return "";
  let token = "";
  if (candidate === undefined || candidate === null) {
    token =
      boundApiToken && boundApiToken.origin === origin
        ? boundApiToken.token
        : "";
  } else {
    token = candidate.trim();
  }
  if (!token) return "";
  const boundOrigin = tokenOrigins.get(token);
  if (boundOrigin === undefined) {
    const provenance = options.provenanceOrigin?.trim() ?? "";
    if (!provenance || provenance !== origin) {
      return "";
    }
    bindTokenOrigin(token, origin);
    return tokenOrigins.get(token) === origin ? token : "";
  }
  if (boundOrigin !== origin) {
    if (boundApiToken?.token === token) boundApiToken = null;
    return "";
  }
  return token;
}

/** Synchronous pre-check for callers that must not issue an unauthenticated request. */
export function resolveAuthorizedTokenForPath(
  path: string,
  candidate?: string | null,
  baseUrl?: string,
  options: TokenResolutionOptions = {},
): string {
  const { origin } = resolveAuthorizedTarget(path, { baseUrl });
  return resolveAuthorizedTokenForOrigin(origin, candidate, options);
}

function isExclusiveAuthHeaderName(name: string): boolean {
  const lower = name.trim().toLowerCase();
  return lower === "x-xavier-token" || lower === "authorization";
}

function headersToRecord(headers?: HeadersInit): Record<string, string> {
  const out: Record<string, string> = {};
  if (!headers) return out;
  if (typeof Headers !== "undefined" && headers instanceof Headers) {
    headers.forEach((value, key) => {
      if (isExclusiveAuthHeaderName(key)) return;
      out[key] = value;
    });
    return out;
  }
  if (Array.isArray(headers)) {
    for (const [key, value] of headers) {
      if (isExclusiveAuthHeaderName(key)) continue;
      out[key] = value;
    }
    return out;
  }
  for (const [key, value] of Object.entries(headers)) {
    if (value === undefined) continue;
    if (isExclusiveAuthHeaderName(key)) continue;
    out[key] = String(value);
  }
  return out;
}

/**
 * Send-time authorized fetch. Resolves the effective API origin, reads the
 * token bound to THAT origin (or validates the candidate against it), builds
 * the URL and attaches the auth header(s) — all synchronously before fetch.
 * Caller-supplied auth headers are always stripped: this primitive owns auth
 * headers exclusively. A mismatched origin yields no credential header at all
 * (fail closed).
 */
export function authorizedFetch(
  path: string,
  init: AuthorizedRequestInit = {},
): Promise<Response> {
  const {
    token: candidate,
    auth = "xavier",
    baseUrl,
    provenanceOrigin,
    headers: rawHeaders,
    ...rest
  } = init;
  const hasExplicitToken = Object.prototype.hasOwnProperty.call(init, "token");
  const { url, origin } = resolveAuthorizedTarget(path, { baseUrl });
  const token = resolveAuthorizedTokenForOrigin(
    origin,
    hasExplicitToken ? (candidate ?? "") : undefined,
    hasExplicitToken ? { provenanceOrigin } : undefined,
  );
  const headers = headersToRecord(rawHeaders);
  const authAttached = Boolean(token && auth !== "none");
  if (authAttached) {
    if (auth === "xavier" || auth === "both") {
      headers["X-Xavier-Token"] = token;
    }
    if (auth === "bearer" || auth === "both") {
      headers.Authorization = `Bearer ${token}`;
    }
  }
  // Requests with auth attached must never follow redirects: a cross-origin
  // 307/308 could forward the auth header or body to another origin. This is
  // forced after spreading caller options so callers cannot override it.
  return fetch(url, {
    ...rest,
    headers,
    ...(authAttached ? { redirect: "error" as const } : {}),
  });
}

function appendTokenQuery(url: string, token: string): string {
  if (!token) return url;
  const separator = url.includes("?") ? "&" : "?";
  return `${url}${separator}token=${encodeURIComponent(token)}`;
}

/** Remove any caller-supplied `token` query parameter (case-insensitive). */
function stripTokenQueryParam(url: string): string {
  const hashIndex = url.indexOf("#");
  const beforeHash = hashIndex >= 0 ? url.slice(0, hashIndex) : url;
  const hash = hashIndex >= 0 ? url.slice(hashIndex) : "";
  const queryIndex = beforeHash.indexOf("?");
  if (queryIndex < 0) return url;
  const base = beforeHash.slice(0, queryIndex);
  const query = beforeHash.slice(queryIndex + 1);
  const kept = query.split("&").filter((part) => {
    if (!part) return false;
    const rawKey = part.split("=")[0];
    let key = rawKey;
    try {
      key = decodeURIComponent(rawKey);
    } catch {
      // keep the raw key on malformed encoding
    }
    return key.toLowerCase() !== "token";
  });
  const rebuiltQuery = kept.length > 0 ? `?${kept.join("&")}` : "";
  return `${base}${rebuiltQuery}${hash}`;
}

function toWebSocketUrl(url: string): string {
  if (typeof window === "undefined") return url;
  if (url.startsWith("/")) {
    const protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
    return `${protocol}//${window.location.host}${url}`;
  }
  if (url.startsWith("http://")) {
    return url.replace(/^http:\/\//i, "ws://");
  }
  if (url.startsWith("https://")) {
    return url.replace(/^https:\/\//i, "wss://");
  }
  return url;
}

/** Build a WebSocket URL whose `token` query param is bound to the resolved origin. */
export function buildAuthorizedWebSocketUrl(
  path: string,
  options: AuthorizedUrlOptions = {},
): string {
  const { url, origin } = resolveAuthorizedTarget(path, { baseUrl: options.baseUrl });
  const token = resolveAuthorizedTokenForOrigin(origin, options.token, {
    provenanceOrigin: options.provenanceOrigin,
  });
  return appendTokenQuery(toWebSocketUrl(stripTokenQueryParam(url)), token);
}

/** Build an EventSource (SSE) URL whose `token` query param is bound to the resolved origin. */
export function buildAuthorizedEventSourceUrl(
  path: string,
  options: AuthorizedUrlOptions = {},
): string {
  const { url, origin } = resolveAuthorizedTarget(path, { baseUrl: options.baseUrl });
  const token = resolveAuthorizedTokenForOrigin(origin, options.token, {
    provenanceOrigin: options.provenanceOrigin,
  });
  return appendTokenQuery(stripTokenQueryParam(url), token);
}

/**
 * Parse Retry-After header into seconds.
 * Handles integer seconds, float seconds, and HTTP Date strings.
 */
export function parseRetryAfter(headerValue: string | null): number | null {
  if (!headerValue) return null;
  const trimmed = headerValue.trim();
  if (!trimmed) return null;

  const parsedNum = Number(trimmed);
  if (!isNaN(parsedNum) && parsedNum >= 0) {
    return Math.ceil(parsedNum);
  }

  const parsedDate = Date.parse(trimmed);
  if (!isNaN(parsedDate)) {
    const diffMs = parsedDate - Date.now();
    return Math.max(1, Math.ceil(diffMs / 1000));
  }

  return null;
}

/**
 * Parse X-RateLimit-Remaining header into integer count.
 */
export function parseRateLimitRemaining(headerValue: string | null): number | null {
  if (!headerValue) return null;
  const parsed = parseInt(headerValue.trim(), 10);
  return isNaN(parsed) ? null : parsed;
}

export class RateLimitError extends Error {
  public readonly status = 429;
  public readonly retryAfterSeconds: number;
  public readonly remaining: number | null;

  constructor(
    message: string,
    retryAfterSeconds: number,
    remaining: number | null = null,
  ) {
    super(message);
    this.name = "RateLimitError";
    this.retryAfterSeconds = retryAfterSeconds;
    this.remaining = remaining;
  }
}

export interface ApiRequestOptions extends RequestInit {
  isBackground?: boolean;
  autoRetry?: boolean;
  maxRetries?: number;
  baseDelayMs?: number;
}

export class ApiClient {
  private token: string;
  private tokenOrigin: string;
  private rateLimitUntil = 0;
  private backoffAttempts = 0;

  constructor(token: string) {
    const origin = getEffectiveApiOrigin();
    const clean = token ? token.trim() : "";
    // Only a token whose provenance is already known to equal this origin is
    // activated. Unknown-origin tokens are never bound here and never sent.
    if (clean && origin && tokenOrigins.get(clean) === origin) {
      this.token = clean;
    } else {
      this.token = "";
    }
    this.tokenOrigin = origin;
  }

  private tokenForCurrentOrigin(): string {
    const currentOrigin = getEffectiveApiOrigin();
    if (this.token && this.tokenOrigin !== currentOrigin) {
      // Effective API origin changed: clear the stored token and require
      // re-authentication. Never send the old credential to the new server.
      this.token = "";
      this.tokenOrigin = currentOrigin;
    }
    if (!this.token) return "";
    if (!isApiTokenValidForCurrentOrigin(this.token)) {
      this.token = "";
      this.tokenOrigin = currentOrigin;
      return "";
    }
    const boundOrigin = tokenOrigins.get(this.token);
    if (boundOrigin !== undefined && boundOrigin !== currentOrigin) {
      this.token = "";
      this.tokenOrigin = currentOrigin;
      return "";
    }
    return this.token;
  }

  public getRateLimitCooldown(): number {
    const remainingMs = this.rateLimitUntil - Date.now();
    return remainingMs > 0 ? Math.ceil(remainingMs / 1000) : 0;
  }

  private async fetch<T>(path: string, options?: ApiRequestOptions): Promise<T> {
    const isBackground = options?.isBackground ?? false;
    const autoRetry = options?.autoRetry ?? isBackground;
    const maxRetries = options?.maxRetries ?? (autoRetry ? 3 : 0);
    const baseDelayMs = options?.baseDelayMs ?? 1000;

    const activeWorkspace =
      typeof localStorage !== "undefined"
        ? localStorage.getItem("xavier_active_workspace") || "default"
        : "default";

    let attempt = 0;

    while (attempt <= maxRetries) {
      // Respect active rate-limit cooldown before making automated attempts
      if (attempt > 0 || autoRetry) {
        const cooldownLeft = this.rateLimitUntil - Date.now();
        if (cooldownLeft > 0) {
          await new Promise((resolve) => setTimeout(resolve, cooldownLeft));
        }
      }

      try {
        const tokenForRequest = this.tokenForCurrentOrigin();
        const requestHeaders: Record<string, string> = {
          "Content-Type": "application/json",
          "X-Workspace-Id": activeWorkspace,
          ...((options?.headers as Record<string, string> | undefined) ?? {}),
        };
        const response = await authorizedFetch(path, {
          ...(options ?? {}),
          headers: requestHeaders,
          token: tokenForRequest,
          auth: "xavier",
        });

        if (response.status === 429) {
          const retryAfterHeader =
            response.headers?.get("Retry-After") ??
            response.headers?.get("retry-after") ??
            null;
          const remainingHeader =
            response.headers?.get("X-RateLimit-Remaining") ??
            response.headers?.get("x-ratelimit-remaining") ??
            null;

          const parsedRetryAfter = parseRetryAfter(retryAfterHeader);
          const remaining = parseRateLimitRemaining(remainingHeader);

          const exponentialDelaySec = Math.ceil(
            (baseDelayMs * Math.pow(2, this.backoffAttempts)) / 1000,
          );
          const retryAfterSeconds = parsedRetryAfter ?? Math.max(5, exponentialDelaySec);

          const cooldownMs = retryAfterSeconds * 1000;
          this.rateLimitUntil = Date.now() + cooldownMs;
          this.backoffAttempts += 1;

          const responseText = await response.text().catch(() => "Rate limit exceeded");
          const errorMessage =
            responseText || `Rate limit exceeded. Retry in ${retryAfterSeconds}s`;

          if (typeof window !== "undefined" && window.dispatchEvent) {
            window.dispatchEvent(
              new CustomEvent("xavier-rate-limit", {
                detail: {
                  message: errorMessage,
                  retryAfterSeconds,
                  remaining,
                  type: "rate-limit",
                },
              }),
            );
          }

          const rateLimitError = new RateLimitError(
            errorMessage,
            retryAfterSeconds,
            remaining,
          );

          if (attempt < maxRetries) {
            attempt += 1;
            await new Promise((resolve) => setTimeout(resolve, cooldownMs));
            continue;
          }

          if (isBackground) {
            return null as unknown as T;
          }

          throw rateLimitError;
        }

        if (!response.ok) {
          throw new Error(await response.text());
        }

        this.backoffAttempts = 0;
        return (await response.json()) as T;
      } catch (err) {
        if (err instanceof RateLimitError) {
          if (isBackground) {
            return null as unknown as T;
          }
          throw err;
        }

        if (attempt < maxRetries) {
          attempt += 1;
          const delayMs = baseDelayMs * Math.pow(2, attempt);
          await new Promise((resolve) => setTimeout(resolve, delayMs));
          continue;
        }

        if (isBackground) {
          return null as unknown as T;
        }
        throw err;
      }
    }

    return null as unknown as T;
  }

  // Provider Config
  async getProvidersConfig() {
    return this.fetch<{ providers: ProviderConfig[] }>("/v1/config/providers");
  }

  async updateProvidersConfig(providers: ProviderConfig[]) {
    return this.fetch<{ status: string; message: string }>(
      "/v1/config/providers",
      {
        method: "PUT",
        body: JSON.stringify({ providers }),
      },
    );
  }

  async testProvider(name: string) {
    return this.fetch<{ status: string; message: string }>(
      `/v1/providers/${name}/test`,
      {
        method: "POST",
      },
    );
  }

  // System
  async systemScan() {
    return this.fetch<SystemScan>("/v1/system/scan");
  }

  // Quota
  async getProvidersQuota() {
    return this.fetch<ProviderQuota[]>("/v1/providers/quota");
  }

  // Memory
  async searchMemories(
    query: string,
    kind?: string,
    limit = 20,
    workspaceId?: string,
    lifecycleStates?: MemoryLifecycleState[],
    offset?: number,
  ): Promise<MemoryEntry[]> {
    const filters: Record<string, unknown> = {};
    if (kind && kind.trim().length > 0) {
      filters.kinds = [kind.trim()];
    }
    if (workspaceId && workspaceId.trim().length > 0) {
      filters.workspace_id = workspaceId.trim();
    }
    if (lifecycleStates && lifecycleStates.length > 0) {
      filters.lifecycle_states = lifecycleStates;
    }

    const payload: Record<string, unknown> = {
      query,
      limit,
    };
    if (typeof offset === "number" && offset > 0) {
      payload.offset = offset;
    }
    if (Object.keys(filters).length > 0) {
      payload.filters = filters;
    }

    const response = await this.fetch<
      | {
          status?: string;
          results?: Array<{
            id: string;
            memory?: string;
            content?: string;
            user_id?: string | null;
            metadata?: Record<string, unknown>;
          }>;
        }
      | MemoryEntry[]
    >("/v1/memories/search", {
      method: "POST",
      body: JSON.stringify(payload),
    });

    if (Array.isArray(response)) {
      return response;
    }

    const results = response?.results ?? [];
    return results.map((item) => {
      const meta = (item.metadata ?? {}) as Record<string, unknown>;
      const rawKind = typeof meta.kind === "string" ? meta.kind : "note";
      const displayKind = rawKind === "document" ? "note" : rawKind;
      const rawLifecycle =
        typeof meta.lifecycle_state === "string" ? meta.lifecycle_state : "active";
      const lifecycle_state: MemoryLifecycleState =
        rawLifecycle === "archived" || rawLifecycle === "paused"
          ? rawLifecycle
          : "active";

      return {
        id: item.id,
        content: item.memory ?? item.content ?? "",
        kind: displayKind,
        priority: typeof meta.priority === "string" ? meta.priority : "medium",
        source: typeof meta.source === "string" ? meta.source : "panel-ui",
        created_at:
          typeof meta.created_at === "string"
            ? meta.created_at
            : typeof meta.recorded_at === "string"
              ? meta.recorded_at
              : new Date().toISOString(),
        updated_at: typeof meta.updated_at === "string" ? meta.updated_at : undefined,
        lifecycle_state,
        revision: typeof meta.revision === "number" ? meta.revision : undefined,
        metadata: meta,
      };
    });
  }

  async addMemory(
    content: string,
    kind = "note",
    priority = "medium",
    source = "panel-ui",
  ) {
    // The server's AddPayload accepts content, and optionally path, metadata, title, cluster_id, level, relation.
    // For now we map kind/source/priority to metadata to avoid sending unsupported fields at the top level.
    return this.fetch<MemoryEntry>("/memory/add", {
      method: "POST",
      body: JSON.stringify({
        content,
        metadata: { kind, priority, source }
      }),
    });
  }

  async updateMemory(
    id: string,
    content: string,
    metadata?: Record<string, unknown>,
  ) {
    return this.fetch<{ status: string; id: string }>(`/v1/memories/${id}`, {
      method: "PUT",
      body: JSON.stringify({ text: content, metadata }),
    });
  }

  async deleteMemory(id: string) {
    return this.fetch<{ status: string; message?: string }>(
      `/v1/memories/${id}`,
      {
        method: "DELETE",
      },
    );
  }

  async bulkDeleteMemories(ids: string[]) {
    return this.fetch<BulkActionResponse>("/v1/memories/bulk/delete", {
      method: "POST",
      body: JSON.stringify({ ids }),
    });
  }

  async bulkLifecycleMemories(ids: string[], action: BulkLifecycleAction) {
    return this.fetch<BulkActionResponse>("/v1/memories/bulk/lifecycle", {
      method: "POST",
      body: JSON.stringify({ ids, action }),
    });
  }

  async bulkImportMemories(items: BulkImportItem[]) {
    return this.fetch<BulkImportResponse>("/v1/memories/bulk/import", {
      method: "POST",
      body: JSON.stringify({ items }),
    });
  }

  async getMemoryRevisions(id: string) {
    return this.fetch<MemoryRevisionsResponse>(`/v1/memories/${id}/revisions`);
  }

  async restoreMemoryRevision(id: string, revision: number) {
    return this.fetch<MemoryRestoreResponse>(
      `/v1/memories/${id}/revisions/${revision}/restore`,
      {
        method: "POST",
      },
    );
  }

  async exportMarkdown(publicOnly = false) {
    const params = new URLSearchParams();
    if (publicOnly) params.set("public_only", "true");
    return this.fetch<{
      status: string;
      count: number;
      notes: Array<{
        id: string;
        path: string;
        markdown: string;
        metadata: Record<string, unknown>;
      }>;
      workspace_id: string;
    }>(`/v1/memory/export-markdown?${params.toString()}`);
  }

  async exportMarkdownVault(publicOnly = false) {
    return this.exportMarkdown(publicOnly);
  }

  // Agents
  async getAgents() {
    return this.fetch<Agent[]>("/agents");
  }

  // Cloud relay
  async getCloudNode() {
    const data = await this.fetch<PgHeartSettings>("/v1/mesh/cloud");
    return {
      status: "ok",
      data: {
        url: data.url ?? "",
        token: data.token ?? "",
        instance_id: data.instance_id ?? "",
        sync_interval_ms: data.sync_interval_ms ?? 300000,
        auto_heartbeat: data.auto_heartbeat ?? true,
      },
    };
  }

  async updateCloudNode(config: CloudNodeConfig) {
    return this.fetch<{ status: string }>("/v1/mesh/cloud", {
      method: "PUT",
      body: JSON.stringify(config),
    });
  }

  // Data Commons
  async getDataCommons() {
    const data = await this.fetch<DataCommonsConfig>(
      "/v1/mesh/data_commons/opt_in",
    );
    return { status: "ok", data };
  }

  async optInDataCommons(config: DataCommonsConfig) {
    return this.fetch<{ status: string }>("/v1/mesh/data_commons/opt_in", {
      method: "POST",
      body: JSON.stringify(config),
    });
  }

  // Mesh
  async getMeshStatus() {
    return this.fetch<MeshStatus>("/v1/mesh/peers");
  }

  async pairPeer(code: string) {
    return this.fetch<{ status: string; node_id: string }>(
      "/v1/mesh/peers/pair",
      {
        method: "POST",
        body: JSON.stringify({ code }),
      },
    );
  }

  async generatePairingCode(endpoint?: string) {
    return this.fetch<PairingCodeResponse>("/v1/mesh/peers/generate-code", {
      method: "POST",
      body: JSON.stringify({ endpoint }),
    });
  }

  async updatePeerAcl(
    nodeId: string,
    role: MeshRole,
    clearance: ClearanceLevel,
  ) {
    return this.fetch<{ status: string }>(`/v1/mesh/peers/${nodeId}/acl`, {
      method: "PUT",
      body: JSON.stringify({ role, clearance }),
    });
  }

  async removePeer(nodeId: string) {
    return this.fetch<{ status: string }>(`/v1/mesh/peers/${nodeId}`, {
      method: "DELETE",
    });
  }

  // Secrets & Leases
  async getLeases() {
    return this.fetch<SecretLease[]>("/secrets/leases");
  }

  async revokeLease(leaseId: string) {
    return this.fetch<{ status: string }>("/secrets/revoke", {
      method: "POST",
      body: JSON.stringify({ lease_id: leaseId }),
    });
  }

  async getLeaseHistory() {
    return this.fetch<SecretAuditLog[]>("/secrets/history");
  }

  // Ollama Model Manager (Ola 4 · 02/04) — routes from ollama_models handlers
  async getOllamaModels() {
    // Backend may return raw Ollama /api/tags shape: { models: [{ name, ... }] }
    return this.fetch<{ models?: Array<string | { name?: string }> }>(
      "/v1/ollama/models",
    );
  }

  async pullOllamaModel(name: string) {
    return this.fetch<Record<string, unknown>>("/v1/ollama/pull", {
      method: "POST",
      body: JSON.stringify({ name }),
    });
  }

  async getOllamaActive() {
    return this.fetch<{
      llm?: string;
      embedding?: string | null;
      model?: string;
    }>("/v1/ollama/active");
  }

  async setOllamaActive(model: string, kind: "llm" | "embedding") {
    return this.fetch<{
      ok?: boolean;
      success?: boolean;
      model?: string;
      kind?: string;
      error?: string;
    }>("/v1/ollama/active", {
      method: "POST",
      body: JSON.stringify({ model, kind }),
    });
  }

  // Offline Models
  async getOfflineConfig() {
    return this.fetch<{
      local_model_dirs: string[];
      auto_start_last_model: boolean;
    }>("/v1/offline/config");
  }

  async updateOfflineConfig(config: {
    local_model_dirs: string[];
    auto_start_last_model: boolean;
  }) {
    return this.fetch<{ status: string; message: string }>(
      "/v1/offline/config",
      {
        method: "POST",
        body: JSON.stringify(config),
      },
    );
  }

  async getOfflineModels() {
    return this.fetch<{
      models: Array<{
        name: string;
        path: string;
        size_bytes: number;
        quantization: string | null;
      }>;
    }>("/v1/offline/models");
  }

  async getOfflineStatus() {
    return this.fetch<{
      gpu_detected: boolean;
      gpu_vendor: string;
      vram_mb: number;
      engine_status: string;
      active_model: string;
      port: number;
    }>("/v1/offline/status");
  }

  async downloadOfflineModel(url: string) {
    return this.fetch<{
      status: string;
      message: string;
      filename: string;
      path: string;
    }>("/v1/offline/download", {
      method: "POST",
      body: JSON.stringify({ url }),
    });
  }

  // Memory Sync
  async syncPush(peerUrl = "", workspaceId?: string, since?: string) {
    return this.fetch<{ status: string; session?: any }>("/api/v1/memory/sync/push", {
      method: "POST",
      body: JSON.stringify({
        peer_url: peerUrl,
        workspace_id: workspaceId,
        since,
      }),
    });
  }

  async syncPull(peerUrl = "", workspaceId?: string, since?: string) {
    return this.fetch<{ status: string; session?: any }>("/api/v1/memory/sync/pull", {
      method: "POST",
      body: JSON.stringify({
        peer_url: peerUrl,
        workspace_id: workspaceId,
        since,
      }),
    });
  }

  async getSyncStatus() {
    return this.fetch<{
      status: string;
      initialized: boolean;
      node_id: string;
      sync_interval_secs: number;
      last_session?: any;
    }>("/api/v1/memory/sync/status");
  }

  // Messaging & Notifications Settings (Discord & Telegram)
  async getDiscordSettings() {
    return this.fetch<{
      status: string;
      data?: {
        enabled?: boolean;
        webhook_url?: string;
        bot_token?: string;
        rate_limit_per_min?: number;
      };
    }>("/api/settings/discord");
  }

  async updateDiscordSettings(payload: {
    enabled?: boolean;
    webhook_url?: string;
    bot_token?: string;
    rate_limit_per_min?: number;
  }) {
    return this.fetch<{ status: string; message: string }>("/api/settings/discord", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  async testDiscordConnection() {
    return this.fetch<{ status: string; message: string }>("/api/settings/discord/test", {
      method: "POST",
    });
  }

  async getTelegramSettings() {
    return this.fetch<{
      status: string;
      data?: {
        enabled?: boolean;
        bot_token?: string;
        webhook_url?: string;
        webhook_port?: number;
        admin_ids?: number[];
        notification_chat_id?: string;
      };
    }>("/api/settings/telegram");
  }

  async updateTelegramSettings(payload: {
    enabled?: boolean;
    bot_token?: string;
    webhook_url?: string;
    webhook_port?: number;
    admin_ids?: number[];
    notification_chat_id?: string;
  }) {
    return this.fetch<{ status: string; message: string }>("/api/settings/telegram", {
      method: "POST",
      body: JSON.stringify(payload),
    });
  }

  async testTelegramConnection() {
    return this.fetch<{ status: string; message: string }>("/api/settings/telegram/test", {
      method: "POST",
    });
  }

  // Training Studio — Privacy Level P3 gate.
  // Route implemented by the Rust `xavier-training-studio` crate report
  // (`privacy_p3::P3AuditReport`); the caller must validate the payload with
  // `parseP3AuditReport` before trusting any number in it.
  async auditTrainingStudioP3(namespace: string): Promise<unknown> {
    const trimmed = namespace.trim();
    if (trimmed.length === 0) {
      throw new Error("Namespace vacío: se aborta la auditoría P3 antes de llamar al nodo.");
    }
    try {
      return await this.fetch<unknown>("/v1/studio/audit-p3", {
        method: "POST",
        body: JSON.stringify({ namespace: trimmed }),
      });
    } catch (err) {
      const detail =
        err instanceof Error && err.message.trim().length > 0
          ? err.message.trim()
          : "respuesta vacía o no JSON";
      throw new Error(
        `POST /v1/studio/audit-p3 no devolvió un reporte P3 del nodo (${detail}). La auditoría no está disponible en este nodo; no se asume ningún resultado.`,
      );
    }
  }

  // Training Studio — prepares the sanitized Colab bundle (dataset + notebook) on the node.
  // The payload must be validated with `parsePreparedBundle` before it is uploaded anywhere.
  async prepareTrainingStudioBundle(
    spec: Record<string, unknown>,
  ): Promise<unknown> {
    try {
      return await this.fetch<unknown>("/v1/studio/prepare-bundle", {
        method: "POST",
        body: JSON.stringify(spec),
      });
    } catch (err) {
      const detail =
        err instanceof Error && err.message.trim().length > 0
          ? err.message.trim()
          : "respuesta vacía o no JSON";
      throw new Error(
        `POST /v1/studio/prepare-bundle no devolvió un bundle válido del nodo (${detail}). No se sube nada a Google Drive.`,
      );
    }
  }

  // Code Graph Sidecar
  async getCodeSidecarStatus() {
    return this.fetch<CodeSidecarStatus>("/code/sidecar/status");
  }

  async installCodeSidecar(fromSource?: boolean) {
    return this.fetch<{ status: string; path?: string }>("/code/sidecar/install", {
      method: "POST",
      body: JSON.stringify({ from_source: fromSource ?? false }),
    });
  }
}

export interface CodeSidecarStatus {
  available: boolean;
  path?: string;
  version?: string;
  engine: string;
}

export interface ProviderConfig {
  provider: string;
  model: string;
  api_key?: string;
  base_url?: string;
}

export interface SystemScan {
  ollama: {
    installed: boolean;
    running: boolean;
    version: string | null;
    models: string[];
    url: string;
  };
  cli_agents: {
    name: string;
    installed: boolean;
    version: string | null;
    logged_in: boolean;
    config_path: string | null;
    usage_tier: string | null;
  }[];
  gpu: {
    detected: boolean;
    vendor: string | null;
    model: string | null;
    vram_mb: number | null;
    driver_version: string | null;
    cuda_available: boolean;
  };
  docker: {
    installed: boolean;
    running: boolean;
    version: string | null;
    containers: string[];
  };
  env_vars: Record<
    string,
    { present: boolean; masked_value: string | null; source: string }
  >;
  system_info: {
    os: string;
    arch: string;
    cpus: number;
    memory_mb: number;
    xavier_version: string;
  };
}

export interface ProviderQuota {
  provider: string;
  used_hourly: number;
  used_today: number;
  used_weekly: number;
  used_monthly: number;
  weekly_quota: number;
  cache_hits: number;
  rate_limited_until: string | null;
  last_update: string;
}

interface PgHeartSettings {
  url?: string | null;
  token?: string | null;
  instance_id?: string | null;
  sync_interval_ms?: number;
  auto_heartbeat?: boolean;
}

export interface CloudNodeConfig {
  url: string;
  token: string;
  instance_id: string;
  sync_interval_ms?: number;
  auto_heartbeat?: boolean;
}

export interface DataCommonsConfig {
  enabled: boolean;
  consent_given: boolean;
  wallet_address?: string | null;
}
