import { act, render, screen } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useTurnstile } from "../src/auth/useTurnstile";

function TurnstileHarness({
  onResult,
}: {
  onResult: (result: ReturnType<typeof useTurnstile>) => void;
}) {
  const result = useTurnstile();
  onResult(result);
  return result.enabled ? (
    <div ref={result.containerRef} data-testid="turnstile-container" />
  ) : null;
}

describe("useTurnstile", () => {
  beforeEach(() => {
    vi.unstubAllEnvs();
    delete window.turnstile;
    document.getElementById("cf-turnstile-script")?.remove();
  });

  afterEach(() => {
    vi.unstubAllEnvs();
    delete window.turnstile;
    document.getElementById("cf-turnstile-script")?.remove();
  });

  it("skips loading the Cloudflare script and rendering when VITE_TURNSTILE_SITE_KEY is unset", () => {
    vi.stubEnv("VITE_TURNSTILE_SITE_KEY", "");
    const renderMock = vi.fn(() => "widget-should-not-render");
    const resetMock = vi.fn();
    window.turnstile = { render: renderMock, reset: resetMock };

    let latest: ReturnType<typeof useTurnstile> | undefined;
    render(<TurnstileHarness onResult={(res) => (latest = res)} />);

    expect(latest?.enabled).toBe(false);
    expect(latest?.token).toBeNull();
    expect(screen.queryByTestId("turnstile-container")).not.toBeInTheDocument();
    expect(document.getElementById("cf-turnstile-script")).toBeNull();
    expect(renderMock).not.toHaveBeenCalled();

    act(() => {
      latest?.reset();
    });
    expect(resetMock).not.toHaveBeenCalled();
  });

  it("treats whitespace-only VITE_TURNSTILE_SITE_KEY as disabled", () => {
    vi.stubEnv("VITE_TURNSTILE_SITE_KEY", "   ");

    let latest: ReturnType<typeof useTurnstile> | undefined;
    render(<TurnstileHarness onResult={(res) => (latest = res)} />);

    expect(latest?.enabled).toBe(false);
    expect(document.getElementById("cf-turnstile-script")).toBeNull();
  });

  it("injects the Cloudflare Turnstile script when configured and window.turnstile is absent", () => {
    vi.stubEnv("VITE_TURNSTILE_SITE_KEY", " 0x4AAAAAAA_configured_key ");

    let latest: ReturnType<typeof useTurnstile> | undefined;
    render(<TurnstileHarness onResult={(res) => (latest = res)} />);

    expect(latest?.enabled).toBe(true);
    expect(screen.getByTestId("turnstile-container")).toBeInTheDocument();
    const script = document.getElementById(
      "cf-turnstile-script",
    ) as HTMLScriptElement | null;
    expect(script).not.toBeNull();
    expect(script?.src).toBe(
      "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit",
    );
  });

  it("renders the widget with the trimmed site key, captures token, and resets cleanly", () => {
    vi.stubEnv("VITE_TURNSTILE_SITE_KEY", "  0x4AAAAAAA_live_key  ");
    let capturedCallback: ((token: string) => void) | undefined;
    const renderMock = vi.fn((_el, options) => {
      capturedCallback = options.callback;
      return "widget-123";
    });
    const resetMock = vi.fn();
    window.turnstile = { render: renderMock, reset: resetMock };

    let latest: ReturnType<typeof useTurnstile> | undefined;
    render(<TurnstileHarness onResult={(res) => (latest = res)} />);

    expect(latest?.enabled).toBe(true);
    expect(renderMock).toHaveBeenCalledTimes(1);
    expect(renderMock).toHaveBeenCalledWith(
      expect.any(HTMLDivElement),
      expect.objectContaining({
        sitekey: "0x4AAAAAAA_live_key",
        theme: "dark",
        size: "normal",
      }),
    );

    act(() => {
      capturedCallback?.("cf-token-abc");
    });
    expect(latest?.token).toBe("cf-token-abc");

    act(() => {
      latest?.reset();
    });
    expect(resetMock).toHaveBeenCalledWith("widget-123");
    expect(latest?.token).toBeNull();
  });
});
