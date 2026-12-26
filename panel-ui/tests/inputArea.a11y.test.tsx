import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen } from "@testing-library/react";
import React from "react";
import InputArea from "../src/components/InputArea";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

describe("InputArea accessibility", () => {
  afterEach(() => {
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  it("exposes aria-labels on browser composer controls without fake mic or folder picker", () => {
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
    render(<InputArea onSendMessage={vi.fn()} onOpenConfig={vi.fn()} />);

    expect(
      screen.getByRole("button", { name: "Open Control Node" }),
    ).toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Add project codebase" }),
    ).not.toBeInTheDocument();
    expect(
      screen.queryByRole("button", { name: "Record audio" }),
    ).not.toBeInTheDocument();
    expect(
      screen.getByRole("button", { name: "Send command" }),
    ).toBeInTheDocument();
    expect(
      screen.getByRole("textbox", { name: "Command input" }),
    ).toBeInTheDocument();
  });

  it("exposes Add project codebase aria-label in Tauri desktop mode", () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      value: {},
      writable: true,
      configurable: true,
    });
    render(<InputArea onSendMessage={vi.fn()} onOpenConfig={vi.fn()} />);

    expect(
      screen.getByRole("button", { name: "Add project codebase" }),
    ).toBeInTheDocument();
  });
});
