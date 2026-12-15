import { cleanup, render, waitFor } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { authClient } from "../src/api/authClient";
import {
  ApiClient,
  bindApiToken,
  bindTokenOrigin,
  getEffectiveApiOrigin,
  isApiTokenValidForCurrentOrigin,
  resolveAuthorizedTokenForOrigin,
  setRemoteUrl,
} from "../src/api/client";
import { AuthProvider, useAuthStore } from "../src/auth/AuthProvider";

const originalFetch = global.fetch;

const clearedSession = {
  user: null,
  token: null,
  accessToken: null,
  refreshToken: null,
  isAuthenticated: false,
  isVerifyingSession: false,
  requires2FA: false,
  pendingBackupCodes: null,
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

function serializedCall(url: string, init?: RequestInit): string {
  const headers = init?.headers ? JSON.stringify(init.headers) : "";
  const body = typeof init?.body === "string" ? init.body : "";
  return `${url} ${headers} ${body}`;
}

describe("auth token origin binding", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    localStorage.clear();
    sessionStorage.clear();
    setRemoteUrl(null);
    useAuthStore.setState(clearedSession);
  });

  afterEach(() => {
    cleanup();
    global.fetch = originalFetch;
    localStorage.clear();
    sessionStorage.clear();
    setRemoteUrl(null);
    useAuthStore.setState(clearedSession);
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    delete (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__;
  });

  it("drops the session on a cross-tab remote URL storage event and never sends old tokens to the new origin", async () => {
    setRemoteUrl("https://server-a.example");

    let resolveMountFetch!: (response: Response) => void;
    const mountFetch = new Promise<Response>((resolve) => {
      resolveMountFetch = resolve;
    });
    global.fetch = vi.fn().mockReturnValue(mountFetch);
    const { unmount } = render(
      React.createElement(AuthProvider, null, React.createElement("div")),
    );
    await waitFor(() => expect(global.fetch).toHaveBeenCalledTimes(1));
    resolveMountFetch(jsonResponse({ error: "unauthorized" }, 401));
    await new Promise((resolve) => setTimeout(resolve, 20));

    const originA = getEffectiveApiOrigin();
    expect(originA).toBe("https://server-a.example");
    bindApiToken("access-token-a", originA);
    bindTokenOrigin("refresh-token-a", originA);
    sessionStorage.setItem(
      "xavier.rt",
      JSON.stringify({ origin: originA, token: "refresh-token-a" }),
    );
    useAuthStore.setState({
      user: {
        id: "1",
        email: "operator@a.example",
        name: "operator",
        role: "operator",
        created_at: 0,
        updated_at: 0,
      },
      token: "access-token-a",
      accessToken: "access-token-a",
      refreshToken: "refresh-token-a",
      isAuthenticated: true,
      isVerifyingSession: false,
      requires2FA: false,
      pendingBackupCodes: null,
    });

    // Another tab changes the shared remote URL and the browser fires `storage`.
    localStorage.setItem("xavier_remote_url", "https://server-b.example");
    window.dispatchEvent(
      new StorageEvent("storage", {
        key: "xavier_remote_url",
        oldValue: "https://server-a.example",
        newValue: "https://server-b.example",
      }),
    );

    await waitFor(() => {
      const state = useAuthStore.getState();
      expect(state.isAuthenticated).toBe(false);
      expect(state.token).toBeNull();
      expect(state.accessToken).toBeNull();
      expect(state.refreshToken).toBeNull();
    });
    expect(sessionStorage.getItem("xavier.rt")).toBeNull();
    expect(resolveAuthorizedTokenForOrigin(getEffectiveApiOrigin())).toBe("");
    unmount();

    const calls: Array<{ url: string; init?: RequestInit }> = [];
    global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, init });
      if (url.endsWith("/auth/logout")) {
        return new Response(null, { status: 200 });
      }
      return jsonResponse({ error: "unauthorized" }, 401);
    });

    // refresh/logout after the storage event must carry no old credential.
    await useAuthStore.getState().refreshSession();
    await useAuthStore.getState().logout();

    // A stale store entry referencing the old refresh token is still blocked.
    useAuthStore.setState({
      refreshToken: "refresh-token-a",
      isAuthenticated: true,
    });
    const beforeStaleLogout = calls.length;
    await useAuthStore.getState().logout();
    expect(calls.length).toBe(beforeStaleLogout);

    useAuthStore.setState({
      refreshToken: "refresh-token-a",
      isAuthenticated: true,
    });
    const beforeStaleRefresh = calls.length;
    await useAuthStore.getState().refreshSession();
    expect(calls.length).toBe(beforeStaleRefresh);

    // Direct authClient calls also enforce the origin check at send time.
    const beforeDirect = calls.length;
    await authClient.refresh("refresh-token-a").catch(() => undefined);
    await authClient.logout("refresh-token-a");
    await authClient.setup2FA("access-token-a").catch(() => undefined);

    for (const call of calls) {
      expect(call.url.startsWith("https://server-b.example/")).toBe(true);
      const serialized = serializedCall(call.url, call.init);
      expect(serialized).not.toContain("refresh-token-a");
      expect(serialized).not.toContain("access-token-a");
    }
    const directRefresh = calls[beforeDirect];
    const directLogout = calls[beforeDirect + 1];
    const directSetup2FA = calls[beforeDirect + 2];
    expect(directRefresh.init?.body).toBe(
      JSON.stringify({ refresh_token: "" }),
    );
    expect(directLogout.init?.body).toBe(
      JSON.stringify({ refresh_token: "" }),
    );
    expect(
      serializedCall(directSetup2FA.url, directSetup2FA.init),
    ).not.toContain("Authorization");
  });

  it("discards in-flight login credentials when the origin changes before resolution", async () => {
    setRemoteUrl("https://server-a.example");
    let resolveLogin!: (response: Response) => void;
    const loginFetch = new Promise<Response>((resolve) => {
      resolveLogin = resolve;
    });
    global.fetch = vi.fn().mockReturnValue(loginFetch);

    const loginPromise = useAuthStore
      .getState()
      .login("operator@a.example", "secret-password");
    await waitFor(() => expect(global.fetch).toHaveBeenCalledTimes(1));
    expect(String((global.fetch as ReturnType<typeof vi.fn>).mock.calls[0][0])).toBe(
      "https://server-a.example/auth/login",
    );

    setRemoteUrl("https://server-b.example");
    resolveLogin(
      jsonResponse({
        user: {
          id: "2",
          email: "operator@a.example",
          role: "operator",
        },
        access_token: "in-flight-access",
        refresh_token: "in-flight-refresh",
      }),
    );

    await expect(loginPromise).rejects.toThrow(/origin/i);
    const state = useAuthStore.getState();
    expect(state.isAuthenticated).toBe(false);
    expect(state.token).toBeNull();
    expect(state.accessToken).toBeNull();
    expect(state.refreshToken).toBeNull();
    expect(sessionStorage.getItem("xavier.rt")).toBeNull();
    expect(resolveAuthorizedTokenForOrigin(getEffectiveApiOrigin())).toBe("");
    expect(isApiTokenValidForCurrentOrigin("in-flight-access")).toBe(false);
    expect(isApiTokenValidForCurrentOrigin("in-flight-refresh")).toBe(false);

    let sent: { url: string; init?: RequestInit } | undefined;
    global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      sent = { url: String(input), init };
      return jsonResponse({ status: "ok", providers: [] });
    });
    const client = new ApiClient("in-flight-access");
    await client.getProvidersConfig();
    expect(sent?.url).toContain("https://server-b.example/");
    const headers = (sent?.init?.headers ?? {}) as Record<string, string>;
    expect(headers["X-Xavier-Token"]).toBeUndefined();
    expect(serializedCall(sent!.url, sent!.init)).not.toContain(
      "in-flight-access",
    );
  });

  it("discards in-flight refresh credentials when the origin changes before resolution", async () => {
    setRemoteUrl("https://server-a.example");
    const originA = getEffectiveApiOrigin();
    bindApiToken("old-access-a", originA);
    bindTokenOrigin("race-refresh-a", originA);
    sessionStorage.setItem(
      "xavier.rt",
      JSON.stringify({ origin: originA, token: "race-refresh-a" }),
    );
    useAuthStore.setState({
      user: {
        id: "1",
        email: "operator@a.example",
        name: "operator",
        role: "operator",
        created_at: 0,
        updated_at: 0,
      },
      token: "old-access-a",
      accessToken: "old-access-a",
      refreshToken: "race-refresh-a",
      isAuthenticated: true,
      isVerifyingSession: true,
      requires2FA: false,
      pendingBackupCodes: null,
    });

    let resolveRefresh!: (response: Response) => void;
    const refreshFetch = new Promise<Response>((resolve) => {
      resolveRefresh = resolve;
    });
    global.fetch = vi.fn().mockReturnValue(refreshFetch);

    const refreshPromise = useAuthStore.getState().refreshSession();
    await waitFor(() => expect(global.fetch).toHaveBeenCalledTimes(1));
    const firstCall = (global.fetch as ReturnType<typeof vi.fn>).mock
      .calls[0];
    expect(String(firstCall[0])).toBe("https://server-a.example/auth/refresh");
    expect(String((firstCall[1] as RequestInit)?.body)).toContain(
      "race-refresh-a",
    );

    setRemoteUrl("https://server-b.example");
    resolveRefresh(
      jsonResponse({
        access_token: "race-access-new",
        refresh_token: "race-refresh-new",
      }),
    );
    await refreshPromise;

    const state = useAuthStore.getState();
    expect(state.isAuthenticated).toBe(false);
    expect(state.token).toBeNull();
    expect(state.accessToken).toBeNull();
    expect(state.refreshToken).toBeNull();
    expect(sessionStorage.getItem("xavier.rt")).toBeNull();
    expect(resolveAuthorizedTokenForOrigin(getEffectiveApiOrigin())).toBe("");
    expect(isApiTokenValidForCurrentOrigin("race-access-new")).toBe(false);
    expect(isApiTokenValidForCurrentOrigin("race-refresh-new")).toBe(false);

    let sent: { url: string; init?: RequestInit } | undefined;
    global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      sent = { url: String(input), init };
      return jsonResponse({ status: "ok", providers: [] });
    });
    const client = new ApiClient("race-access-new");
    await client.getProvidersConfig();
    expect(sent?.url).toContain("https://server-b.example/");
    const headers = (sent?.init?.headers ?? {}) as Record<string, string>;
    expect(headers["X-Xavier-Token"]).toBeUndefined();
    expect(serializedCall(sent!.url, sent!.init)).not.toContain(
      "race-access-new",
    );
  });
});
