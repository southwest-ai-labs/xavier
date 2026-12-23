import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { createElement } from "react";
import { describe, it, expect, beforeEach, vi } from "vitest";
import {
  detectLocale,
  getLocale,
  setLocale,
  t,
  LANGUAGE_OPTIONS,
  INTERNAL_LANGUAGES,
  getInternalLocale,
  type SupportedLanguage,
} from "../src/i18n";
import { TRANSLATIONS } from "../src/i18n/translations";
import { XavierLandingView } from "../src/components/XavierLandingView";
import { CANONICAL_ROADMAP, FEATURE_CATALOG, MCP_TOOLS_SUITE } from "../src/constants/landingData";

describe("Xavier i18n System", () => {
  beforeEach(() => {
    localStorage.clear();
    setLocale("en");
  });

  it("registers all top 10 world languages", () => {
    const expectedLangs: SupportedLanguage[] = [
      "en",
      "es",
      "zh",
      "hi",
      "ar",
      "fr",
      "pt",
      "bn",
      "ru",
      "ur",
    ];
    const registeredCodes = LANGUAGE_OPTIONS.map((l) => l.code);
    expectedLangs.forEach((lang) => {
      expect(registeredCodes).toContain(lang);
    });
    expect(LANGUAGE_OPTIONS.length).toBe(10);
  });

  it("correctly identifies RTL for Arabic and Urdu", () => {
    const ar = LANGUAGE_OPTIONS.find((l) => l.code === "ar");
    const ur = LANGUAGE_OPTIONS.find((l) => l.code === "ur");
    const es = LANGUAGE_OPTIONS.find((l) => l.code === "es");
    const en = LANGUAGE_OPTIONS.find((l) => l.code === "en");

    expect(ar?.dir).toBe("rtl");
    expect(ur?.dir).toBe("rtl");
    expect(es?.dir).toBe("ltr");
    expect(en?.dir).toBe("ltr");
  });

  it("translates core keys in English and Spanish", () => {
    setLocale("en");
    expect(t("hero.title")).toBe("Memory for AI agents");

    setLocale("es");
    expect(t("hero.title")).toBe("Memoria para agentes de IA");
  });

  it("strictly clamps internal UI languages to EN and ES only", () => {
    expect(INTERNAL_LANGUAGES.map((l) => l.code)).toEqual(["en", "es"]);

    setLocale("es");
    expect(getInternalLocale()).toBe("es");

    setLocale("en");
    expect(getInternalLocale()).toBe("en");

    // When set to Chinese or Arabic, internal locale safely defaults to English
    setLocale("zh");
    expect(getInternalLocale()).toBe("en");

    setLocale("ar");
    expect(getInternalLocale()).toBe("en");

    setLocale("ru");
    expect(getInternalLocale()).toBe("en");
  });

  it("detects browser locale automatically", () => {
    const originalNavigator = window.navigator;
    try {
      Object.defineProperty(window, "navigator", {
        value: { languages: ["es-ES", "es", "en"], language: "es-ES" },
        configurable: true,
      });
      localStorage.removeItem("xavier_locale");
      expect(detectLocale()).toBe("es");
    } finally {
      Object.defineProperty(window, "navigator", {
        value: originalNavigator,
        configurable: true,
      });
    }
  });
});

describe("Xavier Landing Data & Metadata", () => {
  it("includes all 3 canonical roadmap phases", () => {
    expect(CANONICAL_ROADMAP.length).toBe(3);
    expect(CANONICAL_ROADMAP[0].version).toBe("v0.1.0");
    expect(CANONICAL_ROADMAP[1].version).toBe("v0.2");
    expect(CANONICAL_ROADMAP[2].version).toBe("v1.0 - v1.3");
  });

  it("features catalog distinguishes V1 Core and Experimental Opt-In", () => {
    const v1Core = FEATURE_CATALOG.filter((f) => f.tier === "v1_core");
    const experimental = FEATURE_CATALOG.filter((f) => f.tier === "experimental_opt_in");

    expect(v1Core.length).toBeGreaterThan(5);
    expect(experimental.length).toBeGreaterThan(1);
    v1Core.forEach((feat) => {
      expect(feat.status).toBe("stable");
    });
  });

  it("exposes canonical MCP tools across all domains", () => {
    const categories = new Set(MCP_TOOLS_SUITE.map((t) => t.category));
    expect(categories.has("memory")).toBe(true);
    expect(categories.has("codegraph")).toBe(true);
    expect(categories.has("context")).toBe(true);
    expect(categories.has("security")).toBe(true);
    expect(categories.has("wiki")).toBe(true);
    expect(categories.has("pageindex")).toBe(true);
  });

  const banned =
    /soberan|sovereign|souverain|суверен|主权|sub-?milli|submiliseg|\d\s?ms\b|tokens?\/s|zero[- ]leak|cero fugas|\$SWAL|karma|wallet|\bDAO\b|60-90%|\b100%/i;

  it("publishes no unmeasured figures, sovereignty or token wording", () => {
    const text = JSON.stringify([TRANSLATIONS, CANONICAL_ROADMAP, FEATURE_CATALOG, MCP_TOOLS_SUITE]);
    expect(text.match(banned)?.[0]).toBeUndefined();
  });

  it("renders that copy in every tool tab and links the cloud to the page people open", () => {
    const { container } = render(createElement(XavierLandingView));
    for (const tab of [/CLI/, /REST/]) {
      expect(container.textContent?.match(banned)?.[0]).toBeUndefined();
      fireEvent.click(screen.getAllByRole("button", { name: tab })[0]);
    }
    expect(container.textContent?.match(banned)?.[0]).toBeUndefined();

    const cloudLinks = screen.getAllByRole("link", { name: /Xavier Cloud/ });
    expect(cloudLinks.length).toBeGreaterThan(2);
    for (const link of cloudLinks) {
      expect(link.getAttribute("href")).toBe("https://xavier-cloud.swal.network");
    }
    cleanup();
  });
});
