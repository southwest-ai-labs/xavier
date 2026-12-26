import { useCallback, useEffect, useRef, useState } from "react";

const TURNSTILE_SCRIPT_ID = "cf-turnstile-script";
const TURNSTILE_SCRIPT_SRC =
  "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";

function getConfiguredSiteKey(): string {
  return import.meta.env?.VITE_TURNSTILE_SITE_KEY?.trim() ?? "";
}

declare global {
  interface Window {
    turnstile?: {
      render: (
        container: string | HTMLElement,
        options: {
          sitekey: string;
          callback: (token: string) => void;
          "error-callback"?: () => void;
          "expired-callback"?: () => void;
          theme?: "dark" | "light" | "auto";
          size?: "normal" | "compact" | "invisible";
        },
      ) => string;
      reset: (widgetId: string) => void;
    };
  }
}

export interface UseTurnstileResult {
  /** Whether a Cloudflare Turnstile site key is configured for this build. */
  enabled: boolean;
  /** Callback ref for the element the widget renders into. Attach it to a `<div>`. */
  containerRef: (element: HTMLDivElement | null) => void;
  /** Current widget token, or null when none has been issued (or it expired). */
  token: string | null;
  /** Resets the widget and clears the token. Call after every attempt: tokens are single-use. */
  reset: () => void;
}

/**
 * Renders the Cloudflare Turnstile widget into whichever element is attached to
 * `containerRef` when `VITE_TURNSTILE_SITE_KEY` is configured. When unset, no
 * external script is loaded and `enabled` is `false`.
 */
export function useTurnstile(): UseTurnstileResult {
  const siteKey = getConfiguredSiteKey();
  const enabled = siteKey.length > 0;
  const [token, setToken] = useState<string | null>(null);
  const elementRef = useRef<HTMLDivElement | null>(null);
  const widgetIdRef = useRef<string | null>(null);

  const renderWidget = useCallback(() => {
    const element = elementRef.current;
    if (!enabled || !window.turnstile || !element || widgetIdRef.current) {
      return;
    }
    try {
      widgetIdRef.current = window.turnstile.render(element, {
        sitekey: siteKey,
        theme: "dark",
        size: "normal",
        callback: (value: string) => setToken(value),
        "expired-callback": () => setToken(null),
        "error-callback": () => setToken(null),
      });
    } catch {}
  }, [enabled, siteKey]);

  const containerRef = useCallback(
    (element: HTMLDivElement | null) => {
      elementRef.current = element;
      if (element === null) {
        // The DOM node (and the widget inside it) is gone; render again on the next mount.
        widgetIdRef.current = null;
        return;
      }
      if (!enabled) return;
      renderWidget();
    },
    [enabled, renderWidget],
  );

  useEffect(() => {
    if (!enabled) return;
    if (window.turnstile) {
      renderWidget();
      return;
    }
    if (typeof document === "undefined") return;
    let script = document.getElementById(
      TURNSTILE_SCRIPT_ID,
    ) as HTMLScriptElement | null;
    if (!script) {
      script = document.createElement("script");
      script.id = TURNSTILE_SCRIPT_ID;
      script.src = TURNSTILE_SCRIPT_SRC;
      script.async = true;
      document.head.appendChild(script);
    }
    script.addEventListener("load", renderWidget);
    return () => script?.removeEventListener("load", renderWidget);
  }, [enabled, renderWidget]);

  const reset = useCallback(() => {
    if (enabled && window.turnstile && widgetIdRef.current) {
      try {
        window.turnstile.reset(widgetIdRef.current);
      } catch {}
    }
    setToken(null);
  }, [enabled]);

  return { enabled, containerRef, token, reset };
}
