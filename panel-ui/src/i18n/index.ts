import { useState, useEffect } from "react";
import {
  TRANSLATIONS,
  LANGUAGE_OPTIONS,
  type SupportedLanguage,
  type LanguageOption,
} from "./translations";

const STORAGE_KEY = "xavier_locale";

/** Check if the current locale was auto-detected rather than manually chosen */
export function isLocaleAutoDetected(): boolean {
  if (typeof window === "undefined") return true;
  return localStorage.getItem(STORAGE_KEY) === null;
}

/** Detect the user's preferred language from localStorage or browser preferences */
export function detectLocale(): SupportedLanguage {
  if (typeof window === "undefined") return "en";

  const saved = localStorage.getItem(STORAGE_KEY) as SupportedLanguage | null;
  if (saved && saved in TRANSLATIONS) {
    return saved;
  }

  const browserLangs = navigator.languages || [navigator.language || "en"];
  for (const raw of browserLangs) {
    const code = raw.toLowerCase().split("-")[0] as SupportedLanguage;
    if (code in TRANSLATIONS) {
      return code;
    }
  }

  return "en";
}

let currentLocale: SupportedLanguage = detectLocale();
const listeners = new Set<(lang: SupportedLanguage) => void>();

export function getLocale(): SupportedLanguage {
  return currentLocale;
}

export function setLocale(lang: SupportedLanguage) {
  if (!(lang in TRANSLATIONS)) lang = "en";
  currentLocale = lang;
  if (typeof window !== "undefined") {
    localStorage.setItem(STORAGE_KEY, lang);
    const opt = LANGUAGE_OPTIONS.find((o) => o.code === lang);
    document.documentElement.dir = opt?.dir || "ltr";
    document.documentElement.lang = lang;
  }
  listeners.forEach((cb) => cb(lang));
}

// Initialize direction and lang attribute on document
if (typeof document !== "undefined") {
  const opt = LANGUAGE_OPTIONS.find((o) => o.code === currentLocale);
  document.documentElement.dir = opt?.dir || "ltr";
  document.documentElement.lang = currentLocale;
}

export function t(key: string, params?: Record<string, string | number>): string {
  const dict = TRANSLATIONS[currentLocale] || TRANSLATIONS.en;
  let text = dict[key] || TRANSLATIONS.en[key] || key;
  if (params) {
    for (const [k, v] of Object.entries(params)) {
      text = text.replace(new RegExp(`{${k}}`, "g"), String(v));
    }
  }
  return text;
}

/** React hook for reactivity on language changes across the whole app */
export function useTranslation() {
  const [lang, setLangState] = useState<SupportedLanguage>(currentLocale);
  const [autoDetected, setAutoDetected] = useState<boolean>(isLocaleAutoDetected());

  useEffect(() => {
    const handler = (newLang: SupportedLanguage) => {
      setLangState(newLang);
      setAutoDetected(isLocaleAutoDetected());
    };
    listeners.add(handler);
    return () => {
      listeners.delete(handler);
    };
  }, []);

  return {
    t: (key: string, params?: Record<string, string | number>) => {
      const dict = TRANSLATIONS[lang] || TRANSLATIONS.en;
      let text = dict[key] || TRANSLATIONS.en[key] || key;
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          text = text.replace(new RegExp(`{${k}}`, "g"), String(v));
        }
      }
      return text;
    },
    currentLocale: lang,
    isAutoDetected: autoDetected,
    setLocale,
    languages: LANGUAGE_OPTIONS,
  };
}

/** Internal UI Language Restriction: Strictly English and Spanish only */
export type InternalLanguage = "en" | "es";

export const INTERNAL_LANGUAGES: { code: InternalLanguage; name: string; native: string }[] = [
  { code: "en", name: "English", native: "English" },
  { code: "es", name: "Spanish", native: "Español" },
];

export function getInternalLocale(): InternalLanguage {
  const loc = getLocale();
  return loc === "es" ? "es" : "en";
}

export function useInternalTranslation() {
  const { currentLocale, setLocale } = useTranslation();
  const internalLocale: InternalLanguage = currentLocale === "es" ? "es" : "en";

  const setInternalLocale = (lang: InternalLanguage) => {
    setLocale(lang);
  };

  return {
    t: (key: string, params?: Record<string, string | number>) => {
      const dict = TRANSLATIONS[internalLocale] || TRANSLATIONS.en;
      let text = dict[key] || TRANSLATIONS.en[key] || key;
      if (params) {
        for (const [k, v] of Object.entries(params)) {
          text = text.replace(new RegExp(`{${k}}`, "g"), String(v));
        }
      }
      return text;
    },
    currentLocale: internalLocale,
    setInternalLocale,
    languages: INTERNAL_LANGUAGES,
  };
}

export { LANGUAGE_OPTIONS, type SupportedLanguage, type LanguageOption };
