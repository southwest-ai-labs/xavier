import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { tauriInvoke } = vi.hoisted(() => ({
  tauriInvoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => tauriInvoke(...args),
}));

import {
  ApiClient,
  authorizedFetch,
  bindApiToken,
  bindTokenOrigin,
  buildAuthorizedEventSourceUrl,
  buildAuthorizedWebSocketUrl,
  clearApiTokenBinding,
  getEffectiveApiOrigin,
  isApiTokenValidForCurrentOrigin,
  resolveAuthorizedTarget,
  resolveAuthorizedTokenForOrigin,
  setRemoteUrl,
} from "../src/api/client";
import { AuthProvider, useAuthStore } from "../src/auth/AuthProvider";
import { LoginPage } from "../src/auth/LoginPage";
import { PureRagView } from "../src/components/PureRag/PureRagView";
import { malocaApi } from "../src/maloca/api";
import {
  cancelMalocaToken,
  requestMalocaToken,
  submitMalocaToken,
} from "../src/maloca/authPrompt";
import { MalocaAuthPrompt } from "../src/maloca/components/MalocaAuthPrompt";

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

describe("origin-bound credential hardening", () => {
  beforeEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    setRemoteUrl(null);
    clearApiTokenBinding();
    cancelMalocaToken();
    tauriInvoke.mockReset();
    useAuthStore.setState(clearedSession);
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    global.fetch = originalFetch;
    cancelMalocaToken();
    clearApiTokenBinding();
    setRemoteUrl(null);
    localStorage.clear();
    sessionStorage.clear();
    useAuthStore.setState(clearedSession);
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it("H1: never sends a credential with no known origin to a remote origin", async () => {
    setRemoteUrl("https://remote.example");
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);

    expect(
      resolveAuthorizedTokenForOrigin(
        "https://remote.example",
        "h1-no-provenance-token",
      ),
    ).toBe("");
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://remote.example",
        "h1-wrong-provenance-token",
        { provenanceOrigin: "https://other.example" },
      ),
    ).toBe("");

    await authorizedFetch("/v1/ping", { token: "h1-no-provenance-token" });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const headers = new Headers(
      fetchMock.mock.calls[0]?.[1]?.headers as HeadersInit,
    );
    expect(headers.get("X-Xavier-Token")).toBeNull();
    expect(headers.get("Authorization")).toBeNull();
    expect(JSON.stringify(fetchMock.mock.calls[0])).not.toContain(
      "h1-no-provenance-token",
    );

    // Explicit provenance for the matching origin still works.
    await authorizedFetch("/v1/ping", {
      token: "h1-explicit-provenance-token",
      provenanceOrigin: "https://remote.example",
    });
    const explicitHeaders = new Headers(
      fetchMock.mock.calls[1]?.[1]?.headers as HeadersInit,
    );
    expect(explicitHeaders.get("X-Xavier-Token")).toBe(
      "h1-explicit-provenance-token",
    );
  });

  it("H1: a reload with remote config plus xavier_desktop_token sends nothing to the remote", async () => {
    setRemoteUrl("https://remote.example");
    localStorage.setItem("xavier_desktop_token", "h1-desktop-token-on-reload");
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      calls.push({ url, init });
      return jsonResponse({ error: "invalid_refresh" }, 401);
    }) as typeof fetch;

    const { unmount } = render(
      React.createElement(AuthProvider, null, React.createElement("div")),
    );
    await waitFor(() => expect(calls.length).toBeGreaterThan(0));
    await new Promise((resolve) => setTimeout(resolve, 30));
    unmount();

    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    for (const call of calls) {
      expect(call.url.startsWith("https://remote.example/")).toBe(true);
      expect(call.url).not.toContain("/auth/status");
      expect(JSON.stringify(call)).not.toContain(
        "h1-desktop-token-on-reload",
      );
    }
    expect(calls.some((call) => call.url.includes("/auth/status"))).toBe(false);
  });

  it("H1: does not send the Tauri token to a remote origin, but uses it on loopback", async () => {
    vi.useFakeTimers();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    tauriInvoke.mockImplementation(async (command: string) =>
      command === "get_auth_token" ? "h1-tauri-remote-token" : null,
    );
    setRemoteUrl("https://remote.example");
    const remoteFetch = vi.fn(async () => jsonResponse({ results: [] }));
    vi.stubGlobal("fetch", remoteFetch);

    const remoteView = render(
      <PureRagView onNavigateToGraph={vi.fn()} />,
    );
    fireEvent.change(
      screen.getByPlaceholderText(/Buscar en la memoria RAG/i),
      { target: { value: "remote query" } },
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(tauriInvoke).toHaveBeenCalledWith("get_auth_token");
    expect(remoteFetch).not.toHaveBeenCalled();
    expect(JSON.stringify(remoteFetch.mock.calls)).not.toContain(
      "h1-tauri-remote-token",
    );
    expect(screen.getByRole("alert")).toHaveTextContent(/Inicia sesión/i);
    remoteView.unmount();

    tauriInvoke.mockImplementation(async (command: string) =>
      command === "get_auth_token" ? "h1-tauri-loopback-token" : null,
    );
    setRemoteUrl("http://127.0.0.1:8006");
    const localFetch = vi.fn(async () => jsonResponse({ results: [] }));
    vi.stubGlobal("fetch", localFetch);
    render(<PureRagView onNavigateToGraph={vi.fn()} />);
    fireEvent.change(
      screen.getByPlaceholderText(/Buscar en la memoria RAG/i),
      { target: { value: "local query" } },
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(localFetch).toHaveBeenCalled();
    const localHeaders = new Headers(
      localFetch.mock.calls[0]?.[1]?.headers as HeadersInit,
    );
    expect(localHeaders.get("X-Xavier-Token")).toBe(
      "h1-tauri-loopback-token",
    );
  });

  it("H2: rejects a Maloca token when the origin switches while the prompt is open", async () => {
    setRemoteUrl("https://server-a.example");
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const firstFetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ url: String(input), init });
      return jsonResponse({ message: "Unauthorized" }, 401);
    });
    vi.stubGlobal("fetch", firstFetch);
    render(<MalocaAuthPrompt />);

    const call = malocaApi.getSupportTickets();
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(calls).toHaveLength(1);
    expect(calls[0]?.url).toBe("https://server-a.example/maloca/support");

    setRemoteUrl("https://server-b.example");
    const input = screen.getByLabelText("Access token") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "h2-maloca-token-for-a" } });
    fireEvent.click(screen.getByRole("button", { name: "Save and retry" }));

    await expect(call).rejects.toThrow("Unauthorized");
    expect(calls).toHaveLength(1);
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());

    const secondFetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ url: String(input), init });
      return jsonResponse({}, 200);
    });
    vi.stubGlobal("fetch", secondFetch);
    await malocaApi.getPack();
    expect(calls[1]?.url).toBe("https://server-b.example/maloca/pack");
    const bHeaders = new Headers(calls[1]?.init?.headers as HeadersInit);
    expect(bHeaders.get("X-Xavier-Token")).toBeNull();
    expect(JSON.stringify(calls)).not.toContain("h2-maloca-token-for-a");
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-b.example",
        "h2-maloca-token-for-a",
      ),
    ).toBe("");
  });

  it("H2: keeps pending Maloca auth state per origin", async () => {
    setRemoteUrl("https://origin-x.example");
    const promiseX = requestMalocaToken("https://origin-x.example");
    const promiseY = requestMalocaToken("https://origin-y.example");
    expect(promiseX).not.toBe(promiseY);

    expect(submitMalocaToken("h2-token-x", "https://origin-x.example")).toBe(
      true,
    );
    await expect(promiseX).resolves.toBe("h2-token-x");
    let resolvedY = false;
    void promiseY.then(() => {
      resolvedY = true;
    });
    await Promise.resolve();
    expect(resolvedY).toBe(false);

    cancelMalocaToken();
    await expect(promiseY).resolves.toBeNull();
  });

  it("M2: strips caller auth headers in record, tuple array and Headers forms", async () => {
    setRemoteUrl("https://server-b.example");
    bindTokenOrigin("m2-mismatched-token", "https://server-a.example");
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);
    const headerCases: HeadersInit[] = [
      { authorization: "Bearer caller-x", "X-XAVIER-TOKEN": "caller-y" },
      [
        ["authorization", "Bearer caller-x"],
        ["x-xavier-token", "caller-y"],
      ],
      new Headers([
        ["AUTHORIZATION", "Bearer caller-x"],
        ["X-xavier-Token", "caller-y"],
      ]),
    ];
    for (const headers of headerCases) {
      await authorizedFetch("/v1/ping", {
        token: "m2-mismatched-token",
        headers,
      });
    }
    expect(fetchMock).toHaveBeenCalledTimes(3);
    for (const call of fetchMock.mock.calls) {
      expect(Array.isArray(call)).toBe(true);
      const sent = new Headers(
        (call[1] as RequestInit | undefined)?.headers as HeadersInit,
      );
      expect(sent.get("authorization")).toBeNull();
      expect(sent.get("x-xavier-token")).toBeNull();
      expect(JSON.stringify([...sent.entries()])).not.toContain("caller-x");
      expect(JSON.stringify([...sent.entries()])).not.toContain("caller-y");
    }
  });

  it("M2: strips caller token query params from WebSocket and SSE URLs", () => {
    setRemoteUrl("https://server-b.example");
    bindTokenOrigin("m2-ws-mismatched-token", "https://server-a.example");
    const ws = buildAuthorizedWebSocketUrl(
      "/ws?TOKEN=caller-leak&x=1",
      { token: "m2-ws-mismatched-token" },
    );
    expect(ws).toBe("wss://server-b.example/ws?x=1");
    const sse = buildAuthorizedEventSourceUrl(
      "/sse?token=caller-leak&x=1",
      { token: "m2-ws-mismatched-token" },
    );
    expect(sse).toBe("https://server-b.example/sse?x=1");
    expect(ws).not.toContain("caller-leak");
    expect(sse).not.toContain("caller-leak");

    setRemoteUrl("https://server-a.example");
    bindTokenOrigin("m2-ws-valid-token", "https://server-a.example");
    const wsValid = buildAuthorizedWebSocketUrl(
      "/ws?token=caller-leak&x=1",
      { token: "m2-ws-valid-token" },
    );
    expect(wsValid).toBe(
      "wss://server-a.example/ws?x=1&token=m2-ws-valid-token",
    );
    const sseValid = buildAuthorizedEventSourceUrl(
      "/sse?token=caller-leak&x=1",
      { token: "m2-ws-valid-token" },
    );
    expect(sseValid).toBe(
      "https://server-a.example/sse?x=1&token=m2-ws-valid-token",
    );
  });

  it("H1: magic link issued by cloud is not sent or bound to a different configured remote API", async () => {
    setRemoteUrl("https://remote-b.example");
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchMock = vi.fn(
      async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        calls.push({ url, init });
        if (url === "https://xavier-cloud.swal.network/auth/magic-link") {
          return jsonResponse({
            ok: true,
            magic_url:
              "https://xavier-cloud.swal.network/#/session?token=h1-cloud-magic-token&email=user%40example.com",
          });
        }
        return jsonResponse({ status: "authenticated", user_id: "u1" });
      },
    );
    vi.stubGlobal("fetch", fetchMock);

    render(<LoginPage />);
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "user@example.com" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "INITIALIZE SESSION" }),
    );

    await waitFor(() =>
      expect(
        screen.getByText(/issued by a different server than the configured Xavier API/i),
      ).toBeInTheDocument(),
    );
    expect(calls).toHaveLength(1);
    expect(calls[0]?.url).toBe(
      "https://xavier-cloud.swal.network/auth/magic-link",
    );
    expect(JSON.stringify(calls)).not.toContain("h1-cloud-magic-token");
    expect(resolveAuthorizedTokenForOrigin(
      "https://remote-b.example",
      "h1-cloud-magic-token",
    )).toBe("");
    expect(isApiTokenValidForCurrentOrigin("h1-cloud-magic-token")).toBe(false);
    expect(useAuthStore.getState().isAuthenticated).toBe(false);

    const probeFetch = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", probeFetch);
    await authorizedFetch("/v1/ping", { token: "h1-cloud-magic-token" });
    expect(JSON.stringify(probeFetch.mock.calls)).not.toContain(
      "h1-cloud-magic-token",
    );
  });

  it("H1: same-origin magic link (cloud == API origin) authenticates", async () => {
    setRemoteUrl("https://xavier-cloud.swal.network");
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchMock = vi.fn(
      async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        calls.push({ url, init });
        if (url === "https://xavier-cloud.swal.network/auth/magic-link") {
          return jsonResponse({
            ok: true,
            magic_url:
              "https://xavier-cloud.swal.network/#/session?token=h1-same-origin-magic-token&email=user%40example.com",
          });
        }
        if (url === "https://xavier-cloud.swal.network/auth/status") {
          return jsonResponse({
            status: "authenticated",
            user_id: "u2",
            email: "user@example.com",
            role: "operator",
          });
        }
        return jsonResponse({ error: "unexpected" }, 500);
      },
    );
    vi.stubGlobal("fetch", fetchMock);

    render(<LoginPage />);
    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "user@example.com" },
    });
    fireEvent.click(
      screen.getByRole("button", { name: "INITIALIZE SESSION" }),
    );

    await waitFor(() =>
      expect(useAuthStore.getState().isAuthenticated).toBe(true),
    );
    const statusCall = calls.find((call) =>
      call.url.endsWith("/auth/status"),
    );
    expect(statusCall).toBeTruthy();
    const headers = new Headers(statusCall?.init?.headers as HeadersInit);
    expect(headers.get("X-Xavier-Token")).toBe(
      "h1-same-origin-magic-token",
    );
    expect(headers.get("Authorization")).toBe(
      "Bearer h1-same-origin-magic-token",
    );
  });

  it("H1: hash #/session token is not sent when API is configured to a remote origin", async () => {
    setRemoteUrl("https://remote-b.example");
    const fetchMock = vi.fn(async () =>
      jsonResponse({ status: "authenticated", user_id: "u1" }),
    );
    vi.stubGlobal("fetch", fetchMock);
    window.history.replaceState(
      null,
      "",
      "/#/session?token=h1-hash-session-token&email=user%40example.com",
    );
    let unmount: (() => void) | undefined;
    try {
      const view = render(
        React.createElement(AuthProvider, null, React.createElement("div")),
      );
      unmount = view.unmount;
      await waitFor(() =>
        expect(useAuthStore.getState().sessionError).toMatch(
          /issued by a different server/i,
        ),
      );
      expect(fetchMock).not.toHaveBeenCalled();
      expect(useAuthStore.getState().isAuthenticated).toBe(false);
      expect(resolveAuthorizedTokenForOrigin(
        "https://remote-b.example",
        "h1-hash-session-token",
      )).toBe("");
      expect(isApiTokenValidForCurrentOrigin("h1-hash-session-token")).toBe(
        false,
      );
    } finally {
      unmount?.();
      window.history.replaceState(null, "", "/");
    }
  });

  it("H2: real MalocaAuthPrompt clears typed token when displayed origin changes and never binds it to B", async () => {
    setRemoteUrl("https://server-a.example");
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fetchMock = vi.fn(
      async (input: RequestInfo | URL, init?: RequestInit) => {
        calls.push({ url: String(input), init });
        return jsonResponse({ message: "Unauthorized" }, 401);
      },
    );
    vi.stubGlobal("fetch", fetchMock);
    render(<MalocaAuthPrompt />);

    const callA = malocaApi.getSupportTickets();
    await waitFor(() =>
      expect(screen.getByTestId("maloca-auth-origin")).toHaveTextContent(
        "https://server-a.example",
      ),
    );
    const input = screen.getByLabelText("Access token") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "h2-token-for-origin-a" } });
    expect(input.value).toBe("h2-token-for-origin-a");

    setRemoteUrl("https://server-b.example");
    expect(screen.getByTestId("maloca-auth-origin")).toHaveTextContent(
      "https://server-a.example",
    );
    const callB = malocaApi.getPack();
    await waitFor(() =>
      expect(screen.getByTestId("maloca-auth-origin")).toHaveTextContent(
        "https://server-b.example",
      ),
    );
    await waitFor(() => expect(input.value).toBe(""));
    fireEvent.submit(screen.getByRole("dialog"));

    for (const call of calls) {
      if (call.url.startsWith("https://server-b.example")) {
        expect(JSON.stringify(call)).not.toContain("h2-token-for-origin-a");
      }
    }
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-b.example",
        "h2-token-for-origin-a",
      ),
    ).toBe("");
    expect(isApiTokenValidForCurrentOrigin("h2-token-for-origin-a")).toBe(
      false,
    );

    cancelMalocaToken();
    await expect(callA).rejects.toThrow("Unauthorized");
    await expect(callB).rejects.toThrow("Unauthorized");
  });

  it("M-a: unknown tokens are invalid and ApiClient never activates or binds them", async () => {
    setRemoteUrl("https://server-a.example");
    expect(isApiTokenValidForCurrentOrigin("m-a-unknown-token")).toBe(false);
    const fetchMock = vi.fn(async () =>
      jsonResponse({ status: "ok", providers: [] }),
    );
    vi.stubGlobal("fetch", fetchMock);

    const unknownClient = new ApiClient("m-a-unknown-token");
    await unknownClient.getProvidersConfig();
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const unknownCall = fetchMock.mock.calls[0] as unknown as [
      string,
      RequestInit,
    ];
    const unknownHeaders = new Headers(unknownCall[1].headers);
    expect(unknownHeaders.get("X-Xavier-Token")).toBeNull();
    expect(JSON.stringify(unknownCall)).not.toContain("m-a-unknown-token");
    expect(isApiTokenValidForCurrentOrigin("m-a-unknown-token")).toBe(false);

    bindTokenOrigin("m-a-known-token", "https://server-a.example");
    expect(isApiTokenValidForCurrentOrigin("m-a-known-token")).toBe(true);
    const knownClient = new ApiClient("m-a-known-token");
    await knownClient.getProvidersConfig();
    const knownCall = fetchMock.mock.calls[1] as unknown as [
      string,
      RequestInit,
    ];
    const knownHeaders = new Headers(knownCall[1].headers);
    expect(knownHeaders.get("X-Xavier-Token")).toBe("m-a-known-token");
  });

  it("M-b: network-path and absolute URLs resolve to their own origin and receive no page token", async () => {
    const pageOrigin = window.location.origin;
    bindApiToken("m-b-page-token", pageOrigin);
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);

    const networkTarget = resolveAuthorizedTarget("//evil.example/x");
    expect(networkTarget.origin).toBe("http://evil.example");
    expect(networkTarget.url).toBe("http://evil.example/x");
    const absoluteTarget = resolveAuthorizedTarget("https://evil.example/y");
    expect(absoluteTarget.origin).toBe("https://evil.example");

    await authorizedFetch("//evil.example/x");
    await authorizedFetch("https://evil.example/y");
    await authorizedFetch("/v1/ping");

    for (const [index, call] of fetchMock.mock.calls.entries()) {
      const init = (call as unknown as [string, RequestInit])[1];
      const headers = new Headers(init.headers);
      if (index < 2) {
        expect(headers.get("X-Xavier-Token")).toBeNull();
        expect(headers.get("Authorization")).toBeNull();
      } else {
        expect(headers.get("X-Xavier-Token")).toBe("m-b-page-token");
      }
    }
    expect(JSON.stringify(fetchMock.mock.calls.slice(0, 2))).not.toContain(
      "m-b-page-token",
    );
  });

  it("legitimate login binding still sends tokens to the issuing origin", async () => {
    setRemoteUrl("https://login.example");
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/auth/login")) {
        return jsonResponse({
          user: {
            id: "u1",
            email: "operator@login.example",
            role: "operator",
          },
          access_token: "h1-login-issued-access",
          refresh_token: "h1-login-issued-refresh",
        });
      }
      return jsonResponse({ status: "authenticated" });
    });
    vi.stubGlobal("fetch", fetchMock);
    await useAuthStore
      .getState()
      .login("operator@login.example", "secret-password");
    expect(getEffectiveApiOrigin()).toBe("https://login.example");

    await authorizedFetch("/v1/ping", { token: "h1-login-issued-access" });
    const loginCall = fetchMock.mock.calls.find((call) =>
      String(call[0]).endsWith("/v1/ping"),
    );
    const headers = new Headers(
      loginCall?.[1]?.headers as HeadersInit,
    );
    expect(headers.get("X-Xavier-Token")).toBe("h1-login-issued-access");
  });
});
