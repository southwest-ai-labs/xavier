import type React from "react";
import { useEffect, useMemo, useRef } from "react";

interface QrCodeDisplayProps {
  svg?: string;
  value?: string;
}

const SVG_NS = "http://www.w3.org/2000/svg";

const ALLOWED_TAGS = new Set([
  "svg",
  "path",
  "rect",
  "circle",
  "g",
  "defs",
  "title",
]);

const ALLOWED_ATTRS = new Map<string, string>([
  ["viewbox", "viewBox"],
  ["width", "width"],
  ["height", "height"],
  ["d", "d"],
  ["x", "x"],
  ["y", "y"],
  ["fill", "fill"],
  ["stroke", "stroke"],
  ["stroke-width", "stroke-width"],
  ["stroke-linecap", "stroke-linecap"],
  ["stroke-linejoin", "stroke-linejoin"],
  ["transform", "transform"],
  ["xmlns", "xmlns"],
  ["rx", "rx"],
  ["ry", "ry"],
  ["cx", "cx"],
  ["cy", "cy"],
  ["r", "r"],
]);

const isUnsafeAttrValue = (value: string): boolean => {
  const normalized = value.toLowerCase().replace(/[\u0000-\u0020]+/g, "");
  return (
    normalized.includes("javascript:") ||
    normalized.includes("data:") ||
    normalized.includes("vbscript:") ||
    normalized.includes("url(")
  );
};

const reconstructSafeSvgNode = (element: Element): SVGElement | null => {
  const tag = element.tagName.toLowerCase();
  if (!ALLOWED_TAGS.has(tag)) {
    return null;
  }

  const cleanEl = document.createElementNS(SVG_NS, tag);

  for (const attr of Array.from(element.attributes)) {
    const lowerName = attr.name.toLowerCase();
    if (lowerName.startsWith("on")) {
      continue;
    }
    const canonicalName = ALLOWED_ATTRS.get(lowerName);
    if (!canonicalName) {
      continue;
    }
    if (isUnsafeAttrValue(attr.value)) {
      continue;
    }
    cleanEl.setAttribute(canonicalName, attr.value);
  }

  if (tag === "title") {
    cleanEl.textContent = element.textContent ?? "";
    return cleanEl;
  }

  for (const child of Array.from(element.children)) {
    const cleanChild = reconstructSafeSvgNode(child);
    if (cleanChild) {
      cleanEl.appendChild(cleanChild);
    }
  }

  return cleanEl;
};

export const buildSafeSvgElement = (svgString: string): SVGElement | null => {
  if (!svgString) return null;
  try {
    const parser = new DOMParser();
    const doc = parser.parseFromString(svgString, "image/svg+xml");

    if (doc.querySelector("parsererror")) {
      return null;
    }

    const root = doc.documentElement;
    if (!root || root.tagName.toLowerCase() !== "svg") {
      return null;
    }

    return reconstructSafeSvgNode(root);
  } catch (error) {
    console.error("Error sanitizing SVG:", error);
    return null;
  }
};

export const QrCodeDisplay: React.FC<QrCodeDisplayProps> = ({ svg, value }) => {
  const containerRef = useRef<HTMLDivElement>(null);
  const safeSvgNode = useMemo(
    () => (svg ? buildSafeSvgElement(svg) : null),
    [svg],
  );

  useEffect(() => {
    const container = containerRef.current;
    if (!container) return;
    if (safeSvgNode) {
      container.replaceChildren(safeSvgNode.cloneNode(true));
    } else {
      container.replaceChildren();
    }
  }, [safeSvgNode]);

  return (
    <div className="bg-white p-4 rounded-xl inline-block mx-auto">
      {safeSvgNode ? (
        <div ref={containerRef} className="w-48 h-48" />
      ) : (
        <div className="w-48 h-48 bg-gray-200 flex items-center justify-center text-black text-xs text-center p-4">
          {value || "QR Code Placeholder"}
        </div>
      )}
    </div>
  );
};
