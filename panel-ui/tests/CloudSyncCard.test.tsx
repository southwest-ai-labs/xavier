import { render, screen, fireEvent, act, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { setRemoteUrl } from "../src/api/client";
import { MAGIC_LINK_ORIGIN } from "../src/config/magicLink";
import CloudSyncCard from "../src/components/CloudSyncCard";
import Overview from "../src/pages/Overview";

describe("CloudSyncCard Component", () => {
  beforeEach(() => {
    setRemoteUrl(null);
    vi.useFakeTimers({ shouldAdvanceTime: true });
    vi.stubGlobal(
      "fetch",
      vi.fn().mockImplementation((url: string) => {
        if (url.includes("/v1/auth/status")) {
          return Promise.resolve({
            ok: true,
            json: () =>
              Promise.resolve({
                status: "authenticated",
                user_id: "swal-tenant-alpha",
                email: "founder@swal.network",
                role: "founder",
                plan: "founder",
              }),
          });
        }
        if (url.includes("/api/v1/memory/sync/status")) {
          return Promise.resolve({
            ok: true,
            json: () =>
              Promise.resolve({
                status: "ok",
                initialized: true,
                node_id: "swal-tenant-alpha",
                sync_interval_secs: 300,
                last_session: {
                  pulled_count: 50,
                  ended_at: "2026-05-10T12:00:00Z",
                },
              }),
          });
        }
        if (url.includes("/api/v1/memory/sync/push") || url.includes("/xavier/sync/check")) {
          return Promise.resolve({
            ok: true,
            json: () => Promise.resolve({ status: "ok", pushed: 1 }),
          });
        }
        if (url.includes("/auth/magic-link")) {
          return Promise.resolve({
            ok: true,
            json: () =>
              Promise.resolve({
                ok: true,
                magic_url: "https://xavier-cloud.swal.network/auth/magic?token=xyz",
              }),
          });
        }
        return Promise.resolve({ ok: false, text: () => Promise.resolve("not found") });
      }),
    );
  });

  afterEach(() => {
    vi.useRealTimers();
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    setRemoteUrl(null);
    localStorage.clear();
  });

  it("renders live metrics including plan badge, tenant, quota meter and chunks verified", async () => {
    await act(async () => {
      render(<CloudSyncCard token="test-token" />);
    });

    expect(screen.getByText("Cloudflare R2 Cloud Sync")).toBeInTheDocument();
    expect(screen.getByTestId("plan-badge")).toHaveTextContent(/founder/i);
    expect(screen.getByText("swal-tenant-alpha")).toBeInTheDocument();
    expect(screen.getByTestId("chunks-verified")).toBeInTheDocument();
    expect(screen.getByTestId("storage-meter")).toBeInTheDocument();
    expect(screen.getByTestId("storage-percentage")).toBeInTheDocument();
    expect(screen.getByTestId("last-sync-time")).toBeInTheDocument();
  });

  it("triggers incremental sync when Sync Now is clicked", async () => {
    const handleSyncComplete = vi.fn();
    await act(async () => {
      render(<CloudSyncCard token="test-token" onSyncComplete={handleSyncComplete} />);
    });

    const syncButton = screen.getByTestId("sync-now-button");
    expect(syncButton).toBeInTheDocument();

    await act(async () => {
      fireEvent.click(syncButton);
    });

    expect(
      screen.getByText(/Incremental sync completed successfully!/i),
    ).toBeInTheDocument();
    expect(handleSyncComplete).toHaveBeenCalledTimes(1);
  });

  it("offers no magic link on a local API origin and explains why", async () => {
    setRemoteUrl("http://127.0.0.1:8006");
    await act(async () => {
      render(<CloudSyncCard token="test-token" />);
    });

    expect(
      screen.queryByTestId("login-magic-link-button"),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByText(/Login with Magic Link/i),
    ).not.toBeInTheDocument();
    expect(screen.getByTestId("cloud-magic-link-unavailable")).toHaveTextContent(
      /magic link/i,
    );
  });

  it("opens 1-click magic link login modal, submits email and displays confirmation", async () => {
    setRemoteUrl(MAGIC_LINK_ORIGIN);
    await act(async () => {
      render(<CloudSyncCard token="test-token" />);
    });

    const openModalBtn = screen.getByTestId("login-magic-link-button");
    expect(openModalBtn).toBeInTheDocument();

    await act(async () => {
      fireEvent.click(openModalBtn);
    });

    expect(screen.getByText("1-Click Cloud Login")).toBeInTheDocument();
    const emailInput = screen.getByLabelText(/Email Address/i);
    expect(emailInput).toBeInTheDocument();

    await act(async () => {
      fireEvent.change(emailInput, { target: { value: "operator@swal.network" } });
    });

    const submitBtn = screen.getByText("Send Magic Link");
    await act(async () => {
      fireEvent.click(submitBtn);
    });

    await waitFor(() => {
      expect(screen.getByText(/Magic link ready!/i)).toBeInTheDocument();
    });

    const fetchMock = global.fetch as unknown as ReturnType<typeof vi.fn>;
    const magicCall = fetchMock.mock.calls.find((call) =>
      String(call[0]).endsWith("/auth/magic-link"),
    );
    expect(magicCall?.[0]).toBe(`${MAGIC_LINK_ORIGIN}/auth/magic-link`);
    expect((magicCall?.[1] as RequestInit)?.redirect).toBe("error");

    // Close modal via close button
    const closeBtn = screen.getByLabelText("Close modal");
    await act(async () => {
      fireEvent.click(closeBtn);
    });

    expect(screen.queryByText("1-Click Cloud Login")).not.toBeInTheDocument();
  });

  it("renders properly inside the Overview page", async () => {
    await act(async () => {
      render(<Overview token="test-token" />);
    });

    expect(screen.getByTestId("overview-page")).toBeInTheDocument();
    expect(screen.getByText("Node Overview & Cloud Relay")).toBeInTheDocument();
    expect(screen.getByTestId("cloud-sync-card")).toBeInTheDocument();
  });
});
