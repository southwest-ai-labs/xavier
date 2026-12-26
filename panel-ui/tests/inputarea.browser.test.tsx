import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import { render, screen, fireEvent, act } from "@testing-library/react";
import React from "react";
import InputArea from "../src/components/InputArea";
import { invoke } from "@tauri-apps/api/core";
import { open } from "@tauri-apps/plugin-dialog";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/plugin-dialog", () => ({
  open: vi.fn(),
}));

describe("InputArea browser vs Tauri folder button unit tests", () => {
  const onSendMessage = vi.fn();
  const onOpenConfig = vi.fn();
  const onSystemMessage = vi.fn();

  beforeEach(() => {
    vi.clearAllMocks();
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  afterEach(() => {
    delete (window as unknown as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__;
  });

  it("hides the folder button and does not render a hidden file input in browser mode", () => {
    render(
      <InputArea
        onSendMessage={onSendMessage}
        onOpenConfig={onOpenConfig}
        onSystemMessage={onSystemMessage}
      />
    );

    expect(
      screen.queryByRole("button", { name: "Add project codebase" }),
    ).not.toBeInTheDocument();
    expect(document.querySelector('input[type="file"]')).toBeNull();
    expect(open).not.toHaveBeenCalled();
    expect(invoke).not.toHaveBeenCalled();
  });

  it("uses dynamic open and invoke mocks when in Tauri mode", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      value: {},
      writable: true,
      configurable: true,
    });

    (open as unknown as ReturnType<typeof vi.fn>).mockResolvedValue("/tauri/project/path");
    (invoke as unknown as ReturnType<typeof vi.fn>).mockResolvedValue("Escaneo completado exitosamente");

    render(
      <InputArea
        onSendMessage={onSendMessage}
        onOpenConfig={onOpenConfig}
        onSystemMessage={onSystemMessage}
      />
    );

    const folderBtn = screen.getByRole("button", { name: "Add project codebase" });

    await act(async () => {
      fireEvent.click(folderBtn);
    });

    expect(open).toHaveBeenCalledWith({ directory: true, multiple: false });
    expect(onSystemMessage).toHaveBeenCalledWith(
      "Iniciando escaneo del proyecto en: /tauri/project/path..."
    );
    expect(invoke).toHaveBeenCalledWith("scan_project_folder", {
      path: "/tauri/project/path",
    });
    expect(onSystemMessage).toHaveBeenCalledWith("✅ Escaneo completado exitosamente");
  });

  it("does not crash when onSystemMessage is undefined in Tauri mode", async () => {
    Object.defineProperty(window, "__TAURI_INTERNALS__", {
      value: {},
      writable: true,
      configurable: true,
    });

    (open as unknown as ReturnType<typeof vi.fn>).mockResolvedValue("/tauri/project/path");
    (invoke as unknown as ReturnType<typeof vi.fn>).mockResolvedValue("ok");

    render(
      <InputArea
        onSendMessage={onSendMessage}
        onOpenConfig={onOpenConfig}
      />
    );

    const folderBtn = screen.getByRole("button", { name: "Add project codebase" });

    await act(async () => {
      fireEvent.click(folderBtn);
    });

    expect(open).toHaveBeenCalledWith({ directory: true, multiple: false });
    expect(invoke).toHaveBeenCalledWith("scan_project_folder", {
      path: "/tauri/project/path",
    });
  });
});
