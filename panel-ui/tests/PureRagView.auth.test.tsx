import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { bindApiToken, clearApiTokenBinding, getEffectiveApiOrigin } from "../src/api/client";
import { PureRagView } from "../src/components/PureRag/PureRagView";

const desktopTokenKey = "xavier_desktop_token";

async function search(token?: string) {
  render(<PureRagView token={token} onNavigateToGraph={vi.fn()} />);
  fireEvent.change(screen.getByPlaceholderText(/Buscar en la memoria RAG/i), {
    target: { value: "test query" },
  });
  await act(async () => {
    await vi.advanceTimersByTimeAsync(150);
  });
}

describe("PureRagView authentication", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.removeItem(desktopTokenKey);
    clearApiTokenBinding();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    localStorage.removeItem(desktopTokenKey);
    clearApiTokenBinding();
  });

  it("shows the sign-in state without sending a request when there is no token", async () => {
    const fetch = vi.fn(async () => Response.json({ results: [] }));
    vi.stubGlobal("fetch", fetch);

    await search();

    expect(fetch).toHaveBeenCalledTimes(0);
    expect(screen.getByRole("alert")).toHaveTextContent(/Inicia sesión/i);
    expect(localStorage.getItem(desktopTokenKey)).toBeNull();
  });

  it("shows the sign-in state after one request on 401 and preserves storage", async () => {
    const fetch = vi.fn<typeof globalThis.fetch>(
      async () => new Response(null, { status: 401 }),
    );
    vi.stubGlobal("fetch", fetch);
    localStorage.setItem(desktopTokenKey, "stored-test-value");
    bindApiToken("session-test-token", getEffectiveApiOrigin());

    await search("session-test-token");

    expect(fetch).toHaveBeenCalledTimes(1);
    expect(new Headers(fetch.mock.calls[0]?.[1]?.headers).get("X-Xavier-Token"))
      .toBe("session-test-token");
    expect(localStorage.getItem(desktopTokenKey)).toBe("stored-test-value");
    expect(screen.getByRole("alert")).toHaveTextContent(/Inicia sesión/i);
  });
});
