import { fireEvent, render, screen } from "@testing-library/react";
import { X } from "lucide-react";
import React from "react";
import { describe, expect, it, vi } from "vitest";
import { ApiKeyInput } from "../src/components/ApiKeyInput";
import { PasswordInput } from "../src/components/PasswordInput";
import { IconButton } from "../src/components/ui/IconButton";
import { Switch } from "../src/components/ui/Switch";

describe("Accessible UI Primitives (WCAG 2.2 SC 2.5.8)", () => {
  it("IconButton enforces 24x24 minimum classes, aria-label, focus-visible ring, and click handling", () => {
    const onClick = vi.fn();
    render(<IconButton aria-label="Close panel" onClick={onClick}><X className="w-3.5 h-3.5" aria-hidden="true" /></IconButton>);
    const btn = screen.getByRole("button", { name: "Close panel" });
    expect(btn.getAttribute("type")).toBe("button");
    for (const cls of ["min-w-6", "min-h-6", "inline-flex", "items-center", "justify-center", "focus-visible:ring-2"]) {
      expect(btn.className).toContain(cls);
    }
    fireEvent.click(btn);
    expect(onClick).toHaveBeenCalledTimes(1);
  });

  it("Switch renders role=switch with aria-checked, minimum 24px height, and toggles on click", () => {
    const onCheckedChange = vi.fn();
    const { rerender } = render(<Switch checked={false} onCheckedChange={onCheckedChange} aria-label="Enable sync" />);
    const sw = screen.getByRole("switch", { name: "Enable sync" });
    expect(sw.getAttribute("type")).toBe("button");
    expect(sw.getAttribute("aria-checked")).toBe("false");
    expect(sw.className).toContain("min-h-6");
    expect(sw.className).toContain("focus-visible:ring-2");
    fireEvent.click(sw);
    expect(onCheckedChange).toHaveBeenCalledWith(true);
    rerender(<Switch checked={true} onCheckedChange={onCheckedChange} aria-label="Enable sync" />);
    expect(sw.getAttribute("aria-checked")).toBe("true");
  });

  it("PasswordInput renders full-height min-w-9 toggle and pr-10 padding in default and studio variants", () => {
    render(<PasswordInput id="pwd-default" label="Password" />);
    const input = screen.getByLabelText("Password");
    expect(input.className).toContain("pr-10");
    expect(input.getAttribute("type")).toBe("password");
    const toggle = screen.getByRole("button", { name: "Show password" });
    for (const cls of ["inset-y-0", "right-0", "min-w-9"]) expect(toggle.className).toContain(cls);
    expect(toggle.getAttribute("aria-pressed")).toBe("false");
    fireEvent.click(toggle);
    expect(input.getAttribute("type")).toBe("text");
    expect(screen.getByRole("button", { name: "Hide password" }).getAttribute("aria-pressed")).toBe("true");

    render(<PasswordInput id="pwd-studio" label="Studio Password" variant="studio" />);
    expect(screen.getByLabelText("Studio Password").className).toContain("pr-10");
    const studioToggle = screen.getByRole("button", { name: "Show password" });
    for (const cls of ["inset-y-0", "right-0", "min-w-9"]) expect(studioToggle.className).toContain(cls);
  });

  it("ApiKeyInput renders full-height min-w-9 toggle and pr-10 input padding", () => {
    render(
      <ApiKeyInput label="OpenAI Key" value="sk-test-123" onChange={vi.fn()} onTest={vi.fn().mockResolvedValue(undefined)} onRemove={vi.fn()} />,
    );
    const input = screen.getByLabelText("OpenAI Key");
    expect(input.className).toContain("pr-10");
    const toggle = screen.getByRole("button", { name: "Show API key" });
    for (const cls of ["inset-y-0", "right-0", "min-w-9"]) expect(toggle.className).toContain(cls);
    fireEvent.click(toggle);
    expect(input.getAttribute("type")).toBe("text");
    expect(screen.getByRole("button", { name: "Hide API key" })).toBeDefined();
  });
});
