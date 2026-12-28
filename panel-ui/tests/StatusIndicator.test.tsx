import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  STATUS_VARIANT_CONFIG,
  StatusIndicator,
  type StatusVariant,
} from "../src/components/ui/StatusIndicator";

const ALL_VARIANTS: StatusVariant[] = [
  "online",
  "running",
  "healthy",
  "connected",
  "active",
  "degraded",
  "warning",
  "offline",
  "error",
  "standby",
  "info",
];

describe("StatusIndicator", () => {
  it.each(ALL_VARIANTS)(
    "renders variant '%s' with decorative aria-hidden SVG icon and visible label by default",
    (variant) => {
      const { container } = render(<StatusIndicator status={variant} />);
      const expectedLabel = STATUS_VARIANT_CONFIG[variant].defaultLabel;

      const root = screen.getByTestId("status-indicator");
      expect(root).toHaveAttribute("data-status", variant);

      const labelEl = screen.getByText(expectedLabel);
      expect(labelEl).toBeInTheDocument();
      expect(labelEl).not.toHaveClass("sr-only");

      const svg = container.querySelector("svg");
      expect(svg).not.toBeNull();
      expect(svg).toHaveAttribute("aria-hidden", "true");
    },
  );

  it("renders sr-only accessible text when showLabel is false", () => {
    const { container } = render(
      <StatusIndicator status="online" showLabel={false} />,
    );

    const labelEl = screen.getByText("Online");
    expect(labelEl).toBeInTheDocument();
    expect(labelEl).toHaveClass("sr-only");

    const svg = container.querySelector("svg");
    expect(svg).not.toBeNull();
    expect(svg).toHaveAttribute("aria-hidden", "true");
  });

  it("supports custom label overrides", () => {
    render(<StatusIndicator status="healthy" label="Success" />);

    expect(screen.getByText("Success")).toBeInTheDocument();
    expect(screen.queryByText("Healthy")).not.toBeInTheDocument();
  });

  it("marks optional pulse ring with aria-hidden='true'", () => {
    const { container } = render(<StatusIndicator status="running" pulse />);

    const pulseRing = container.querySelector(".animate-ping");
    expect(pulseRing).not.toBeNull();
    expect(pulseRing).toHaveAttribute("aria-hidden", "true");
  });

  it("uses distinct icon shapes across semantic categories (healthy vs warning vs error vs offline vs info)", () => {
    const categoryVariants: StatusVariant[] = [
      "healthy",
      "warning",
      "error",
      "offline",
      "info",
    ];
    const iconSet = new Set(
      categoryVariants.map((variant) => STATUS_VARIANT_CONFIG[variant].icon),
    );
    expect(iconSet.size).toBe(5);
  });
});
