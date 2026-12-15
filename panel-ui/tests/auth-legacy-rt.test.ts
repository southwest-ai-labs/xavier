import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const RT_KEY = "xavier.rt";

describe("legacy plain xavier.rt refresh token", () => {
  beforeEach(() => {
    vi.resetModules();
    localStorage.clear();
    sessionStorage.clear();
  });

  afterEach(() => {
    localStorage.clear();
    sessionStorage.clear();
    vi.unstubAllGlobals();
    vi.restoreAllMocks();
  });

  it("is rejected, deleted, and restores no session", async () => {
    sessionStorage.setItem(RT_KEY, "legacy-plain-refresh-token");
    const fetchMock = vi.fn(async () => new Response("", { status: 401 }));
    vi.stubGlobal("fetch", fetchMock);

    const { useAuthStore } = await import("../src/auth/AuthProvider");

    expect(sessionStorage.getItem(RT_KEY)).toBeNull();
    const state = useAuthStore.getState();
    expect(state.refreshToken).toBeNull();
    expect(state.isAuthenticated).toBe(false);
    expect(state.token).toBeNull();

    await useAuthStore.getState().refreshSession();

    for (const call of fetchMock.mock.calls as unknown as Array<[unknown, RequestInit?]>) {
      const serialized = `${String(call[0])} ${JSON.stringify(call[1]?.body ?? "")} ${JSON.stringify(call[1]?.headers ?? {})}`;
      expect(serialized).not.toContain("legacy-plain-refresh-token");
    }
    expect(sessionStorage.getItem(RT_KEY)).toBeNull();
    expect(useAuthStore.getState().isAuthenticated).toBe(false);
  });

  it("drops malformed JSON bound shapes as well", async () => {
    sessionStorage.setItem(RT_KEY, JSON.stringify({ token: "no-origin" }));
    const { useAuthStore } = await import("../src/auth/AuthProvider");
    expect(sessionStorage.getItem(RT_KEY)).toBeNull();
    expect(useAuthStore.getState().refreshToken).toBeNull();
  });
});
