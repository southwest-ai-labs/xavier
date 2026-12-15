import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  bindApiToken,
  clearApiTokenBinding,
  setRemoteUrl,
} from "../src/api/client";
import { PureRagView } from "../src/components/PureRag/PureRagView";

describe("PureRagView origin switch during a pending search", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    localStorage.clear();
    sessionStorage.clear();
    setRemoteUrl(null);
    clearApiTokenBinding();
  });

  afterEach(() => {
    cleanup();
    vi.useRealTimers();
    vi.unstubAllGlobals();
    setRemoteUrl(null);
    clearApiTokenBinding();
    localStorage.clear();
    sessionStorage.clear();
  });

  it("sends no old token on the fallback request after the origin changes", async () => {
    setRemoteUrl("https://origin-a.example");
    bindApiToken("old-origin-token", "https://origin-a.example");

    let resolvePrimary!: (response: Response) => void;
    const primaryResponse = new Promise<Response>((resolve) => {
      resolvePrimary = resolve;
    });
    const fetchMock = vi.fn((input: RequestInfo | URL, _init?: RequestInit) => {
      const url = String(input);
      if (url.includes("/v1/memories/search")) return primaryResponse;
      return Promise.resolve(Response.json({ results: [] }));
    });
    vi.stubGlobal("fetch", fetchMock);

    render(
      <PureRagView token="old-origin-token" onNavigateToGraph={vi.fn()} />,
    );
    fireEvent.change(screen.getByPlaceholderText(/Buscar en la memoria RAG/i), {
      target: { value: "test query" },
    });
    await act(async () => {
      await vi.advanceTimersByTimeAsync(150);
    });

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(String(fetchMock.mock.calls[0]?.[0])).toBe(
      "https://origin-a.example/v1/memories/search",
    );
    expect(
      (fetchMock.mock.calls[0]?.[1]?.headers as Record<string, string>)[
        "X-Xavier-Token"
      ],
    ).toBe("old-origin-token");

    // Switch the effective server origin while the primary request is pending.
    await act(async () => {
      setRemoteUrl("https://origin-b.example");
    });

    await act(async () => {
      resolvePrimary(Response.json({ results: [] }));
      await Promise.resolve();
      await Promise.resolve();
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(fetchMock).toHaveBeenCalledTimes(2);
    expect(String(fetchMock.mock.calls[1]?.[0])).toBe(
      "https://origin-b.example/memory/search",
    );
    const fallbackHeaders = fetchMock.mock.calls[1]?.[1]
      ?.headers as Record<string, string>;
    expect(fallbackHeaders["X-Xavier-Token"]).toBeUndefined();
    expect(JSON.stringify(fallbackHeaders)).not.toContain("old-origin-token");
  });
});
