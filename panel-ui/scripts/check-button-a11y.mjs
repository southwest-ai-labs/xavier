#!/usr/bin/env node
/**
 * Button Accessibility Lint Guard
 *
 * Enforces that every native `<button>` element in `panel-ui/src/` has an
 * accessible name via `aria-label`, `aria-labelledby`, or visible text content
 * (preventing unlabeled icon-only or decorative-only buttons, WCAG 2.2 SC 4.1.2
 * and SC 1.1.1).
 *
 * For icon-only buttons, use `<IconButton label="...">` from
 * `src/components/ui/IconButton.tsx`.
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import ts from "typescript";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const PANEL_UI_ROOT = path.resolve(__dirname, "..");
const SRC_DIR = path.join(PANEL_UI_ROOT, "src");

function walkFiles(dir) {
  const results = [];
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    const fullPath = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      results.push(...walkFiles(fullPath));
    } else if (/\.tsx$/.test(entry.name) && !/\.(test|spec)\.tsx$/.test(entry.name)) {
      results.push(fullPath);
    }
  }
  return results;
}

function getJsxAttribute(attributes, name) {
  for (const prop of attributes.properties) {
    if (ts.isJsxAttribute(prop) && prop.name.getText() === name) {
      return prop;
    }
  }
  return null;
}

function hasNonEmptyAriaLabelAttribute(attributes) {
  for (const attrName of ["aria-label", "aria-labelledby"]) {
    const attr = getJsxAttribute(attributes, attrName);
    if (!attr || !attr.initializer) continue;
    if (ts.isStringLiteral(attr.initializer)) {
      if (attr.initializer.text.trim().length > 0) return true;
      continue;
    }
    if (ts.isJsxExpression(attr.initializer) && attr.initializer.expression) {
      const expr = attr.initializer.expression;
      if (ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) {
        if (expr.text.trim().length > 0) return true;
        continue;
      }
      // Dynamic expression (e.g. `label`, `isCompact ? item.label : undefined`)
      return true;
    }
  }
  return false;
}

function isIconLikeExpression(expr) {
  if (ts.isIdentifier(expr)) {
    return /icon$/i.test(expr.text);
  }
  if (ts.isPropertyAccessExpression(expr)) {
    return /icon$/i.test(expr.name.text);
  }
  return false;
}

function expressionHasVisibleText(expr) {
  if (!expr) return false;

  if (ts.isParenthesizedExpression(expr)) {
    return expressionHasVisibleText(expr.expression);
  }

  if (ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) {
    return expr.text.trim().length > 0;
  }

  if (ts.isTemplateExpression(expr)) {
    return true;
  }

  if (ts.isNumericLiteral(expr)) {
    return true;
  }

  if (
    expr.kind === ts.SyntaxKind.NullKeyword ||
    expr.kind === ts.SyntaxKind.UndefinedKeyword ||
    expr.kind === ts.SyntaxKind.TrueKeyword ||
    expr.kind === ts.SyntaxKind.FalseKeyword
  ) {
    return false;
  }

  if (ts.isJsxElement(expr) || ts.isJsxSelfClosingElement(expr) || ts.isJsxFragment(expr)) {
    return jsxNodeHasVisibleText(expr);
  }

  if (ts.isConditionalExpression(expr)) {
    return (
      expressionHasVisibleText(expr.whenTrue) ||
      expressionHasVisibleText(expr.whenFalse)
    );
  }

  if (ts.isBinaryExpression(expr)) {
    if (
      expr.operatorToken.kind === ts.SyntaxKind.AmpersandAmpersandToken ||
      expr.operatorToken.kind === ts.SyntaxKind.BarBarToken ||
      expr.operatorToken.kind === ts.SyntaxKind.QuestionQuestionToken
    ) {
      return expressionHasVisibleText(expr.right);
    }
    return true;
  }

  if (isIconLikeExpression(expr)) {
    return false;
  }

  // Identifiers, property accesses, call expressions (e.g. `{label}`, `{children}`, `{t("ok")}`)
  return true;
}

function jsxChildrenHaveVisibleText(children) {
  for (const child of children) {
    if (jsxNodeHasVisibleText(child)) {
      return true;
    }
  }
  return false;
}

function jsxNodeHasVisibleText(node) {
  if (ts.isJsxText(node)) {
    return node.text.trim().length > 0;
  }

  if (ts.isJsxExpression(node)) {
    return expressionHasVisibleText(node.expression);
  }

  if (ts.isJsxFragment(node)) {
    return jsxChildrenHaveVisibleText(node.children);
  }

  if (ts.isJsxSelfClosingElement(node)) {
    const tag = node.tagName.getText();
    if (tag === "img") {
      const alt = getJsxAttribute(node.attributes, "alt");
      if (alt?.initializer) {
        if (ts.isStringLiteral(alt.initializer)) {
          return alt.initializer.text.trim().length > 0;
        }
        return true;
      }
      return false;
    }
    // Self-closing icon/svg/decorative element (e.g. <Trash2 />, <div />, <svg />)
    return false;
  }

  if (ts.isJsxElement(node)) {
    const tag = node.openingElement.tagName.getText();
    if (tag === "svg") {
      return false;
    }
    const ariaHidden = getJsxAttribute(node.openingElement.attributes, "aria-hidden");
    if (
      ariaHidden &&
      (!ariaHidden.initializer ||
        (ts.isStringLiteral(ariaHidden.initializer) && ariaHidden.initializer.text === "true") ||
        (ts.isJsxExpression(ariaHidden.initializer) &&
          ariaHidden.initializer.expression?.kind === ts.SyntaxKind.TrueKeyword))
    ) {
      return false;
    }
    return jsxChildrenHaveVisibleText(node.children);
  }

  return false;
}

export function scanFileContent(relPath, content) {
  const normalized = relPath.replace(/\\/g, "/");
  const sourceFile = ts.createSourceFile(
    normalized,
    content,
    ts.ScriptTarget.Latest,
    true,
    ts.ScriptKind.TSX,
  );

  const violations = [];

  function visit(node) {
    if (ts.isJsxElement(node)) {
      const tagName = node.openingElement.tagName.getText(sourceFile);
      if (tagName === "button") {
        const attrs = node.openingElement.attributes;
        if (
          !hasNonEmptyAriaLabelAttribute(attrs) &&
          !jsxChildrenHaveVisibleText(node.children)
        ) {
          const { line } = sourceFile.getLineAndCharacterOfPosition(
            node.openingElement.getStart(sourceFile),
          );
          violations.push({
            file: normalized,
            line: line + 1,
            rule: "unlabeled-button",
            message:
              'Unlabeled <button> without aria-label, aria-labelledby, or visible text. Use <IconButton label="..."> or add an accessible name.',
          });
        }
      }
    } else if (ts.isJsxSelfClosingElement(node)) {
      const tagName = node.tagName.getText(sourceFile);
      if (tagName === "button") {
        if (!hasNonEmptyAriaLabelAttribute(node.attributes)) {
          const { line } = sourceFile.getLineAndCharacterOfPosition(
            node.getStart(sourceFile),
          );
          violations.push({
            file: normalized,
            line: line + 1,
            rule: "unlabeled-button",
            message:
              'Unlabeled self-closing <button /> without aria-label or aria-labelledby. Use <IconButton label="..."> or add an accessible name.',
          });
        }
      }
    }

    ts.forEachChild(node, visit);
  }

  visit(sourceFile);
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
      `\nButton accessibility lint guard failed with ${allViolations.length} violation(s):\n`,
    );
    for (const v of allViolations) {
      console.error(`  ${v.file}:${v.line} [${v.rule}] — ${v.message}`);
    }
    console.error("");
    process.exit(1);
  }

  console.log(
    `Button accessibility lint guard passed (${files.length} files scanned, 0 violations).`,
  );
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
