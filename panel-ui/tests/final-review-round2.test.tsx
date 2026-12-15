import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

function jsonResponse(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("H-A: desktop credential trust is bound to the captured native sidecar origin", () => {
  beforeEach(() => {
    vi.resetModules();
    localStorage.clear();
    sessionStorage.clear();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    delete (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__;
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    localStorage.clear();
    sessionStorage.clear();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    delete (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__;
    vi.resetModules();
  });

  it("native base 9006 with effective origin switched to 8006 does not send the token", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__ =
      "http://127.0.0.1:9006";
    const client = await import("../src/api/client");
    expect(client.isTrustedDesktopOrigin("http://127.0.0.1:9006")).toBe(true);

    client.setRemoteUrl("http://127.0.0.1:8006");
    expect(client.getEffectiveApiOrigin()).toBe("http://127.0.0.1:8006");
    expect(
      client.bindLocalDesktopToken(
        "ha-token-9006",
        "http://127.0.0.1:8006",
      ),
    ).toBe(false);

    const fetchMock = vi.fn(async () => jsonResponse({ results: [] }));
    vi.stubGlobal("fetch", fetchMock);
    await client.authorizedFetch("/v1/memories/search", {
      method: "POST",
      token: "ha-token-9006",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const init = fetchMock.mock.calls[0]?.[1] as RequestInit;
    const headers = new Headers(init.headers);
    expect(headers.get("X-Xavier-Token")).toBeNull();
    expect(JSON.stringify(fetchMock.mock.calls)).not.toContain("ha-token-9006");
  });

  it("native base 9006 with effective origin 9006 sends the token", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__ =
      "http://127.0.0.1:9006";
    const client = await import("../src/api/client");
    expect(client.getEffectiveApiOrigin()).toBe("http://127.0.0.1:9006");
    expect(
      client.bindLocalDesktopToken(
        "ha-token-9006",
        "http://127.0.0.1:9006",
      ),
    ).toBe(true);

    const fetchMock = vi.fn(async () => jsonResponse({ results: [] }));
    vi.stubGlobal("fetch", fetchMock);
    await client.authorizedFetch("/v1/memories/search", {
      method: "POST",
      token: "ha-token-9006",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const init = fetchMock.mock.calls[0]?.[1] as RequestInit;
    const headers = new Headers(init.headers);
    expect(headers.get("X-Xavier-Token")).toBe("ha-token-9006");
    expect(init.redirect).toBe("error");
  });

  it("with no native base captured, desktop tokens are never trusted or sent", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    const client = await import("../src/api/client");
    expect(client.isTrustedDesktopOrigin("http://127.0.0.1:8006")).toBe(false);
    expect(client.isTrustedDesktopOrigin("http://127.0.0.1:9006")).toBe(false);
    expect(
      client.bindLocalDesktopToken(
        "ha-token-none",
        "http://127.0.0.1:8006",
      ),
    ).toBe(false);
    expect(
      client.bindLocalDesktopToken(
        "ha-token-none",
        "http://127.0.0.1:9006",
      ),
    ).toBe(false);

    const fetchMock = vi.fn(async () => jsonResponse({ results: [] }));
    vi.stubGlobal("fetch", fetchMock);
    await client.authorizedFetch("/v1/memories/search", {
      method: "POST",
      token: "ha-token-none",
    });
    expect(fetchMock).toHaveBeenCalledTimes(1);
    const init = fetchMock.mock.calls[0]?.[1] as RequestInit;
    const headers = new Headers(init.headers);
    expect(headers.get("X-Xavier-Token")).toBeNull();
    expect(JSON.stringify(fetchMock.mock.calls)).not.toContain("ha-token-none");
  });

  it("reassigning window.__XAVIER_API_BASE__ after module load does not change trust", async () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__ =
      "http://127.0.0.1:9006";
    const client = await import("../src/api/client");

    (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__ =
      "http://127.0.0.1:8006";
    expect(client.isTrustedDesktopOrigin("http://127.0.0.1:8006")).toBe(false);
    expect(client.isTrustedDesktopOrigin("http://127.0.0.1:9006")).toBe(true);
    expect(
      client.bindLocalDesktopToken(
        "ha-token-reassigned",
        "http://127.0.0.1:8006",
      ),
    ).toBe(false);
  });

  it("a non-loopback native base is never trusted", async () => {
    (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__ =
      "https://evil.example";
    const client = await import("../src/api/client");
    expect(client.isTrustedDesktopOrigin("https://evil.example")).toBe(false);
    expect(
      client.bindLocalDesktopToken(
        "ha-token-remote",
        "https://evil.example",
      ),
    ).toBe(false);
  });
});
