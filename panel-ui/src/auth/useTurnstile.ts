import { useCallback, useEffect, useRef, useState } from "react";

/** Cloudflare's always-pass test key; used when VITE_TURNSTILE_SITE_KEY is unset. */
const TURNSTILE_TEST_SITE_KEY = "1x00000000000000000000AA";
const TURNSTILE_SCRIPT_ID = "cf-turnstile-script";
const TURNSTILE_SCRIPT_SRC =
  "https://challenges.cloudflare.com/turnstile/v0/api.js?render=explicit";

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
  /** Callback ref for the element the widget renders into. Attach it to a `<div>`. */
  containerRef: (element: HTMLDivElement | null) => void;
  /** Current widget token, or null when none has been issued (or it expired). */
  token: string | null;
  /** Resets the widget and clears the token. Call after every attempt: tokens are single-use. */
  reset: () => void;
}

/**
 * Renders the Cloudflare Turnstile widget into whichever element is attached to
 * `containerRef`. The widget is re-rendered each time the element mounts, so forms that
 * switch modes (and unmount the container) keep a working widget.
 */
export function useTurnstile(): UseTurnstileResult {
  const [token, setToken] = useState<string | null>(null);
  const elementRef = useRef<HTMLDivElement | null>(null);
  const widgetIdRef = useRef<string | null>(null);

  const renderWidget = useCallback(() => {
    const element = elementRef.current;
    if (!window.turnstile || !element || widgetIdRef.current) return;
    const siteKey =
      import.meta.env?.VITE_TURNSTILE_SITE_KEY || TURNSTILE_TEST_SITE_KEY;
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
  }, []);

  const containerRef = useCallback(
    (element: HTMLDivElement | null) => {
      elementRef.current = element;
      if (element === null) {
        // The DOM node (and the widget inside it) is gone; render again on the next mount.
        widgetIdRef.current = null;
        return;
      }
      renderWidget();
    },
    [renderWidget],
  );

  useEffect(() => {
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
  }, [renderWidget]);

  const reset = useCallback(() => {
    if (window.turnstile && widgetIdRef.current) {
      try {
        window.turnstile.reset(widgetIdRef.current);
      } catch {}
    }
    setToken(null);
  }, []);

  return { containerRef, token, reset };
}
