#!/usr/bin/env node
/**
 * Focus Outline Lint Guard
 *
 * Enforces WCAG 2.2 SC 2.4.7 (Focus Visible) / Failure F78 by blocking
 * uncompensated `outline-none`, `focus:outline-none`, `focus-visible:outline-none`,
 * and CSS `outline: none` / `outline: 0` declarations in `panel-ui/src/`.
 *
 * An outline suppression is only permitted when accompanied by an explicit
 * replacement focus indicator (e.g. `focus:ring-*`, `focus-visible:ring-*`,
 * `focus:border-*`, `focus-visible:border-*`, `focus:shadow-*`,
 * `focus-visible:bg-*`, or `focus-visible:outline-*` with a visible width/color).
 *
 * Preferred pattern: remove `outline-none` and rely on the global `:focus-visible`
 * rule in `src/index.css` or apply:
 *   `focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--border-focus)]`
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PANEL_UI_ROOT = path.resolve(__dirname, "..");
const SRC_DIR = path.join(PANEL_UI_ROOT, "src");

const TSX_OUTLINE_NONE_REGEX = /\b(?:focus:|focus-visible:)?outline-none\b/g;
const CSS_OUTLINE_NONE_REGEX = /\boutline\s*:\s*(?:none|0(?:px)?)\b/gi;
const TSX_COMPENSATION_REGEX =
  /\b(?:focus|focus-visible|focus-within):(?:ring(?:-[\w[\]().,/#%-]+)?|border(?:-[\w[\]().,/#%-]+)?|shadow(?:-[\w[\]().,/#%-]+)?|bg(?:-[\w[\]().,/#%-]+)?|outline-(?!none\b)[\w[\]().,/#%-]+)/;
const CSS_COMPENSATION_REGEX = /\b(?:box-shadow|border-color)\s*:/i;

function walkFiles(dir) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkFiles(fullPath));
    } else if (
      /\.(ts|tsx|css)$/.test(entry.name) &&
      !/\.(?:test|spec)\.(ts|tsx)$/.test(entry.name)
    ) {
      results.push(fullPath);
    }
  }
  return results;
}

function stripLineComment(line) {
  const trimmed = line.trim();
  if (trimmed.startsWith("//") || trimmed.startsWith("*") || trimmed.startsWith("/*")) {
    return "";
  }
  return line;
}

export function scanFileContent(relPath, content) {
  const normalized = relPath.replace(/\\/g, "/");
  const violations = [];
  const lines = content.split(/\r?\n/);
  const isCss = normalized.endsWith(".css");

  for (let idx = 0; idx < lines.length; idx++) {
    const rawLine = lines[idx];
    const line = stripLineComment(rawLine);
    if (!line) continue;

    if (isCss) {
      CSS_OUTLINE_NONE_REGEX.lastIndex = 0;
      let match;
      while ((match = CSS_OUTLINE_NONE_REGEX.exec(line)) !== null) {
        const blockContext = lines
          .slice(Math.max(0, idx - 4), Math.min(lines.length, idx + 5))
          .join("\n");
        if (!CSS_COMPENSATION_REGEX.test(blockContext)) {
          violations.push({
            file: normalized,
            line: idx + 1,
            rule: "bare-css-outline-none",
            match: match[0],
            message:
              "Do not strip focus outlines with `outline: none` without a visible replacement indicator (WCAG 2.2 SC 2.4.7)",
          });
        }
      }
      continue;
    }

    TSX_OUTLINE_NONE_REGEX.lastIndex = 0;
    let match;
    while ((match = TSX_OUTLINE_NONE_REGEX.exec(line)) !== null) {
      const contextWindow = lines
        .slice(Math.max(0, idx - 3), Math.min(lines.length, idx + 4))
        .join(" ");
      if (!TSX_COMPENSATION_REGEX.test(contextWindow)) {
        violations.push({
          file: normalized,
          line: idx + 1,
          rule: "bare-outline-none",
          match: match[0],
          message:
            "Replace bare outline suppression with `focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--border-focus)]` or add an explicit focus ring/border",
        });
      }
    }

    // Also catch inline style `outline: "none"` / `outline: 'none'` in TSX
    if (/\boutline\s*:\s*["'](?:none|0)["']/i.test(line)) {
      const contextWindow = lines
        .slice(Math.max(0, idx - 3), Math.min(lines.length, idx + 4))
        .join(" ");
      if (!TSX_COMPENSATION_REGEX.test(contextWindow)) {
        violations.push({
          file: normalized,
          line: idx + 1,
          rule: "bare-inline-outline-none",
          match: "outline: none",
          message:
            "Do not suppress focus outlines inline without a visible replacement focus indicator",
        });
      }
    }
  }

  return violations;
}

function main() {
  const files = walkFiles(SRC_DIR).sort();
  const allViolations = [];

  for (const absPath of files) {
    const relPath = path.relative(PANEL_UI_ROOT, absPath).replace(/\\/g, "/");
    const content = fs.readFileSync(absPath, "utf8");
    allViolations.push(...scanFileContent(relPath, content));
  }

  if (allViolations.length > 0) {
    console.error(
      `\nFocus outline lint guard failed with ${allViolations.length} violation(s):\n`,
    );
    for (const v of allViolations) {
      console.error(`  ${v.file}:${v.line} [${v.rule}] "${v.match}" — ${v.message}`);
    }
    console.error("");
    process.exit(1);
  }

  console.log(`Focus outline lint guard passed (${files.length} files scanned, 0 bare outline suppressions).`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
