#!/usr/bin/env node
/**
 * Theme Token & Contrast Lint Guard
 *
 * Enforces:
 *  1. WCAG 2.2 AA contrast ratios (>= 4.5:1 text, >= 3.0:1 control/focus borders)
 *     across `studio-dark`, `studio-bone`, and `cyberpunk`, with zero drift between
 *     `src/index.css` and `src/lib/theme/tokens.ts`.
 *  2. Zero low-opacity text utilities (`text-white/20`–`text-white/45` and
 *     `text-foreground/20`–`text-foreground/50` / `text-[var(--foreground)]/20`–`/50`)
 *     in migrated and new files in `panel-ui/src/`.
 *  3. Migrated UI surfaces use semantic CSS variables instead of hardcoded `#39ff14`
 *     neon-green values or hardcoded dark backgrounds.
 *
 * Allowed exceptions:
 *  - `src/lib/theme/tokens.ts` (canonical theme token definitions)
 *  - `.cyberpunk` CSS rule blocks inside `src/index.css`
 *  - Explicit baseline list of unmigrated secondary feature components below
 *    (remove entries as components are migrated in follow-up sweeps).
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PANEL_UI_ROOT = path.resolve(__dirname, "..");
const SRC_DIR = path.join(PANEL_UI_ROOT, "src");

const ALLOWED_FILES = new Set(["src/lib/theme/tokens.ts"]);

/**
 * Unmigrated secondary feature components tracked as a baseline ignore list
 * for legacy raw-neon-green / hardcoded-dark-bg rules only.
 * Do NOT add newly migrated core components here; remove entries as files are
 * migrated to semantic CSS variables.
 */
const BASELINE_IGNORE_FILES = new Set([
  "src/App.tsx",
  "src/auth/BackupCodesPage.tsx",
  "src/auth/MasterKeyPage.tsx",
  "src/auth/RecoveryPage.tsx",
  "src/auth/RegisterPage.tsx",
  "src/auth/TwoFactorSetup.tsx",
  "src/components/AgentsView.tsx",
  "src/components/ApiKeyInput.tsx",
  "src/components/BookmarkItem.tsx",
  "src/components/BookmarksView.tsx",
  "src/components/Brain2/Brain2VramDashboard.tsx",
  "src/components/CliAgentList.tsx",
  "src/components/CloudRelayConfig.tsx",
  "src/components/CloudSyncCard.tsx",
  "src/components/ColabAuthButton.tsx",
  "src/components/ConfigModal.tsx",
  "src/components/DataCommonsConfigUI.tsx",
  "src/components/DataNodeDashboard.tsx",
  "src/components/DraggableWidget.tsx",
  "src/components/ErrorBoundary.tsx",
  "src/components/FounderNodeStatusCard.tsx",
  "src/components/GraphCanvas.tsx",
  "src/components/GraphView.tsx",
  "src/components/HeadlessToggle.tsx",
  "src/components/LeaseCard.tsx",
  "src/components/MemoryBrowser.tsx",
  "src/components/MemoryDetailModal.tsx",
  "src/components/Mesh/CreateNetworkWizard.tsx",
  "src/components/Mesh/DaoGovernancePanel.tsx",
  "src/components/Mesh/FamilyHealthRecords.tsx",
  "src/components/Mesh/MeshChatView.tsx",
  "src/components/Mesh/MeshHubView.tsx",
  "src/components/Mesh/MeshTopologyGraph.tsx",
  "src/components/Mesh/VoiceCallModal.tsx",
  "src/components/MeshConfig.tsx",
  "src/components/MessagingConfigModal.tsx",
  "src/components/OfflineModelManager.tsx",
  "src/components/OllamaModelManager.tsx",
  "src/components/OpenUi/Accordion.tsx",
  "src/components/OpenUi/Card.tsx",
  "src/components/OpenUi/ListBlock.tsx",
  "src/components/OpenUi/RenderSurface.tsx",
  "src/components/OpenUi/SectionBlock.tsx",
  "src/components/OpenUi/SpecialCards.tsx",
  "src/components/OpenUi/TextCallout.tsx",
  "src/components/OperationModeBadge.tsx",
  "src/components/ProviderSelector.tsx",
  "src/components/PureRag/PureRagDetailCard.tsx",
  "src/components/PureRag/PureRagResultsList.tsx",
  "src/components/PureRag/PureRagTopSearchBar.tsx",
  "src/components/PureRag/PureRagView.tsx",
  "src/components/QuotaTable.tsx",
  "src/components/ResponsiveDrawer.tsx",
  "src/components/SeedPhraseDisplay.tsx",
  "src/components/SystemAlertBanner.tsx",
  "src/components/Telecom/AgentResponderSelect.tsx",
  "src/components/Telecom/ClearanceBadge.tsx",
  "src/components/Telecom/DirectChatView.tsx",
  "src/components/Telecom/FileSandboxModal.tsx",
  "src/components/Telecom/PeerDiscoveryCard.tsx",
  "src/components/Telecom/ShareContextModal.tsx",
  "src/components/Telecom/TelecomAuditTrailView.tsx",
  "src/components/Telecom/TelecomHubView.tsx",
  "src/components/Telecom/VoiceNotePlayer.tsx",
  "src/components/ThemeToggle.tsx",
  "src/components/UsageMetricsPanel.tsx",
  "src/components/WalletView.tsx",
  "src/components/WorkspaceSelector.tsx",
  "src/components/XavierLandingView.tsx",
  "src/components/modals/FeedbackModal.tsx",
  "src/components/modals/NodeConnectionModal.tsx",
  "src/components/modals/ShortcutsModal.tsx",
  "src/components/ui/ErrorToast.tsx",
  "src/components/ui/SegmentedControl.tsx",
  "src/components/ui/ThemedButton.tsx",
  "src/features/training-studio/TrainingStudioView.tsx",
  "src/pages/Overview.tsx",
  "src/pages/Settings/LeaseHistoryPage.tsx",
  "src/pages/Settings/LeasesPage.tsx",
  "src/pages/Settings/Providers.tsx",
  "src/pages/Settings/Security.tsx",
]);

/**
 * Migrated components with legacy low-opacity text utilities deferred to the
 * Part 2 component sweep PR (still checked for raw-neon-green & hardcoded-dark-bg).
 */
const LOW_OPACITY_BASELINE_IGNORE_FILES = new Set([
  "src/pages/Settings/Appearance.tsx",
]);

const LOW_OPACITY_TSX_RULES = [
  {
    name: "low-opacity-text-white",
    regex: /\btext-white\/(?:20|25|30|35|40|45)\b/g,
    message:
      "Use text-foreground-muted instead of low-opacity text-white/20-45 (fails WCAG 2.2 AA 4.5:1 contrast)",
  },
  {
    name: "low-opacity-text-foreground",
    regex:
      /\btext-(?:foreground|\[var\(--foreground(?:,[^)\]]+)?\)\])\/(?:20|25|30|35|40|45|50)\b/g,
    message:
      "Use text-foreground-muted instead of low-opacity text-foreground/20-50 (fails WCAG 2.2 AA 4.5:1 contrast)",
  },
];

const TSX_RULES = [
  {
    name: "raw-neon-green",
    regex: /#39ff14\b/gi,
    message: "Use var(--accent) / semantic theme tokens instead of raw #39ff14",
  },
  {
    name: "hardcoded-dark-bg",
    regex:
      /\bbg-\[#(?:[01][0-9a-f][0-2][0-9a-f][0-2][0-9a-f]|000000|000)\](?:\/\d+)?|\bbg-black(?:\/\d+)?(?![\w-])/gi,
    message:
      "Use semantic surface tokens (bg-[var(--background)], bg-[var(--surface)], bg-[var(--surface-card)]) instead of hardcoded dark backgrounds",
  },
];

const CSS_RULES = [
  {
    name: "raw-neon-green",
    regex: /#39ff14\b/gi,
    message: "Raw #39ff14 is only permitted inside .cyberpunk rules in src/index.css",
  },
  {
    name: "hardcoded-dark-hex",
    regex: /#(?:050505|0a0a0a|1a1a1a)\b/gi,
    message:
      "Hardcoded dark hex backgrounds are only permitted inside .cyberpunk rules in src/index.css",
  },
];

const REQUIRED_THEMES = ["studio-dark", "studio-bone", "cyberpunk"];
const REQUIRED_TOKENS = [
  "--background",
  "--foreground",
  "--foreground-muted",
  "--surface",
  "--surface-card",
  "--surface-hover",
  "--surface-active",
  "--border-subtle",
  "--border-control",
  "--border-focus",
  "--accent",
  "--accent-foreground",
  "--accent-text",
];

const SURFACE_TOKENS = ["--background", "--surface", "--surface-card"];
const TEXT_TOKENS = ["--foreground", "--foreground-muted", "--accent-text"];
const CONTROL_BORDER_TOKENS = ["--border-control", "--border-focus"];

/**
 * Parses a hex (`#rgb` / `#rrggbb`) or `rgb()`/`rgba()` color string into `{ r, g, b, a }`.
 */
export function parseColor(value) {
  const trimmed = value.trim().toLowerCase();
  const hexMatch = /^#([0-9a-f]{3}|[0-9a-f]{6})$/.exec(trimmed);
  if (hexMatch) {
    let hex = hexMatch[1];
    if (hex.length === 3) {
      hex = hex
        .split("")
        .map((c) => c + c)
        .join("");
    }
    return {
      r: Number.parseInt(hex.slice(0, 2), 16),
      g: Number.parseInt(hex.slice(2, 4), 16),
      b: Number.parseInt(hex.slice(4, 6), 16),
      a: 1,
    };
  }

  const rgbaMatch =
    /^rgba?\(\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)\s*,\s*(\d+(?:\.\d+)?)(?:\s*,\s*(\d+(?:\.\d+)?))?\s*\)$/.exec(
      trimmed,
    );
  if (rgbaMatch) {
    return {
      r: Number.parseFloat(rgbaMatch[1]),
      g: Number.parseFloat(rgbaMatch[2]),
      b: Number.parseFloat(rgbaMatch[3]),
      a: rgbaMatch[4] !== undefined ? Number.parseFloat(rgbaMatch[4]) : 1,
    };
  }

  throw new Error(`Unsupported color format: "${value}"`);
}

function compositeOver(fg, bg) {
  const alpha = fg.a;
  return {
    r: fg.r * alpha + bg.r * (1 - alpha),
    g: fg.g * alpha + bg.g * (1 - alpha),
    b: fg.b * alpha + bg.b * (1 - alpha),
    a: 1,
  };
}

function linearizeChannel(channel8Bit) {
  const srgb = channel8Bit / 255;
  return srgb <= 0.04045 ? srgb / 12.92 : ((srgb + 0.055) / 1.055) ** 2.4;
}

export function relativeLuminance(rgb) {
  const r = linearizeChannel(rgb.r);
  const g = linearizeChannel(rgb.g);
  const b = linearizeChannel(rgb.b);
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}

export function contrastRatio(foregroundStr, backgroundStr) {
  const bg = parseColor(backgroundStr);
  const rawFg = parseColor(foregroundStr);
  const fg = rawFg.a < 1 ? compositeOver(rawFg, bg) : rawFg;
  const l1 = relativeLuminance(fg);
  const l2 = relativeLuminance(bg);
  const lighter = Math.max(l1, l2);
  const darker = Math.min(l1, l2);
  return (lighter + 0.05) / (darker + 0.05);
}

function normalizeColorValue(val) {
  return val.trim().toLowerCase().replace(/\s+/g, " ");
}

function extractCssVars(blockBody) {
  const vars = {};
  const varRe = /(--[a-z0-9-]+)\s*:\s*([^;]+);/gi;
  let match;
  while ((match = varRe.exec(blockBody)) !== null) {
    vars[match[1].toLowerCase()] = match[2].trim();
  }
  return vars;
}

/**
 * Extracts CSS custom properties for `studio-dark`, `studio-bone`, and `cyberpunk` from `src/index.css`.
 */
export function parseIndexCssTokens(cssContent) {
  const themes = {
    "studio-dark": {},
    "studio-bone": {},
    cyberpunk: {},
  };

  // Match top-level rule blocks (selector { body }) without nested braces
  const ruleRe = /([^{}@]+)\{([^{}]+)\}/g;
  let match;
  while ((match = ruleRe.exec(cssContent)) !== null) {
    const selector = match[1].trim();
    const body = match[2];
    const vars = extractCssVars(body);
    if (Object.keys(vars).length === 0) continue;

    if (/\.studio-dark\b/.test(selector)) {
      Object.assign(themes["studio-dark"], vars);
    } else if (/\.studio-bone\b/.test(selector) && !/::-webkit-scrollbar/.test(selector)) {
      Object.assign(themes["studio-bone"], vars);
    } else if (/^\.cyberpunk\s*$/.test(selector)) {
      Object.assign(themes.cyberpunk, vars);
    }
  }

  return themes;
}

/**
 * Extracts `THEME_TOKENS` color definitions from `src/lib/theme/tokens.ts` and converts keys to `--kebab-case`.
 */
export function parseTsTokens(tsContent) {
  const themes = {
    "studio-dark": {},
    "studio-bone": {},
    cyberpunk: {},
  };

  const tokensBlockMatch = /THEME_TOKENS\s*:\s*Record<[^>]+>\s*=\s*\{([\s\S]*?)\n\};/.exec(
    tsContent,
  );
  if (!tokensBlockMatch) {
    return themes;
  }

  const block = tokensBlockMatch[1];
  const themeBlockRe = /(?:"(studio-dark|studio-bone|cyberpunk)"|(cyberpunk))\s*:\s*\{([^}]*)\}/g;
  let match;
  while ((match = themeBlockRe.exec(block)) !== null) {
    const themeName = match[1] || match[2];
    const body = match[3];
    const propRe = /([a-zA-Z0-9_]+)\s*:\s*"([^"]+)"/g;
    let propMatch;
    while ((propMatch = propRe.exec(body)) !== null) {
      const cssVar = `--${propMatch[1].replace(/([A-Z])/g, "-$1").toLowerCase()}`;
      themes[themeName][cssVar] = propMatch[2].trim();
    }
  }

  return themes;
}

/**
 * Validates that `src/index.css` and `src/lib/theme/tokens.ts` define identical values
 * and that every semantic token pair meets WCAG 2.2 AA contrast thresholds.
 */
export function validateThemeTokens(cssContent, tsContent) {
  const violations = [];
  const cssThemes = parseIndexCssTokens(cssContent);
  const tsThemes = parseTsTokens(tsContent);

  for (const theme of REQUIRED_THEMES) {
    const cssVars = cssThemes[theme] || {};
    const tsVars = tsThemes[theme] || {};

    for (const token of REQUIRED_TOKENS) {
      const cssVal = cssVars[token];
      const tsVal = tsVars[token];

      if (!cssVal) {
        violations.push({
          file: "src/index.css",
          line: 1,
          rule: "missing-theme-token",
          match: `${theme}:${token}`,
          message: `Missing CSS custom property ${token} in theme "${theme}"`,
        });
      }
      if (!tsVal) {
        violations.push({
          file: "src/lib/theme/tokens.ts",
          line: 1,
          rule: "missing-theme-token",
          match: `${theme}:${token}`,
          message: `Missing TypeScript token ${token} in THEME_TOKENS["${theme}"]`,
        });
      }
      if (cssVal && tsVal && normalizeColorValue(cssVal) !== normalizeColorValue(tsVal)) {
        violations.push({
          file: "src/lib/theme/tokens.ts",
          line: 1,
          rule: "theme-token-drift",
          match: `${theme}:${token}`,
          message: `Token drift for ${theme} ${token}: index.css has "${cssVal}" but tokens.ts has "${tsVal}"`,
        });
      }
    }

    // Contrast checks for text tokens against all surfaces (>= 4.5:1)
    for (const textToken of TEXT_TOKENS) {
      const fg = cssVars[textToken];
      if (!fg) continue;
      for (const surfaceToken of SURFACE_TOKENS) {
        const bg = cssVars[surfaceToken];
        if (!bg) continue;
        const ratio = contrastRatio(fg, bg);
        if (ratio < 4.5) {
          violations.push({
            file: "src/index.css",
            line: 1,
            rule: "wcag-text-contrast",
            match: `${theme}:${textToken} on ${surfaceToken}`,
            message: `Contrast ratio ${ratio.toFixed(2)}:1 is below WCAG 2.2 AA minimum 4.5:1 (${fg} on ${bg})`,
          });
        }
      }
    }

    // Accent foreground on accent background (>= 4.5:1)
    if (cssVars["--accent-foreground"] && cssVars["--accent"]) {
      const ratio = contrastRatio(cssVars["--accent-foreground"], cssVars["--accent"]);
      if (ratio < 4.5) {
        violations.push({
          file: "src/index.css",
          line: 1,
          rule: "wcag-text-contrast",
          match: `${theme}:--accent-foreground on --accent`,
          message: `Contrast ratio ${ratio.toFixed(2)}:1 is below WCAG 2.2 AA minimum 4.5:1 (${cssVars["--accent-foreground"]} on ${cssVars["--accent"]})`,
        });
      }
    }

    // Control & focus borders against all surfaces (>= 3.0:1)
    for (const borderToken of CONTROL_BORDER_TOKENS) {
      const borderCol = cssVars[borderToken];
      if (!borderCol) continue;
      for (const surfaceToken of SURFACE_TOKENS) {
        const bg = cssVars[surfaceToken];
        if (!bg) continue;
        const ratio = contrastRatio(borderCol, bg);
        if (ratio < 3.0) {
          violations.push({
            file: "src/index.css",
            line: 1,
            rule: "wcag-nontext-contrast",
            match: `${theme}:${borderToken} on ${surfaceToken}`,
            message: `Contrast ratio ${ratio.toFixed(2)}:1 is below WCAG 2.2 AA SC 1.4.11 minimum 3.0:1 (${borderCol} on ${bg})`,
          });
        }
      }
    }
  }

  return violations;
}

function walkFiles(dir) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkFiles(fullPath));
    } else if (/\.(ts|tsx|css)$/.test(entry.name)) {
      results.push(fullPath);
    }
  }
  return results;
}

export function scanFileContent(relPath, content) {
  const normalized = relPath.replace(/\\/g, "/");
  if (ALLOWED_FILES.has(normalized)) {
    return [];
  }

  const isBaselineIgnored = BASELINE_IGNORE_FILES.has(normalized);
  if (isBaselineIgnored) {
    return [];
  }

  const violations = [];
  const lines = content.split(/\r?\n/);
  const isCss = normalized.endsWith(".css");
  const isIndexCss = normalized === "src/index.css";

  const rules = isCss
    ? CSS_RULES
    : LOW_OPACITY_BASELINE_IGNORE_FILES.has(normalized)
      ? TSX_RULES
      : [...LOW_OPACITY_TSX_RULES, ...TSX_RULES];

  if (rules.length === 0) {
    return [];
  }

  // Track .cyberpunk { ... } brace depth in src/index.css
  let inCyberpunkBlock = false;
  let cyberpunkDepth = 0;

  for (let idx = 0; idx < lines.length; idx++) {
    const line = lines[idx];

    if (isIndexCss) {
      if (!inCyberpunkBlock && /^\s*\.cyberpunk\b/.test(line)) {
        inCyberpunkBlock = true;
        cyberpunkDepth = 0;
      }
      if (inCyberpunkBlock) {
        const opens = (line.match(/\{/g) || []).length;
        const closes = (line.match(/\}/g) || []).length;
        cyberpunkDepth += opens - closes;
        if (cyberpunkDepth <= 0 && closes > 0) {
          inCyberpunkBlock = false;
          cyberpunkDepth = 0;
        }
        continue;
      }
    }

    for (const rule of rules) {
      rule.regex.lastIndex = 0;
      let match;
      while ((match = rule.regex.exec(line)) !== null) {
        violations.push({
          file: normalized,
          line: idx + 1,
          rule: rule.name,
          match: match[0],
          message: rule.message,
        });
      }
    }
  }

  return violations;
}

function main() {
  const files = walkFiles(SRC_DIR).sort();
  const allViolations = [];

  // 1. Validate CSS <-> TS token parity and WCAG 2.2 AA contrast ratios
  const indexCssPath = path.join(SRC_DIR, "index.css");
  const tokensTsPath = path.join(SRC_DIR, "lib/theme/tokens.ts");
  const cssContent = fs.readFileSync(indexCssPath, "utf8");
  const tsContent = fs.readFileSync(tokensTsPath, "utf8");
  allViolations.push(...validateThemeTokens(cssContent, tsContent));

  // 2. Scan all source files for opacity and theme token violations
  for (const absPath of files) {
    const relPath = path.relative(PANEL_UI_ROOT, absPath).replace(/\\/g, "/");
    const content = fs.readFileSync(absPath, "utf8");
    allViolations.push(...scanFileContent(relPath, content));
  }

  if (allViolations.length > 0) {
    console.error(
      `\nTheme token lint guard failed with ${allViolations.length} violation(s):\n`,
    );
    for (const v of allViolations) {
      console.error(`  ${v.file}:${v.line} [${v.rule}] "${v.match}" — ${v.message}`);
    }
    console.error("");
    process.exit(1);
  }

  console.log(
    `Theme token & WCAG 2.2 AA contrast guard passed (${files.length} files scanned, ${REQUIRED_THEMES.length} themes verified, ${BASELINE_IGNORE_FILES.size} legacy baseline files ignored).`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
