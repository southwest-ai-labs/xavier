import { act, fireEvent, render, screen } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import OperationModeBadge from "../src/components/OperationModeBadge";
import TopStatusBar from "../src/components/TopStatusBar";

class MockEventSource {
  public url: string;
  public readyState = 0;
  public onopen: ((e: Event) => void) | null = null;
  public onmessage: ((e: MessageEvent) => void) | null = null;
  public onerror: ((e: Event) => void) | null = null;
  private listeners: Record<string, Array<(e: MessageEvent) => void>> = {};

  constructor(url: string) {
    this.url = url;
    MockEventSource.instances.push(this);
  }

  static instances: MockEventSource[] = [];

  addEventListener(type: string, listener: (e: MessageEvent) => void) {
    if (!this.listeners[type]) {
      this.listeners[type] = [];
    }
    this.listeners[type].push(listener);
  }

  removeEventListener(type: string, listener: (e: MessageEvent) => void) {
    if (this.listeners[type]) {
      this.listeners[type] = this.listeners[type].filter((l) => l !== listener);
    }
  }

  close() {
    this.readyState = 2;
  }

  simulateOpen() {
    this.readyState = 1;
    this.onopen?.(new Event("open"));
  }

  simulateError() {
    this.onerror?.(new Event("error"));
  }
}

function setVisibilityState(state: DocumentVisibilityState) {
  Object.defineProperty(document, "visibilityState", {
    configurable: true,
    value: state,
  });
  document.dispatchEvent(new Event("visibilitychange"));
}

function countRequests(fetchMock: ReturnType<typeof vi.fn>, substring: string): number {
  return fetchMock.mock.calls.filter(([url]) => String(url).includes(substring)).length;
}

describe("Centralized header polling and shared notification stream", () => {
  const originalFetch = globalThis.fetch;
  const originalEventSource = globalThis.EventSource;
  const originalVisibilityDescriptor = Object.getOwnPropertyDescriptor(
    Document.prototype,
    "visibilityState",
  );

  beforeEach(() => {
    vi.useFakeTimers();
    MockEventSource.instances = [];
    // @ts-expect-error Mocking global EventSource
    globalThis.EventSource = MockEventSource;
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    Object.defineProperty(document, "visibilityState", {
      configurable: true,
      value: "visible",
    });
  });

  afterEach(() => {
    vi.useRealTimers();
    globalThis.fetch = originalFetch;
    globalThis.EventSource = originalEventSource;
    if (originalVisibilityDescriptor) {
      Object.defineProperty(document, "visibilityState", originalVisibilityDescriptor);
    } else {
      Object.defineProperty(document, "visibilityState", {
        configurable: true,
        value: "visible",
      });
    }
    vi.restoreAllMocks();
  });

  it("shares a single /health poll between TopStatusBar and OperationModeBadge and never overlaps slow /health responses", async () => {
    let resolveHealth: ((value: Response) => void) | null = null;
    let slowHealth = false;

    const fetchMock = vi.fn().mockImplementation((url: string) => {
      const target = String(url);
      if (target.includes("/health")) {
        const makeResponse = () =>
          ({
            ok: true,
            status: 200,
            json: () =>
              Promise.resolve({
                status: "healthy",
                mode: "local-healthy",
                version: "1.4.1",
                system: { cpu_usage: 22, ram_usage_percent: 40 },
                llm: { provider: "ollama", model: "qwen", reachable: true },
              }),
          }) as Response;

        if (slowHealth) {
          return new Promise<Response>((resolve) => {
            resolveHealth = resolve;
          });
        }
        return Promise.resolve(makeResponse());
      }
      if (target.includes("/v1/memories")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve({ pagination: { total: 42 } }),
        } as Response);
      }
      if (target.includes("/notifications")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve([]),
        } as Response);
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        json: () => Promise.resolve({}),
      } as Response);
    });

    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { unmount } = render(
      <>
        <TopStatusBar />
        <OperationModeBadge />
      </>,
    );

    // Flush initial mount fetches
    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    // TopStatusBar + OperationModeBadge mounted together send only 1 /health and 0 provider status calls
    expect(countRequests(fetchMock, "/health")).toBe(1);
    expect(countRequests(fetchMock, "/provider/status")).toBe(0);
    expect(countRequests(fetchMock, "/v1/providers/status")).toBe(0);

    // Enable slow /health response before next cycle
    slowHealth = true;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(countRequests(fetchMock, "/health")).toBe(2);

    // Advance 15 seconds while the 2nd /health request is still pending: must NOT overlap
    await act(async () => {
      await vi.advanceTimersByTimeAsync(15000);
    });
    expect(countRequests(fetchMock, "/health")).toBe(2);

    // Resolve slow /health response; next poll should only start 3s after completion
    slowHealth = false;
    await act(async () => {
      resolveHealth?.({
        ok: true,
        status: 200,
        json: () =>
          Promise.resolve({
            status: "healthy",
            mode: "local-healthy",
            system: { cpu_usage: 25, ram_usage_percent: 45 },
            llm: { provider: "ollama", model: "qwen", reachable: true },
          }),
      } as Response);
      await vi.advanceTimersByTimeAsync(0);
    });
    expect(countRequests(fetchMock, "/health")).toBe(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(2999);
    });
    expect(countRequests(fetchMock, "/health")).toBe(2);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(1);
    });
    expect(countRequests(fetchMock, "/health")).toBe(3);

    unmount();
  });

  it("pauses all header polling when document becomes hidden and triggers one immediate catch-up refresh on visible", async () => {
    const fetchMock = vi.fn().mockImplementation((url: string) => {
      const target = String(url);
      if (target.includes("/health")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () =>
            Promise.resolve({
              status: "healthy",
              mode: "local-healthy",
              system: { cpu_usage: 12, ram_usage_percent: 30 },
              llm: { provider: "ollama", model: "qwen", reachable: true },
            }),
        } as Response);
      }
      if (target.includes("/v1/memories")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve({ pagination: { total: 10 } }),
        } as Response);
      }
      if (target.includes("/notifications")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve([]),
        } as Response);
      }
      return Promise.resolve({
        ok: true,
        status: 200,
        json: () => Promise.resolve({}),
      } as Response);
    });

    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { unmount } = render(<TopStatusBar />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    const es = MockEventSource.instances[0];
    act(() => {
      es.simulateOpen();
    });

    const healthBeforeHide = countRequests(fetchMock, "/health");
    const memoriesBeforeHide = countRequests(fetchMock, "/v1/memories");
    const notifBeforeHide = countRequests(fetchMock, "/notifications");

    // Hide the tab
    act(() => {
      setVisibilityState("hidden");
    });

    // Advance 2 full minutes while hidden: zero background requests
    await act(async () => {
      await vi.advanceTimersByTimeAsync(120_000);
    });

    expect(countRequests(fetchMock, "/health")).toBe(healthBeforeHide);
    expect(countRequests(fetchMock, "/v1/memories")).toBe(memoriesBeforeHide);
    expect(countRequests(fetchMock, "/notifications")).toBe(notifBeforeHide);

    // Return to visible: triggers exactly one immediate catch-up refresh
    await act(async () => {
      setVisibilityState("visible");
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(countRequests(fetchMock, "/health")).toBe(healthBeforeHide + 1);
    expect(countRequests(fetchMock, "/v1/memories")).toBe(memoriesBeforeHide + 1);
    expect(countRequests(fetchMock, "/notifications")).toBe(notifBeforeHide + 1);

    // Polling resumes normally after 3s
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(countRequests(fetchMock, "/health")).toBe(healthBeforeHide + 2);

    unmount();
  });

  it("shares one EventSource between TopStatusBar and NotificationsDropdown and runs zero fallback polls while SSE is open", async () => {
    const dispatchEventSpy = vi.spyOn(window, "dispatchEvent");
    const fetchMock = vi.fn().mockImplementation((url: string, init?: RequestInit) => {
      const target = String(url);
      if (target.includes("/notifications") && init?.method === "PATCH") {
        return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({}) } as Response);
      }
      if (target.includes("/notifications")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () =>
            Promise.resolve([
              {
                id: "n-1",
                islandId: "system",
                title: "Shared Alert",
                body: "Single stream body",
                timestamp: new Date().toISOString(),
                read: false,
                severity: "info",
              },
            ]),
        } as Response);
      }
      if (target.includes("/health")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () =>
            Promise.resolve({
              status: "healthy",
              mode: "local-healthy",
              system: { cpu_usage: 10, ram_usage_percent: 20 },
              llm: { provider: "ollama", model: "qwen", reachable: true },
            }),
        } as Response);
      }
      return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({}) } as Response);
    });

    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { unmount } = render(<TopStatusBar />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    expect(MockEventSource.instances).toHaveLength(1);
    const es = MockEventSource.instances[0];
    act(() => {
      es.simulateOpen();
    });

    // Open NotificationsDropdown via bell button
    const bellButton = screen.getByRole("button", { name: "Notifications" });
    await act(async () => {
      fireEvent.click(bellButton);
      await vi.advanceTimersByTimeAsync(0);
    });

    // Still only 1 EventSource instance and notification is shown immediately
    expect(MockEventSource.instances).toHaveLength(1);
    expect(screen.getByText("Shared Alert")).toBeInTheDocument();

    const notifCallsBeforeWait = countRequests(fetchMock, "/notifications");

    // Advance 2 full minutes with SSE connected: zero 30s fallback polls
    await act(async () => {
      await vi.advanceTimersByTimeAsync(120_000);
    });
    expect(countRequests(fetchMock, "/notifications")).toBe(notifCallsBeforeWait);

    // Mark all read from dropdown updates shared state without xavier:notifications-updated window event
    await act(async () => {
      fireEvent.click(screen.getByText("All read"));
      await vi.advanceTimersByTimeAsync(0);
    });

    const legacySyncEvents = dispatchEventSpy.mock.calls.filter(
      ([evt]) => evt instanceof Event && evt.type === "xavier:notifications-updated",
    );
    expect(legacySyncEvents).toHaveLength(0);
    expect(bellButton).toHaveAttribute("title", expect.stringContaining("0 Unread"));

    // Unmounting closes EventSource cleanly
    unmount();
    expect(es.readyState).toBe(2);
  });

  it("starts guarded 30s fallback polling on SSE error while visible and stops it on reconnect", async () => {
    let resolveSlowNotif: ((value: Response) => void) | null = null;
    let slowNotif = false;

    const fetchMock = vi.fn().mockImplementation((url: string) => {
      const target = String(url);
      if (target.includes("/notifications")) {
        if (slowNotif) {
          return new Promise<Response>((resolve) => {
            resolveSlowNotif = resolve;
          });
        }
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve([]),
        } as Response);
      }
      if (target.includes("/health")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () =>
            Promise.resolve({
              status: "healthy",
              mode: "local-healthy",
              system: { cpu_usage: 10, ram_usage_percent: 20 },
              llm: { provider: "ollama", model: "qwen", reachable: true },
            }),
        } as Response);
      }
      return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({}) } as Response);
    });

    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { unmount } = render(<TopStatusBar />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    const es1 = MockEventSource.instances[0];
    act(() => {
      es1.simulateOpen();
    });

    const initialNotifCalls = countRequests(fetchMock, "/notifications");
    expect(initialNotifCalls).toBe(1);

    // Simulate SSE error while tab is visible
    act(() => {
      es1.simulateError();
    });

    // Enable slow /notifications response to verify in-flight guard on fallback poll
    slowNotif = true;

    // Advance 30s: triggers 1 fallback poll
    await act(async () => {
      await vi.advanceTimersByTimeAsync(30_000);
    });
    expect(countRequests(fetchMock, "/notifications")).toBe(initialNotifCalls + 1);

    // Advance another 60s while slow /notifications is still pending: zero overlapping polls
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(countRequests(fetchMock, "/notifications")).toBe(initialNotifCalls + 1);

    // Resolve slow fallback poll
    slowNotif = false;
    await act(async () => {
      resolveSlowNotif?.({
        ok: true,
        status: 200,
        json: () => Promise.resolve([]),
      } as Response);
      await vi.advanceTimersByTimeAsync(0);
    });

    // Reconnect succeeds on the latest EventSource instance: triggers 1 catch-up fetch and stops fallback polling
    const latestEs = MockEventSource.instances[MockEventSource.instances.length - 1];
    await act(async () => {
      latestEs.simulateOpen();
      await vi.advanceTimersByTimeAsync(0);
    });
    const afterReconnectCalls = countRequests(fetchMock, "/notifications");
    expect(afterReconnectCalls).toBe(initialNotifCalls + 2);

    // Advance 90s while reconnected: zero additional fallback polls
    await act(async () => {
      await vi.advanceTimersByTimeAsync(90_000);
    });
    expect(countRequests(fetchMock, "/notifications")).toBe(afterReconnectCalls);

    unmount();
  });

  it("reduces steady-state 1-minute request volume by eliminating duplicate /health, notifyInterval, and connected-SSE polls", async () => {
    const fetchMock = vi.fn().mockImplementation((url: string) => {
      const target = String(url);
      if (target.includes("/health")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () =>
            Promise.resolve({
              status: "healthy",
              mode: "local-healthy",
              system: { cpu_usage: 10, ram_usage_percent: 20 },
              llm: { provider: "ollama", model: "qwen", reachable: true },
            }),
        } as Response);
      }
      if (target.includes("/v1/memories")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve({ pagination: { total: 5 } }),
        } as Response);
      }
      if (target.includes("/notifications")) {
        return Promise.resolve({
          ok: true,
          status: 200,
          json: () => Promise.resolve([]),
        } as Response);
      }
      return Promise.resolve({ ok: true, status: 200, json: () => Promise.resolve({}) } as Response);
    });

    globalThis.fetch = fetchMock as unknown as typeof fetch;

    const { unmount } = render(<TopStatusBar />);

    await act(async () => {
      await vi.advanceTimersByTimeAsync(0);
    });

    act(() => {
      MockEventSource.instances[0].simulateOpen();
    });

    // Reset counts after initial mount to measure steady-state 60s window
    fetchMock.mockClear();

    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });

    // Steady-state over 60s with 3s post-completion telemetry loop and open SSE:
    // - /health: exactly 20 (down from 28: 20 metricsInterval + 2 notifyInterval + 6 OperationModeBadge)
    // - /v1/memories?limit=1: exactly 20 (down from 22: 20 metricsInterval + 2 notifyInterval)
    // - /notifications: exactly 0 while SSE connected (down from 2-4)
    // - /provider/status: exactly 0 when /health returns mode
    expect(countRequests(fetchMock, "/health")).toBe(20);
    expect(countRequests(fetchMock, "/v1/memories")).toBe(20);
    expect(countRequests(fetchMock, "/notifications")).toBe(0);
    expect(countRequests(fetchMock, "/provider/status")).toBe(0);

    unmount();
  });
});
