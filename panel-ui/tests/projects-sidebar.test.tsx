import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import React from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import AppSidebar from "../src/components/AppSidebar";
import ConfigModal from "../src/components/ConfigModal";

const dummyGraphData = {
  nodes: [],
  links: [],
};

describe("Workspace Switcher Consolidation (Sidebar Footer vs ConfigModal)", () => {
  beforeEach(() => {
    localStorage.clear();
    localStorage.setItem(
      "xavier_workspaces",
      JSON.stringify(["default", "swal", "personal", "work"]),
    );
    localStorage.setItem("xavier_active_workspace", "default");
  });

  afterEach(() => {
    localStorage.clear();
    vi.restoreAllMocks();
  });

  it("omits the duplicate Projects workspace switcher from ConfigModal", () => {
    render(
      <ConfigModal
        onClose={vi.fn()}
        graphData={dummyGraphData}
      />,
    );

    expect(screen.queryByText("Projects")).not.toBeInTheDocument();
    expect(screen.queryByRole("button", { name: /add project/i })).not.toBeInTheDocument();
  });

  it("switches active workspace from the pinned sidebar footer and dispatches xavier:workspace-changed", async () => {
    const listener = vi.fn();
    window.addEventListener("xavier:workspace-changed", listener);

    render(
      <AppSidebar
        activeView="chat"
        onSelectView={vi.fn()}
        onOpenSettings={vi.fn()}
        hasTraining={false}
        hasTelecom={false}
        collapsed={false}
        onToggleCollapse={vi.fn()}
        mobileOpen={false}
        onCloseMobile={vi.fn()}
      />,
    );

    const switcher = screen.getByTestId("sidebar-workspace-switcher");
    fireEvent.click(switcher);

    const swalBtn = screen.getByRole("button", { name: "swal" });
    fireEvent.click(swalBtn);

    expect(localStorage.getItem("xavier_active_workspace")).toBe("swal");
    expect(listener).toHaveBeenCalledTimes(1);
    expect(listener.mock.calls[0][0].detail).toEqual({
      workspaceId: "swal",
    });

    window.removeEventListener("xavier:workspace-changed", listener);
  });

  it("creates a new workspace from the sidebar footer switcher and switches to it", async () => {
    render(
      <AppSidebar
        activeView="chat"
        onSelectView={vi.fn()}
        onOpenSettings={vi.fn()}
        hasTraining={false}
        hasTelecom={false}
        collapsed={false}
        onToggleCollapse={vi.fn()}
        mobileOpen={false}
        onCloseMobile={vi.fn()}
      />,
    );

    fireEvent.click(screen.getByTestId("sidebar-workspace-switcher"));
    fireEvent.click(screen.getByRole("button", { name: /new workspace/i }));

    const input = screen.getByPlaceholderText("workspace-name");
    fireEvent.change(input, { target: { value: "my-new-project" } });
    fireEvent.click(screen.getByRole("button", { name: "Add" }));

    await waitFor(() => {
      expect(localStorage.getItem("xavier_active_workspace")).toBe(
        "my-new-project",
      );
    });

    const workspacesInStore = JSON.parse(
      localStorage.getItem("xavier_workspaces") || "[]",
    );
    expect(workspacesInStore).toContain("my-new-project");
  });
});
