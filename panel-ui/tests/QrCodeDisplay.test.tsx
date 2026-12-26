import { render, screen } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import { QrCodeDisplay } from "../src/components/QrCodeDisplay";

describe("QrCodeDisplay SVG XSS protection", () => {
  it("renders allowed static QR SVG elements and attributes safely", () => {
    const safeSvg = `
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" width="100" height="100">
        <title>2FA QR</title>
        <defs><rect id="r" x="0" y="0" width="10" height="10" /></defs>
        <g fill="#000000">
          <rect x="10" y="10" width="20" height="20" rx="2" ry="2" />
          <circle cx="50" cy="50" r="5" />
          <path d="M0 0h10v10H0z" stroke="#000" stroke-width="1" stroke-linecap="round" stroke-linejoin="round" transform="translate(5,5)" />
        </g>
      </svg>
    `;

    const { container } = render(<QrCodeDisplay svg={safeSvg} />);
    const svg = container.querySelector("svg");
    expect(svg).not.toBeNull();
    expect(svg?.getAttribute("viewBox")).toBe("0 0 100 100");
    expect(container.querySelector("rect")).not.toBeNull();
    expect(container.querySelector("circle")).not.toBeNull();
    expect(container.querySelector("path")).not.toBeNull();
    expect(container.querySelector("title")?.textContent).toBe("2FA QR");
  });

  it("strips SMIL <animate>, <set>, <use>, <foreignObject>, <script>, <style>, and onload handlers", () => {
    const maliciousSvg = `
      <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 100 100" onload="alert(1)">
        <script>alert("xss")</script>
        <style>body { background: url(javascript:alert(1)); }</style>
        <animate attributeName="href" values="javascript:alert(1)" />
        <set attributeName="onbegin" to="alert(1)" />
        <use href="https://evil.example/payload.svg#xss" />
        <foreignObject width="100" height="100">
          <body xmlns="http://www.w3.org/1999/xhtml"><img src="x" onerror="alert(1)" /></body>
        </foreignObject>
        <rect x="10" y="10" width="20" height="20" onclick="alert(1)" fill="url(javascript:alert(1))" />
        <path d="M0 0h10v10H0z" onmouseover="alert(1)" />
      </svg>
    `;

    const { container } = render(<QrCodeDisplay svg={maliciousSvg} />);
    const svg = container.querySelector("svg");
    expect(svg).not.toBeNull();
    expect(svg?.hasAttribute("onload")).toBe(false);
    expect(container.querySelector("script")).toBeNull();
    expect(container.querySelector("style")).toBeNull();
    expect(container.querySelector("animate")).toBeNull();
    expect(container.querySelector("set")).toBeNull();
    expect(container.querySelector("use")).toBeNull();
    expect(container.querySelector("foreignObject")).toBeNull();

    const rect = container.querySelector("rect");
    expect(rect).not.toBeNull();
    expect(rect?.hasAttribute("onclick")).toBe(false);
    expect(rect?.hasAttribute("fill")).toBe(false);

    const path = container.querySelector("path");
    expect(path).not.toBeNull();
    expect(path?.hasAttribute("onmouseover")).toBe(false);
  });

  it("falls back to placeholder when SVG is invalid", () => {
    render(<QrCodeDisplay svg="<svg><unclosed>" value="FALLBACK-CODE" />);
    expect(screen.getByText("FALLBACK-CODE")).toBeInTheDocument();
  });
});
