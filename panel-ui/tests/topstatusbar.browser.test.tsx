import { act, fireEvent, render, screen, waitFor } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { getRemoteUrl } from "../src/api/client";
import TopStatusBar from "../src/components/TopStatusBar";

describe("TopStatusBar Slim Header & Live Telemetry", () => {
  const originalFetch = global.fetch;

  beforeEach(() => {
    delete (window as any).__TAURI_INTERNALS__;
    localStorage.clear();
  });

  afterEach(() => {
    vi.restoreAllMocks();
    global.fetch = originalFetch;
    delete (window as any).__TAURI_INTERNALS__;
  });

  test("renders at most four controls on desktop with no static GPU or TPM badges and no hover-only gear button", () => {
    global.fetch = vi.fn().mockImplementation(() => new Promise(() => {}));

    render(<TopStatusBar activeTitle="Chat" onOpenConfig={vi.fn()} />);

    const controls = screen.getByTestId("header-controls");
    expect(controls.children.length).toBeLessThanOrEqual(4);
    expect(screen.getByTestId("header-view-title")).toHaveTextContent("Chat");
    expect(screen.queryByTitle("GPU: ON")).not.toBeInTheDocument();
    expect(screen.queryByTitle("TPM HW Encryption Active")).not.toBeInTheDocument();
    expect(screen.queryByText(/TPM/i)).not.toBeInTheDocument();
    expect(screen.queryByLabelText("Configure Status Bar")).not.toBeInTheDocument();
  });

  test("renders loading spinner initially while fetching system health", () => {
    global.fetch = vi.fn().mockImplementation(() => new Promise(() => {}));

    render(<TopStatusBar />);

    expect(screen.getByTestId("loading-spinner")).toBeInTheDocument();
  });

  test("fetches /health and updates CPU/RAM metrics inside System Health popover", async () => {
    global.fetch = vi.fn().mockImplementation((url: string) => {
      if (typeof url === "string" && url.includes("/health")) {
        return Promise.resolve({
          ok: true,
          json: () =>
            Promise.resolve({
              version: "1.4.0",
              system: {
                cpu_usage: 45.5,
                ram_usage_percent: 50.0,
              },
            }),
        });
      }
      return Promise.resolve({
        ok: true,
        json: () => Promise.resolve({}),
      });
    });

    render(<TopStatusBar />);

    await waitFor(() => {
      expect(screen.queryByTestId("loading-spinner")).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "System Health" }));

    expect(screen.getByTitle("CPU: 46%")).toBeInTheDocument();
    expect(global.fetch).toHaveBeenCalledWith(expect.stringContaining("/health"));
  });

  test("uses dynamic invoke mock when __TAURI_INTERNALS__ is present in window", async () => {
    global.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () => Promise.resolve({}),
    });

    const mockInvoke = vi.fn().mockImplementation((cmd: string) => {
      if (cmd === "get_realtime_metrics") {
        return Promise.resolve({
          cpu_percent: 32,
          ram_used_gb: 4,
          ram_total_gb: 16,
        });
      }
      return Promise.resolve({});
    });

    (window as any).__TAURI_INTERNALS__ = {
      invoke: mockInvoke,
      plugins: {},
      transformCallback: (cb: any) => cb,
    };

    render(<TopStatusBar />);

    await waitFor(() => {
      expect(screen.queryByTestId("loading-spinner")).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "System Health" }));

    await waitFor(() => {
      expect(screen.getByTitle("CPU: 32%")).toBeInTheDocument();
    });

    expect(screen.getByTitle("Memory: 4.0GB / 16.0GB")).toBeInTheDocument();
  });

  test("sets up and cleans up polling interval on mount and unmount", async () => {
    const setIntervalSpy = vi.spyOn(global, "setInterval");
    const clearIntervalSpy = vi.spyOn(global, "clearInterval");

    global.fetch = vi.fn().mockResolvedValue({
      ok: true,
      json: () =>
        Promise.resolve({
          system: { cpu_usage: 10, ram_usage_percent: 20 },
        }),
    });

    const { unmount } = render(<TopStatusBar />);

    await waitFor(() => {
      expect(screen.queryByTestId("loading-spinner")).not.toBeInTheDocument();
    });

    expect(setIntervalSpy).toHaveBeenCalled();

    unmount();

    expect(clearIntervalSpy).toHaveBeenCalled();
  });

  test("handles network/fetch error gracefully without crashing", async () => {
    vi.spyOn(console, "debug").mockImplementation(() => {});

    global.fetch = vi.fn().mockRejectedValue(new Error("Network Error"));

    render(<TopStatusBar />);

    await waitFor(() => {
      expect(screen.queryByTestId("loading-spinner")).not.toBeInTheDocument();
    });

    fireEvent.click(screen.getByRole("button", { name: "System Health" }));
    expect(screen.getByTitle("CPU: 0%")).toBeInTheDocument();
  });

  test("displays node indicator button, opens Node modal, and updates remote URL", async () => {
    global.fetch = vi.fn().mockImplementation((url: string) => {
      if (typeof url === "string" && url.includes("/health")) {
        return Promise.resolve({
          ok: true,
          json: () =>
            Promise.resolve({
              system: { cpu_usage: 10, ram_usage_percent: 20 },
            }),
        });
      }
      return Promise.resolve({
        ok: true,
        json: () => Promise.resolve({}),
      });
    });

    render(<TopStatusBar />);

    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: /Local Node.*open node connection settings/i }),
      ).toBeInTheDocument();
    });

    const nodeButton = screen.getByRole("button", {
      name: /Local Node.*open node connection settings/i,
    });
    await act(async () => {
      nodeButton.click();
    });

    expect(screen.getByText("Xavier Node Connectivity")).toBeInTheDocument();

    const input = screen.getByLabelText(/Remote Node Endpoint/) as HTMLInputElement;
    expect(input).toBeInTheDocument();
    fireEvent.change(input, { target: { value: "https://10.0.0.5:8006" } });

    const saveButton = screen.getByRole("button", { name: "Save Remote Node" });
    await act(async () => {
      saveButton.click();
    });

    await waitFor(
      () => {
        expect(saveButton).not.toBeInTheDocument();
      },
      { timeout: 3000 },
    );
    expect(getRemoteUrl()).toBe("https://10.0.0.5:8006");
    localStorage.clear();
  });

  test("opens System Health popover, triggers manual sync push & pull cycle on Sync Now click, and dispatches toast event", async () => {
    const toastListener = vi.fn();
    window.addEventListener("xavier-toast", toastListener);

    global.fetch = vi.fn().mockImplementation((url: string) => {
      if (typeof url === "string" && url.includes("/health")) {
        return Promise.resolve({
          ok: true,
          json: () =>
            Promise.resolve({ system: { cpu_usage: 10, ram_usage_percent: 20 } }),
        });
      }
      if (typeof url === "string" && url.includes("/api/v1/memory/sync/push")) {
        return Promise.resolve({
          ok: true,
          json: () =>
            Promise.resolve({
              status: "ok",
              session: { chunks_sent: 2, chunks_received: 0 },
            }),
        });
      }
      if (typeof url === "string" && url.includes("/api/v1/memory/sync/pull")) {
        return Promise.resolve({
          ok: true,
          json: () =>
            Promise.resolve({
              status: "ok",
              session: { chunks_sent: 0, chunks_received: 3 },
            }),
        });
      }
      return Promise.resolve({
        ok: true,
        json: () => Promise.resolve({}),
      });
    });

    render(<TopStatusBar />);

    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: "System Health" }),
      ).toBeInTheDocument();
    });

    await act(async () => {
      screen.getByRole("button", { name: "System Health" }).click();
    });

    expect(screen.getByText("Memory Sync")).toBeInTheDocument();

    const syncNowButton = screen.getByRole("button", { name: "Sync Now" });
    expect(syncNowButton).toBeInTheDocument();

    await act(async () => {
      syncNowButton.click();
    });

    await waitFor(() => {
      expect(global.fetch).toHaveBeenCalledWith(
        expect.stringContaining("/api/v1/memory/sync/push"),
        expect.any(Object),
      );
      expect(global.fetch).toHaveBeenCalledWith(
        expect.stringContaining("/api/v1/memory/sync/pull"),
        expect.any(Object),
      );
      expect(toastListener).toHaveBeenCalled();
    });

    window.removeEventListener("xavier-toast", toastListener);
  });

  test("dispatches error toast when manual sync fails", async () => {
    const errorToastListener = vi.fn();
    window.addEventListener("xavier-error-toast", errorToastListener);

    global.fetch = vi.fn().mockImplementation((url: string) => {
      if (typeof url === "string" && url.includes("/health")) {
        return Promise.resolve({
          ok: true,
          json: () =>
            Promise.resolve({ system: { cpu_usage: 10, ram_usage_percent: 20 } }),
        });
      }
      if (typeof url === "string" && url.includes("/api/v1/memory/sync/push")) {
        return Promise.resolve({
          ok: false,
          status: 500,
          text: () => Promise.resolve("Internal Server Error"),
        });
      }
      return Promise.resolve({
        ok: true,
        json: () => Promise.resolve({}),
      });
    });

    render(<TopStatusBar />);

    await waitFor(() => {
      expect(
        screen.getByRole("button", { name: "System Health" }),
      ).toBeInTheDocument();
    });

    await act(async () => {
      screen.getByRole("button", { name: "System Health" }).click();
    });

    const syncNowButton = screen.getByRole("button", { name: "Sync Now" });

    await act(async () => {
      syncNowButton.click();
    });

    await waitFor(() => {
      expect(errorToastListener).toHaveBeenCalled();
    });

    window.removeEventListener("xavier-error-toast", errorToastListener);
  });
});
