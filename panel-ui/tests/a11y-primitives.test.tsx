import { fireEvent, render, screen } from "@testing-library/react";
import { X } from "lucide-react";
import React from "react";
import { describe, expect, it, vi } from "vitest";
import { ApiKeyInput } from "../src/components/ApiKeyInput";
import { PasswordInput } from "../src/components/PasswordInput";
import { IconButton } from "../src/components/ui/IconButton";
import { Switch } from "../src/components/ui/Switch";

describe("Accessible UI Primitives (WCAG 2.2 SC 2.5.8)", () => {
  describe("IconButton", () => {
    it("renders a native button with 24x24 minimum classes, aria-label, and focus-visible ring", () => {
      const onClick = vi.fn();
      render(
        <IconButton aria-label="Close panel" onClick={onClick}>
          <X className="w-3.5 h-3.5" aria-hidden="true" />
        </IconButton>,
      );

      const btn = screen.getByRole("button", { name: "Close panel" });
      expect(btn.getAttribute("type")).toBe("button");
      expect(btn.className).toContain("min-w-6");
      expect(btn.className).toContain("min-h-6");
      expect(btn.className).toContain("inline-flex");
      expect(btn.className).toContain("items-center");
      expect(btn.className).toContain("justify-center");
      expect(btn.className).toContain("focus-visible:ring-2");

      fireEvent.click(btn);
      expect(onClick).toHaveBeenCalledTimes(1);
    });
  });

  describe("Switch", () => {
    it("renders role=switch with aria-checked, minimum 24px height, and toggles on click", () => {
      const onCheckedChange = vi.fn();
      const { rerender } = render(
        <Switch
          checked={false}
          onCheckedChange={onCheckedChange}
          aria-label="Enable sync"
        />,
      );

      const sw = screen.getByRole("switch", { name: "Enable sync" });
      expect(sw.getAttribute("type")).toBe("button");
      expect(sw.getAttribute("aria-checked")).toBe("false");
      expect(sw.className).toContain("min-h-6");
      expect(sw.className).toContain("focus-visible:ring-2");

      fireEvent.click(sw);
      expect(onCheckedChange).toHaveBeenCalledWith(true);

      rerender(
        <Switch
          checked={true}
          onCheckedChange={onCheckedChange}
          aria-label="Enable sync"
        />,
      );
      expect(sw.getAttribute("aria-checked")).toBe("true");
    });
  });

  describe("PasswordInput", () => {
    it("renders full-height min-w-9 toggle and pr-10 input padding in default variant", () => {
      render(<PasswordInput id="pwd-default" label="Password" />);

      const input = screen.getByLabelText("Password");
      expect(input.className).toContain("pr-10");
      expect(input.getAttribute("type")).toBe("password");

      const toggle = screen.getByRole("button", { name: "Show password" });
      expect(toggle.className).toContain("inset-y-0");
      expect(toggle.className).toContain("right-0");
      expect(toggle.className).toContain("min-w-9");
      expect(toggle.getAttribute("aria-pressed")).toBe("false");

      fireEvent.click(toggle);
      expect(input.getAttribute("type")).toBe("text");
      expect(
        screen.getByRole("button", { name: "Hide password" }).getAttribute("aria-pressed"),
      ).toBe("true");
    });

    it("renders full-height min-w-9 toggle and pr-10 input padding in studio variant", () => {
      render(<PasswordInput id="pwd-studio" label="Studio Password" variant="studio" />);

      const input = screen.getByLabelText("Studio Password");
      expect(input.className).toContain("pr-10");

      const toggle = screen.getByRole("button", { name: "Show password" });
      expect(toggle.className).toContain("inset-y-0");
      expect(toggle.className).toContain("right-0");
      expect(toggle.className).toContain("min-w-9");
    });
  });

  describe("ApiKeyInput", () => {
    it("renders full-height min-w-9 toggle and pr-10 input padding", () => {
      render(
        <ApiKeyInput
          label="OpenAI Key"
          value="sk-test-123"
          onChange={vi.fn()}
          onTest={vi.fn().mockResolvedValue(undefined)}
          onRemove={vi.fn()}
        />,
      );

      const input = screen.getByLabelText("OpenAI Key");
      expect(input.className).toContain("pr-10");

      const toggle = screen.getByRole("button", { name: "Show API key" });
      expect(toggle.className).toContain("inset-y-0");
      expect(toggle.className).toContain("right-0");
      expect(toggle.className).toContain("min-w-9");

      fireEvent.click(toggle);
      expect(input.getAttribute("type")).toBe("text");
      expect(screen.getByRole("button", { name: "Hide API key" })).toBeDefined();
    });
  });
});
