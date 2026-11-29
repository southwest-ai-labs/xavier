/**
 * Cloudflare Pages Function: Same-Origin API Proxy
 *
 * Proxies API requests (/panel/api, /health, /v1, /auth, /api, /notifications, /maloca,
 * /code, /memory, /provider, /xavier, /telecom, /metrics, /agents, /secrets, /plugins)
 * to the backend Xavier Cloud Worker (https://xaviercloud.swal.network or fallback workers.dev).
 * Upstream calls must carry the caller's own token from the request.
 */

interface Env {
  XAVIER_CLOUD_ENDPOINT?: string;
  XAVIER_API_ORIGIN?: string;
  XAVIER_API_TOKEN?: string;
  TURNSTILE_SECRET_KEY?: string;
  ENVIRONMENT?: string;
  NODE_ENV?: string;
}

const API_PREFIXES = [
  "/health",
  "/panel/api",
  "/v1",
  "/auth",
  "/api",
  "/notifications",
  "/maloca",
  "/code",
  "/memory",
  "/provider",
  "/xavier",
  "/telecom",
  "/metrics",
  "/agents",
  "/secrets",
  "/plugins",
];

const DEFAULT_ORIGIN = "https://xaviercloud.swal.network";
const FALLBACK_ORIGIN = "https://xaviercloud.iberi22.workers.dev";

const TRUSTED_CORS_ORIGINS = new Set([
  "https://xavier.swal.network",
  "https://xaviercloud.swal.network",
  "https://xavier-cloud.swal.network",
  "https://xavier-panel.pages.dev",
  "http://localhost:4174",
  "http://127.0.0.1:4174",
  "http://localhost:8006",
  "http://127.0.0.1:8006",
]);

function isAllowedCorsOrigin(origin: string, pageOrigin: string): boolean {
  if (!origin) return false;
  if (origin === pageOrigin || TRUSTED_CORS_ORIGINS.has(origin)) {
    return true;
  }
  try {
    const parsed = new URL(origin);
    return (
      parsed.protocol === "https:" &&
      parsed.hostname.endsWith(".xavier-panel.pages.dev")
    );
  } catch {
    return false;
  }
}

function sanitizeCorsResponse(
  response: Response,
  request: Request,
  pageOrigin: string,
): Response {
  const headers = new Headers(response.headers);
  const acao = headers.get("Access-Control-Allow-Origin");
  const acac = headers.get("Access-Control-Allow-Credentials");
  const requestOrigin = request.headers.get("Origin") || "";
  const isCredentialed =
    acac?.toLowerCase() === "true" ||
    request.headers.has("Authorization") ||
    request.headers.has("Cookie") ||
    request.headers.has("X-Xavier-Token");

  if (acao !== null) {
    if (acao === "*") {
      if (isCredentialed) {
        headers.delete("Access-Control-Allow-Origin");
        headers.delete("Access-Control-Allow-Credentials");
      }
    } else if (!isAllowedCorsOrigin(acao, pageOrigin)) {
      headers.delete("Access-Control-Allow-Origin");
      headers.delete("Access-Control-Allow-Credentials");
    } else if (requestOrigin && acao === requestOrigin) {
      headers.append("Vary", "Origin");
    }
  } else if (acac?.toLowerCase() === "true") {
    headers.delete("Access-Control-Allow-Credentials");
  }

  return new Response(response.body, {
    status: response.status,
    statusText: response.statusText,
    headers,
  });
}

export const onRequest = async (context: {
  request: Request;
  env: Env;
  next: () => Promise<Response>;
}): Promise<Response> => {
  const url = new URL(context.request.url);
  const isApi = API_PREFIXES.some(
    (p) => url.pathname === p || url.pathname.startsWith(`${p}/`),
  );

  if (!isApi) {
    return context.next();
  }

  // Security Gate: Cloudflare Turnstile CAPTCHA verification on authentication routes
  if (url.pathname === "/auth/magic-link" && context.request.method === "POST") {
    try {
      const cloned = context.request.clone();
      const body = (await cloned.json()) as { turnstile_token?: string };

      const turnstileToken = body?.turnstile_token;
      if (!turnstileToken || typeof turnstileToken !== "string" || turnstileToken.trim() === "") {
        return new Response(
          JSON.stringify({
            ok: false,
            error: "CAPTCHA verification failed. Security challenge invalid.",
          }),
          {
            status: 403,
            headers: { "Content-Type": "application/json" },
          },
        );
      }

      const isDev =
        context.env.ENVIRONMENT === "development" ||
        context.env.NODE_ENV === "development";
      const secret =
        context.env.TURNSTILE_SECRET_KEY ||
        (isDev ? "1x0000000000000000000000000000000AA" : undefined);

      if (!secret) {
        return new Response(
          JSON.stringify({
            ok: false,
            error: "CAPTCHA verification failed. Security challenge invalid.",
          }),
          {
            status: 403,
            headers: { "Content-Type": "application/json" },
          },
        );
      }

      const verifyRes = await fetch(
        "https://challenges.cloudflare.com/turnstile/v0/siteverify",
        {
          method: "POST",
          headers: { "Content-Type": "application/x-www-form-urlencoded" },
          body: new URLSearchParams({
            secret,
            response: turnstileToken,
            remoteip: context.request.headers.get("CF-Connecting-IP") || "",
          }),
        },
      );
      const verifyData = (await verifyRes.json()) as { success: boolean };
      if (!verifyData.success) {
        return new Response(
          JSON.stringify({
            ok: false,
            error: "CAPTCHA verification failed. Security challenge invalid.",
          }),
          {
            status: 403,
            headers: { "Content-Type": "application/json" },
          },
        );
      }
    } catch {
      return new Response(
        JSON.stringify({
          ok: false,
          error: "CAPTCHA verification failed. Security challenge invalid.",
        }),
        {
          status: 403,
          headers: { "Content-Type": "application/json" },
        },
      );
    }
  }

  const primaryOrigin = (
    context.env.XAVIER_CLOUD_ENDPOINT ||
    context.env.XAVIER_API_ORIGIN ||
    DEFAULT_ORIGIN
  ).replace(/\/+$/, "");
  const fallbackOrigin = FALLBACK_ORIGIN.replace(/\/+$/, "");

  // Prepare upstream request headers
  const reqHeaders = new Headers(context.request.headers);
  reqHeaders.delete("host");

  // Helper to proxy to a specific origin
  const proxyTo = async (origin: string): Promise<Response> => {
    const targetUrl = new URL(`${url.pathname}${url.search}`, origin);
    const init: RequestInit = {
      method: context.request.method,
      headers: reqHeaders,
      redirect: "manual",
    };

    if (context.request.method !== "GET" && context.request.method !== "HEAD") {
      init.body = context.request.body;
      // @ts-ignore
      init.duplex = "half";
    }

    const res = await fetch(targetUrl.toString(), init);
    return sanitizeCorsResponse(res, context.request, url.origin);
  };

  try {
    const response = await proxyTo(primaryOrigin);
    if (response.status >= 520 && primaryOrigin !== fallbackOrigin) {
      return await proxyTo(fallbackOrigin);
    }
    return response;
  } catch (_err) {
    if (primaryOrigin !== fallbackOrigin) {
      try {
        return await proxyTo(fallbackOrigin);
      } catch (fallbackErr) {
        return new Response(
          JSON.stringify({
            error: "upstream_unavailable",
            message: "Unable to reach Xavier Cloud upstream",
            detail: String(fallbackErr),
          }),
          {
            status: 502,
            headers: { "Content-Type": "application/json" },
          },
        );
      }
    }

    return new Response(
      JSON.stringify({
        error: "upstream_unavailable",
        message: "Unable to reach Xavier Cloud upstream",
      }),
      {
        status: 502,
        headers: { "Content-Type": "application/json" },
      },
    );
  }
};
