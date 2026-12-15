import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { flushSync } from "react-dom";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const { tauriInvoke } = vi.hoisted(() => ({
  tauriInvoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: (...args: unknown[]) => tauriInvoke(...args),
}));

vi.mock("../src/components/ParticleBackground", () => ({
  default: () => <div data-testid="particle-bg" />,
}));

import { authClient } from "../src/api/authClient";
import {
  authorizedFetch,
  bindApiToken,
  bindLocalDesktopToken,
  bindTokenOrigin,
  clearApiTokenBinding,
  getEffectiveApiOrigin,
  resolveAuthorizedTokenForOrigin,
  sanitizeTokenForCurrentOrigin,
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
  sessionError: null,
};

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("final review fixes", () => {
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
    delete (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__;
  });

  it("R1: authorizedFetch forces redirect: error for credentialed requests despite caller override", async () => {
    setRemoteUrl("https://server-a.example");
    bindTokenOrigin("r1-access-token", "https://server-a.example");
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);

    await authorizedFetch("/v1/ping", {
      token: "r1-access-token",
      redirect: "follow",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const init = fetchMock.mock.calls[0]?.[1] as RequestInit;
    expect(init.redirect).toBe("error");
    const headers = new Headers(init.headers);
    expect(headers.get("X-Xavier-Token")).toBe("r1-access-token");
  });

  it("R1: authClient forces redirect: error for credential-bearing auth requests", async () => {
    setRemoteUrl("https://server-a.example");
    bindTokenOrigin("r1-refresh-token", "https://server-a.example");
    bindTokenOrigin("r1-access-token", "https://server-a.example");
    const fetchMock = vi.fn(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/auth/login")) {
        return jsonResponse({
          user: { id: "u1", email: "a@example.com", role: "operator" },
          access_token: "r1-login-access",
          refresh_token: "r1-login-refresh",
        });
      }
      if (url.endsWith("/auth/refresh")) {
        return jsonResponse({
          access_token: "r1-new-access",
          refresh_token: "r1-new-refresh",
        });
      }
      if (url.endsWith("/auth/exchange")) {
        return jsonResponse({
          user: { id: "u1", email: "a@example.com", role: "operator" },
          access_token: "r1-exchange-access",
          refresh_token: "r1-exchange-refresh",
        });
      }
      return jsonResponse({ status: "ok" });
    });
    vi.stubGlobal("fetch", fetchMock);

    await authClient.login("a@example.com", "pw");
    await authClient.refresh("r1-refresh-token");
    await authClient.exchange("a@example.com", "123456");
    await authClient.verify2FA("r1-access-token", "654321");

    expect(fetchMock).toHaveBeenCalledTimes(4);
    for (const call of fetchMock.mock.calls) {
      const init = call[1] as RequestInit;
      expect(init.redirect).toBe("error");
    }

    // A caller cannot override the forced redirect through the auth wrapper.
    const privateFetch = (
      authClient as unknown as {
        fetch: (path: string, options?: RequestInit & Record<string, unknown>) => Promise<unknown>;
      }
    ).fetch;
    await privateFetch.call(authClient, "/auth/login", {
      method: "POST",
      redirect: "follow",
      body: JSON.stringify({ email: "a@example.com", password: "pw" }),
    });
    expect(
      (fetchMock.mock.calls[fetchMock.mock.calls.length - 1]?.[1] as RequestInit)
        .redirect,
    ).toBe("error");
  });

  it("R2: bindApiToken refuses to rebind or overwrite provenance for another origin", () => {
    setRemoteUrl("https://server-a.example");
    expect(bindApiToken("r2-access-token", "https://server-a.example")).toBe(true);
    expect(bindApiToken("r2-access-token", "https://server-b.example")).toBe(false);
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-a.example",
        "r2-access-token",
      ),
    ).toBe("r2-access-token");
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-b.example",
        "r2-access-token",
      ),
    ).toBe("");
    expect(sanitizeTokenForCurrentOrigin("r2-access-token")).toBe(
      "r2-access-token",
    );

    // Origin switch invalidation must not overwrite the recorded provenance.
    setRemoteUrl("https://server-b.example");
    expect(sanitizeTokenForCurrentOrigin("r2-access-token")).toBe("");
    setRemoteUrl("https://server-a.example");
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-a.example",
        "r2-access-token",
      ),
    ).toBe("r2-access-token");
  });

  it("R2: Maloca rejects a token already bound to origin A when submitted for origin B", async () => {
    setRemoteUrl("https://server-a.example");
    bindApiToken("r2-maloca-token-a", "https://server-a.example");
    setRemoteUrl("https://server-b.example");
    const fetchMock = vi.fn(async () =>
      jsonResponse({ message: "Unauthorized" }, 401),
    );
    vi.stubGlobal("fetch", fetchMock);
    render(<MalocaAuthPrompt />);

    const call = malocaApi.getPack();
    expect(await screen.findByRole("dialog")).toBeTruthy();
    expect(screen.getByTestId("maloca-auth-origin")).toHaveTextContent(
      "https://server-b.example",
    );
    const input = screen.getByLabelText("Access token") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "r2-maloca-token-a" } });
    fireEvent.click(screen.getByRole("button", { name: "Save and retry" }));

    await expect(call).rejects.toThrow("Unauthorized");
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(JSON.stringify(fetchMock.mock.calls)).not.toContain(
      "r2-maloca-token-a",
    );
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-a.example",
        "r2-maloca-token-a",
      ),
    ).toBe("r2-maloca-token-a");
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-b.example",
        "r2-maloca-token-a",
      ),
    ).toBe("");
    expect(
      submitMalocaToken("r2-maloca-token-a", "https://server-b.example"),
    ).toBe(false);
  });

  it("R3: desktop token is rejected when no native sidecar base was captured", async () => {
    expect(
      bindLocalDesktopToken("r3-direct-token", "http://127.0.0.1:9999"),
    ).toBe(false);
    expect(
      bindLocalDesktopToken("r3-direct-token", "http://localhost:8006"),
    ).toBe(false);
    expect(
      bindLocalDesktopToken("r3-default-token", "http://127.0.0.1:8006"),
    ).toBe(false);
  });

  it("R3: Tauri desktop token is not sent to a loopback server on another port", async () => {
    vi.useFakeTimers();
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    tauriInvoke.mockImplementation(async (command: string) =>
      command === "get_auth_token" ? "r3-tauri-other-port-token" : null,
    );
    setRemoteUrl("http://127.0.0.1:9999");
    const fetchMock = vi.fn(async () => jsonResponse({ results: [] }));
    vi.stubGlobal("fetch", fetchMock);
    render(<PureRagView onNavigateToGraph={vi.fn()} />);

    fireEvent.change(
      screen.getByPlaceholderText(/Buscar en la memoria RAG/i),
      { target: { value: "loopback other port query" } },
    );
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150);
    });
    await act(async () => {
      await Promise.resolve();
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(fetchMock).not.toHaveBeenCalled();
    expect(JSON.stringify(fetchMock.mock.calls)).not.toContain(
      "r3-tauri-other-port-token",
    );
    expect(screen.getByRole("alert")).toHaveTextContent(/Inicia sesión/i);
  });

  it("R3: legacy desktop token reload does not verify against a loopback server on another port", async () => {
    setRemoteUrl("http://127.0.0.1:9999");
    localStorage.setItem("xavier_desktop_token", "r3-reload-other-port-token");
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    global.fetch = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      calls.push({ url: String(input), init });
      return jsonResponse({ error: "invalid_refresh" }, 401);
    }) as typeof fetch;

    const { unmount } = render(
      React.createElement(AuthProvider, null, React.createElement("div")),
    );
    await waitFor(() => expect(calls.length).toBeGreaterThan(0));
    await new Promise((resolve) => setTimeout(resolve, 30));
    unmount();

    expect(useAuthStore.getState().isAuthenticated).toBe(false);
    expect(calls.some((call) => call.url.includes("/auth/status"))).toBe(false);
    expect(JSON.stringify(calls)).not.toContain("r3-reload-other-port-token");
  });

  it("R4: magic-link option is hidden for a local API origin with an explanation", () => {
    setRemoteUrl("http://127.0.0.1:8006");
    render(<LoginPage />);

    expect(screen.getByLabelText("Password")).toBeInTheDocument();
    expect(
      screen.queryByText(/Volver a acceso por Magic Link/i),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText(/No passwords\. No accounts to recover/i),
    ).not.toBeInTheDocument();
    expect(screen.getByTestId("magic-link-unavailable")).toHaveTextContent(
      /magic link/i,
    );
  });

  it("R4: magic-link option is offered when the API origin is the cloud issuer", () => {
    setRemoteUrl("https://xavier-cloud.swal.network");
    render(<LoginPage />);

    expect(
      screen.getByText("Otros métodos de acceso (Contraseña / 2FA)"),
    ).toBeInTheDocument();
    expect(screen.queryByLabelText("Password")).not.toBeInTheDocument();
    expect(screen.queryByTestId("magic-link-unavailable")).not.toBeInTheDocument();
  });

  it("M1: a rejected hash session clears isVerifyingSession", async () => {
    setRemoteUrl("https://remote-b.example");
    useAuthStore.setState({ ...clearedSession, isVerifyingSession: true });
    const fetchMock = vi.fn(async () => jsonResponse({ ok: true }));
    vi.stubGlobal("fetch", fetchMock);
    window.history.replaceState(
      null,
      "",
      "/#/session?token=m1-hash-session-token&email=user%40example.com",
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
      expect(useAuthStore.getState().isVerifyingSession).toBe(false);
      expect(useAuthStore.getState().isAuthenticated).toBe(false);
      expect(fetchMock).not.toHaveBeenCalled();
    } finally {
      unmount?.();
      window.history.replaceState(null, "", "/");
    }
  });

  it("M2: Maloca prompt rejects a value captured for a previous origin without waiting for effects", async () => {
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
    expect(await screen.findByRole("dialog")).toBeTruthy();
    const input = screen.getByLabelText("Access token") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "m2-token-typed-for-a" } });
    expect(input.value).toBe("m2-token-typed-for-a");

    let promiseB!: Promise<string | null>;
    flushSync(() => {
      setRemoteUrl("https://server-b.example");
      promiseB = requestMalocaToken("https://server-b.example");
    });

    expect(screen.getByTestId("maloca-auth-origin")).toHaveTextContent(
      "https://server-b.example",
    );
    // Submit synchronously right after the origin change, before passive
    // effects have a chance to clear anything.
    const form = screen.getByRole("dialog");
    form.dispatchEvent(
      new Event("submit", { bubbles: true, cancelable: true }),
    );

    for (const call of calls) {
      if (call.url.startsWith("https://server-b.example")) {
        expect(JSON.stringify(call)).not.toContain("m2-token-typed-for-a");
      }
    }
    expect(
      resolveAuthorizedTokenForOrigin(
        "https://server-b.example",
        "m2-token-typed-for-a",
      ),
    ).toBe("");

    const callARejects = expect(callA).rejects.toThrow("Unauthorized");
    cancelMalocaToken();
    await callARejects;
    await expect(promiseB).resolves.toBeNull();
  });
});
