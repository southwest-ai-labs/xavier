import type { ResolvedTheme } from "./types";

export interface ThemeColors {
  background: string;
  surface: string;
  surfaceCard: string;
  surfaceHover: string;
  surfaceActive: string;
  foreground: string;
  foregroundMuted: string;
  borderSubtle: string;
  borderControl: string;
  borderFocus: string;
  accent: string;
  accentForeground: string;
  accentText: string;
}

export const THEME_TOKENS: Record<ResolvedTheme, ThemeColors> = {
  "studio-dark": {
    background: "#111215",
    surface: "#191a1e",
    surfaceCard: "#212328",
    surfaceHover: "rgba(255, 255, 255, 0.05)",
    surfaceActive: "rgba(255, 255, 255, 0.09)",
    foreground: "#e5e7eb",
    foregroundMuted: "#9499a6",
    borderSubtle: "rgba(255, 255, 255, 0.08)",
    borderControl: "#6f7480",
    borderFocus: "#3b82f6",
    accent: "#2563eb",
    accentForeground: "#ffffff",
    accentText: "#60a5fa",
  },
  "studio-bone": {
    background: "#f7f6f2",
    surface: "#ebe8e1",
    surfaceCard: "#ffffff",
    surfaceHover: "rgba(0, 0, 0, 0.03)",
    surfaceActive: "rgba(0, 0, 0, 0.06)",
    foreground: "#1c1c1f",
    foregroundMuted: "#5c5a55",
    borderSubtle: "rgba(0, 0, 0, 0.08)",
    borderControl: "#6b6862",
    borderFocus: "#2563eb",
    accent: "#1d4ed8",
    accentForeground: "#ffffff",
    accentText: "#1d4ed8",
  },
  cyberpunk: {
    background: "#050505",
    surface: "#0a0a0a",
    surfaceCard: "#141414",
    surfaceHover: "rgba(57, 255, 20, 0.08)",
    surfaceActive: "rgba(57, 255, 20, 0.15)",
    foreground: "#ffffff",
    foregroundMuted: "#949494",
    borderSubtle: "rgba(57, 255, 20, 0.2)",
    borderControl: "rgba(57, 255, 20, 0.48)",
    borderFocus: "#39ff14",
    accent: "#39ff14",
    accentForeground: "#000000",
    accentText: "#39ff14",
  },
};

export const DEFAULT_THEME: ResolvedTheme = "studio-dark";
