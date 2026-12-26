import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, waitFor } from "@testing-library/react";
import { LoginPage } from "../src/auth/LoginPage";
import { setRemoteUrl } from "../src/api/client";
import React from "react";

// Mock ParticleBackground
vi.mock("../src/components/ParticleBackground", () => ({
  default: () => <div data-testid="particle-bg" />,
}));

describe("LoginPage (Passwordless Magic Link)", () => {
  const originalFetch = global.fetch;

  beforeEach(() => {
    vi.restoreAllMocks();
    localStorage.clear();
    setRemoteUrl("https://xavier-cloud.swal.network");
  });

  afterEach(() => {
    global.fetch = originalFetch;
    setRemoteUrl(null);
    localStorage.clear();
  });

  it("renders email-only passwordless form correctly", () => {
    render(<LoginPage />);

    expect(screen.getByRole("heading", { name: "Xavier" })).toBeInTheDocument();
    expect(screen.getByText("Sign in to your workspace")).toBeInTheDocument();
    expect(screen.getByLabelText("Email")).toBeInTheDocument();
    expect(screen.getByRole("button", { name: "Sign in" })).toBeInTheDocument();

    // Turnstile container is omitted when VITE_TURNSTILE_SITE_KEY is unset
    expect(screen.queryByTestId("turnstile-container")).not.toBeInTheDocument();

    // Verify password and 2FA fields are strictly absent in magic link mode
    expect(screen.queryByLabelText("Password")).not.toBeInTheDocument();
    expect(screen.queryByText("Enter 2FA Code")).not.toBeInTheDocument();
    expect(screen.queryByText("Create account")).not.toBeInTheDocument();

    // Verify toggle link to password & 2FA mode is present
    const toggleBtn = screen.getByText("Otros métodos de acceso (Contraseña / 2FA)");
    expect(toggleBtn).toBeInTheDocument();

    // Switch to password mode
    fireEvent.click(toggleBtn);
    expect(screen.getByLabelText("Password")).toBeInTheDocument();
    expect(screen.getByText("Create account")).toBeInTheDocument();
    expect(screen.getByText("Forgot password?")).toBeInTheDocument();
    expect(screen.queryByText(/Argon2id/i)).not.toBeInTheDocument();

    // Switch back to magic link mode
    fireEvent.click(screen.getByText("← Volver a acceso por Magic Link"));
    expect(screen.queryByLabelText("Password")).not.toBeInTheDocument();
  });

  it("collapses server settings by default, shows active host, and allows editing on expand", () => {
    render(<LoginPage />);

    const toggle = screen.getByRole("button", {
      name: /Server settings · xavier-cloud\.swal\.network/i,
    });
    expect(toggle).toHaveAttribute("aria-expanded", "false");
    expect(screen.queryByLabelText("Xavier server URL")).not.toBeInTheDocument();

    fireEvent.click(toggle);
    expect(toggle).toHaveAttribute("aria-expanded", "true");
    const urlInput = screen.getByLabelText("Xavier server URL");
    expect(urlInput).toBeInTheDocument();

    fireEvent.change(urlInput, { target: { value: "" } });
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect(
      screen.getByRole("button", { name: /Server settings · Same origin/i }),
    ).toBeInTheDocument();
  });

  it("submits email to magic-link endpoint and shows redirect status on success", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      status: 200,
      headers: new Headers({ "content-type": "application/json" }),
      json: async () => ({
        ok: true,
        magic_url: "https://xavier-cloud.swal.network/auth/magic?token=mtk_test123",
      }),
    });
    global.fetch = fetchMock;

    render(<LoginPage />);

    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "operator@xavier.local" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => {
      expect(fetchMock).toHaveBeenCalledWith(
        "https://xavier-cloud.swal.network/auth/magic-link",
        expect.objectContaining({
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ email: "operator@xavier.local" }),
          redirect: "error",
        }),
      );
    });

    await waitFor(() => {
      expect(
        screen.getByText("MAGIC LINK GENERATED - REDIRECTING..."),
      ).toBeInTheDocument();
    });
  });

  it("displays error message when magic-link endpoint fails", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: false,
      status: 429,
      headers: new Headers({ "content-type": "application/json" }),
      json: async () => ({
        ok: false,
        error: "Rate limit exceeded. Please wait.",
      }),
    });
    global.fetch = fetchMock;

    render(<LoginPage />);

    fireEvent.change(screen.getByLabelText("Email"), {
      target: { value: "operator@xavier.local" },
    });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));

    await waitFor(() => {
      expect(
        screen.getByText("Rate limit exceeded. Please wait."),
      ).toBeInTheDocument();
    });
  });
});
