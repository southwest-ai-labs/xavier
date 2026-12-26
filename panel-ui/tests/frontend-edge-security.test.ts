import { beforeEach, describe, expect, it, vi } from "vitest";
import { onRequest } from "../functions/[[path]]";
import { useAuthStore } from "../src/auth/AuthProvider";

describe("Frontend & Edge Proxy Security Saneamiento", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
  });

  describe("Cloudflare Pages Edge Proxy (functions/[[path]].ts)", () => {
    it("enforces Turnstile CAPTCHA on POST /auth/magic-link (rejects missing token with 403)", async () => {
      const request = new Request("https://example.com/auth/magic-link", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ email: "user@example.com" }),
      });

      const response = await onRequest({
        request,
        env: { TURNSTILE_SECRET_KEY: "secret" },
        next: vi.fn(),
      });

      expect(response.status).toBe(403);
      const data = await response.json();
      expect(data.ok).toBe(false);
      expect(data.error).toContain("CAPTCHA verification failed");
    });

    it("fails closed on POST /auth/magic-link if TURNSTILE_SECRET_KEY is missing in production", async () => {
      const request = new Request("https://example.com/auth/magic-link", {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({
          email: "user@example.com",
          turnstile_token: "token_123",
        }),
      });

      const response = await onRequest({
        request,
        env: { ENVIRONMENT: "production" },
        next: vi.fn(),
      });

      expect(response.status).toBe(403);
      const data = await response.json();
      expect(data.ok).toBe(false);
    });

    describe("POST /auth/login Turnstile gate", () => {
      const SITEVERIFY_URL = "https://challenges.cloudflare.com/turnstile/v0/siteverify";
      const UPSTREAM_LOGIN = "https://xaviercloud.swal.network/auth/login";
      const loginBody = (overrides: Record<string, unknown> = {}) =>
        JSON.stringify({
          email: "operator@example.com",
          password: "correct-horse-battery",
          totp_code: "123456",
          ...overrides,
        });
      const loginRequest = (body: string) =>
        new Request("https://xavier.swal.network/auth/login", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body,
        });

      // Siteverify answers with `verdict`; every other URL is the upstream and returns 200.
      const stubFetch = (verdict: boolean) => {
        const mockFetch = vi.fn(async (input: RequestInfo | URL) => {
          if (String(input) === SITEVERIFY_URL) {
            return new Response(JSON.stringify({ success: verdict }), { status: 200 });
          }
          return new Response(JSON.stringify({ access_token: "jwt" }), { status: 200 });
        });
        vi.stubGlobal("fetch", mockFetch);
        return mockFetch;
      };

      it("rejects a missing turnstile_token with 403 without calling siteverify or upstream", async () => {
        const mockFetch = stubFetch(true);

        const response = await onRequest({
          request: loginRequest(loginBody()),
          env: { TURNSTILE_SECRET_KEY: "secret", XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
          next: vi.fn(),
        });

        expect(response.status).toBe(403);
        const data = await response.json();
        expect(data.ok).toBe(false);
        expect(data.error).toContain("CAPTCHA verification failed");
        expect(mockFetch).not.toHaveBeenCalled();
      });

      it("fails closed with 403 when no secret is configured outside development", async () => {
        const mockFetch = stubFetch(true);

        const response = await onRequest({
          request: loginRequest(loginBody({ turnstile_token: "token_123" })),
          env: { ENVIRONMENT: "production", XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
          next: vi.fn(),
        });

        expect(response.status).toBe(403);
        expect(mockFetch).not.toHaveBeenCalled();
      });

      it("uses the Cloudflare test secret only in development", async () => {
        const mockFetch = stubFetch(true);

        const response = await onRequest({
          request: loginRequest(loginBody({ turnstile_token: "token_dev" })),
          env: { ENVIRONMENT: "development", XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
          next: vi.fn(),
        });

        expect(response.status).toBe(200);
        const verify = mockFetch.mock.calls.find(([u]) => String(u) === SITEVERIFY_URL);
        expect(verify).toBeDefined();
        const sent = new URLSearchParams(String((verify![1] as RequestInit).body));
        expect(sent.get("secret")).toBe("1x0000000000000000000000000000000AA");
        expect(sent.get("response")).toBe("token_dev");
      });

      it("returns 403 when siteverify reports success: false and never reaches upstream", async () => {
        const mockFetch = stubFetch(false);

        const response = await onRequest({
          request: loginRequest(loginBody({ turnstile_token: "forged" })),
          env: { TURNSTILE_SECRET_KEY: "secret", XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
          next: vi.fn(),
        });

        expect(response.status).toBe(403);
        const data = await response.json();
        expect(data.error).toContain("CAPTCHA verification failed");
        const upstreamCalls = mockFetch.mock.calls.filter(([u]) => String(u) === UPSTREAM_LOGIN);
        expect(upstreamCalls).toHaveLength(0);
      });

      it("forwards the login upstream with the body intact when siteverify succeeds", async () => {
        const body = loginBody({ turnstile_token: "good-token" });
        const mockFetch = stubFetch(true);

        const response = await onRequest({
          request: loginRequest(body),
          env: { TURNSTILE_SECRET_KEY: "secret", XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
          next: vi.fn(),
        });

        expect(response.status).toBe(200);
        const verify = mockFetch.mock.calls.find(([u]) => String(u) === SITEVERIFY_URL);
        const sent = new URLSearchParams(String((verify![1] as RequestInit).body));
        expect(sent.get("secret")).toBe("secret");
        expect(sent.get("response")).toBe("good-token");

        const upstream = mockFetch.mock.calls.find(([u]) => String(u) === UPSTREAM_LOGIN);
        expect(upstream).toBeDefined();
        const init = upstream![1] as RequestInit;
        expect(init.method).toBe("POST");
        const forwarded = await new Response(init.body as BodyInit).text();
        expect(forwarded).toBe(body);
      });
    });

    it("does NOT automatically inject XAVIER_API_TOKEN server-side", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ status: "ok" }), { status: 200 }),
      );
      vi.stubGlobal("fetch", mockFetch);

      const request = new Request("https://example.com/panel/api/ping", {
        method: "GET",
        headers: {
          // No X-Xavier-Token header sent by client
        },
      });

      await onRequest({
        request,
        env: {
          XAVIER_API_TOKEN: "secret-master-token-should-not-leak",
          XAVIER_API_ORIGIN: "https://backend.internal",
        },
        next: vi.fn(),
      });

      expect(mockFetch).toHaveBeenCalled();
      const calledInit = mockFetch.mock.calls[0][1];
      const sentHeaders = new Headers(calledInit.headers);
      expect(sentHeaders.has("X-Xavier-Token")).toBe(false);
    });

    it("respects XAVIER_CLOUD_ENDPOINT as primary origin", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ status: "ok" }), { status: 200 }),
      );
      vi.stubGlobal("fetch", mockFetch);

      const request = new Request("https://example.com/panel/api/status", {
        method: "GET",
      });

      await onRequest({
        request,
        env: {
          XAVIER_CLOUD_ENDPOINT: "https://custom-cloud.swal.network",
          XAVIER_API_ORIGIN: "https://fallback.swal.network",
        },
        next: vi.fn(),
      });

      expect(mockFetch).toHaveBeenCalled();
      const calledUrl = mockFetch.mock.calls[0][0];
      expect(calledUrl).toContain("https://custom-cloud.swal.network/panel/api/status");
    });

    it.each([
      "/build",
      "/code/search",
      "/memory/query",
      "/provider/list",
      "/xavier/status",
      "/telecom/peers",
      "/metrics/summary",
      "/agents/active",
      "/secrets/status",
      "/plugins/installed",
    ])("proxies %s to the upstream worker instead of calling next()", async (pathname) => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ ok: true }), { status: 200 }),
      );
      vi.stubGlobal("fetch", mockFetch);
      const next = vi.fn();

      const request = new Request(`https://xavier.swal.network${pathname}`, {
        method: "GET",
      });

      const response = await onRequest({
        request,
        env: { XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
        next,
      });

      expect(next).not.toHaveBeenCalled();
      expect(mockFetch).toHaveBeenCalledTimes(1);
      expect(mockFetch.mock.calls[0][0]).toBe(
        `https://xaviercloud.swal.network${pathname}`,
      );
      expect(response.status).toBe(200);
    });

    it("strips untrusted Access-Control-Allow-Origin and credentials headers", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: {
            "Access-Control-Allow-Origin": "https://evil.attacker.example",
            "Access-Control-Allow-Credentials": "true",
          },
        }),
      );
      vi.stubGlobal("fetch", mockFetch);

      const request = new Request("https://xavier.swal.network/api/v1/status", {
        method: "GET",
        headers: { Origin: "https://evil.attacker.example" },
      });

      const response = await onRequest({
        request,
        env: { XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
        next: vi.fn(),
      });

      expect(response.headers.get("Access-Control-Allow-Origin")).toBeNull();
      expect(response.headers.get("Access-Control-Allow-Credentials")).toBeNull();
    });

    it("strips wildcard Access-Control-Allow-Origin on credentialed routes", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: {
            "Access-Control-Allow-Origin": "*",
            "Access-Control-Allow-Credentials": "true",
          },
        }),
      );
      vi.stubGlobal("fetch", mockFetch);

      const request = new Request("https://xavier.swal.network/memory/list", {
        method: "GET",
        headers: { Authorization: "Bearer secret-token" },
      });

      const response = await onRequest({
        request,
        env: { XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
        next: vi.fn(),
      });

      expect(response.headers.get("Access-Control-Allow-Origin")).toBeNull();
      expect(response.headers.get("Access-Control-Allow-Credentials")).toBeNull();
    });

    it("preserves trusted Access-Control-Allow-Origin headers", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ ok: true }), {
          status: 200,
          headers: {
            "Access-Control-Allow-Origin": "https://xavier.swal.network",
            "Access-Control-Allow-Credentials": "true",
          },
        }),
      );
      vi.stubGlobal("fetch", mockFetch);

      const request = new Request("https://xavier.swal.network/memory/list", {
        method: "GET",
        headers: { Origin: "https://xavier.swal.network" },
      });

      const response = await onRequest({
        request,
        env: { XAVIER_CLOUD_ENDPOINT: "https://xaviercloud.swal.network" },
        next: vi.fn(),
      });

      expect(response.headers.get("Access-Control-Allow-Origin")).toBe(
        "https://xavier.swal.network",
      );
      expect(response.headers.get("Access-Control-Allow-Credentials")).toBe(
        "true",
      );
    });
  });

  describe("AuthProvider URL hash verification (src/auth/AuthProvider.tsx)", () => {
    it("does not grant admin role or authenticated state from unverified session tokens", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ error: "invalid_token" }), { status: 401 }),
      );
      vi.stubGlobal("fetch", mockFetch);

      useAuthStore.setState({
        user: null,
        token: null,
        accessToken: null,
        refreshToken: null,
        isAuthenticated: false,
      });

      const verified = await useAuthStore
        .getState()
        .verifySessionToken(
          "unverified_attacker_token",
          "attacker@evil.com",
          { issuingOrigin: window.location.origin },
        );

      expect(verified).toBe(false);
      const state = useAuthStore.getState();
      expect(state.isAuthenticated).toBe(false);
      expect(state.user).toBeNull();
    });

    it("sets verified user state upon 200 OK from /auth/status", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(
          JSON.stringify({
            status: "authenticated",
            user_id: "user-123",
            email: "verified@swal.network",
            role: "operator",
          }),
          { status: 200, headers: { "Content-Type": "application/json" } },
        ),
      );
      vi.stubGlobal("fetch", mockFetch);

      useAuthStore.setState({
        user: null,
        token: null,
        accessToken: null,
        refreshToken: null,
        isAuthenticated: false,
      });

      const verified = await useAuthStore
        .getState()
        .verifySessionToken("valid_signed_jwt", "verified@swal.network", {
          issuingOrigin: window.location.origin,
        });

      expect(verified).toBe(true);
      const state = useAuthStore.getState();
      expect(state.isAuthenticated).toBe(true);
      expect(state.user?.email).toBe("verified@swal.network");
      expect(state.user?.role).toBe("operator");
    });

    it("[C-1] setSession does not synchronously authenticate or fabricate admin without /auth/status 200", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ error: "unauthorized" }), { status: 401 }),
      );
      vi.stubGlobal("fetch", mockFetch);
      sessionStorage.clear();
      localStorage.clear();
      useAuthStore.setState({
        user: null,
        token: null,
        accessToken: null,
        refreshToken: null,
        isAuthenticated: false,
      });

      useAuthStore
        .getState()
        .setSession(
          "attacker_forged_token",
          "attacker@evil.com",
          "evil",
          window.location.origin,
        );

      // Immediately after synchronous call: MUST still be unauthenticated
      expect(useAuthStore.getState().isAuthenticated).toBe(false);
      expect(useAuthStore.getState().user).toBeNull();
      expect(sessionStorage.getItem("xavier.rt")).toBeNull();

      await vi.waitFor(() => {
        expect(mockFetch).toHaveBeenCalled();
      });
      expect(useAuthStore.getState().isAuthenticated).toBe(false);
      expect(useAuthStore.getState().user).toBeNull();
    });

    it("[C-1] refreshSession never trusts xavier_desktop_token or __TAURI_INTERNALS__ with synthetic admin role when backend rejects", async () => {
      const mockFetch = vi.fn().mockResolvedValue(
        new Response(JSON.stringify({ error: "unauthorized" }), { status: 401 }),
      );
      vi.stubGlobal("fetch", mockFetch);
      localStorage.setItem("xavier_desktop_token", "forged-desktop-token");
      (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
      useAuthStore.setState({
        user: null,
        token: null,
        accessToken: null,
        refreshToken: null,
        isAuthenticated: false,
      });

      try {
        await useAuthStore.getState().refreshSession();
        const state = useAuthStore.getState();
        expect(state.isAuthenticated).toBe(false);
        expect(state.user).toBeNull();
        // No native sidecar base was captured in this environment, so the
        // desktop token must never be trusted or sent.
        expect(JSON.stringify(mockFetch.mock.calls)).not.toContain(
          "forged-desktop-token",
        );
      } finally {
        delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
        localStorage.removeItem("xavier_desktop_token");
      }
    });
  });
});
