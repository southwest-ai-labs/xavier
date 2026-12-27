#!/usr/bin/env node
/**
 * Button Accessibility Lint Guard
 *
 * Enforces that every native `<button>` in `panel-ui/src/` has an accessible
 * name via `aria-label`, `aria-labelledby`, spread props, or visible text
 * (WCAG 2.2 SC 4.1.2 / SC 1.1.1). For icon-only buttons, use
 * `<IconButton aria-label="...">` from `src/components/ui/IconButton.tsx`.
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
    if (ts.isJsxAttribute(prop) && prop.name.getText() === name) return prop;
  }
  return null;
}

function hasNonEmptyAriaLabelAttribute(attributes) {
  for (const prop of attributes.properties) {
    // Wrapper primitives (e.g. Switch, IconButton) forward `{...props}` typed with required aria-label.
    if (ts.isJsxSpreadAttribute(prop)) return true;
  }
  for (const attrName of ["aria-label", "aria-labelledby"]) {
    const attr = getJsxAttribute(attributes, attrName);
    if (!attr?.initializer) continue;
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
      return true;
    }
  }
  return false;
}

function isIconLikeExpression(expr) {
  if (ts.isIdentifier(expr)) return /icon$/i.test(expr.text);
  if (ts.isPropertyAccessExpression(expr)) return /icon$/i.test(expr.name.text);
  return false;
}

function expressionHasVisibleText(expr) {
  if (!expr) return false;
  if (ts.isParenthesizedExpression(expr)) return expressionHasVisibleText(expr.expression);
  if (ts.isStringLiteral(expr) || ts.isNoSubstitutionTemplateLiteral(expr)) {
    return expr.text.trim().length > 0;
  }
  if (ts.isTemplateExpression(expr) || ts.isNumericLiteral(expr)) return true;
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
    return expressionHasVisibleText(expr.whenTrue) || expressionHasVisibleText(expr.whenFalse);
  }
  if (ts.isBinaryExpression(expr)) {
    const op = expr.operatorToken.kind;
    if (
      op === ts.SyntaxKind.AmpersandAmpersandToken ||
      op === ts.SyntaxKind.BarBarToken ||
      op === ts.SyntaxKind.QuestionQuestionToken
    ) {
      return expressionHasVisibleText(expr.right);
    }
    return true;
  }
  return !isIconLikeExpression(expr);
}

function jsxChildrenHaveVisibleText(children) {
  return children.some((child) => jsxNodeHasVisibleText(child));
}

function jsxNodeHasVisibleText(node) {
  if (ts.isJsxText(node)) return node.text.trim().length > 0;
  if (ts.isJsxExpression(node)) return expressionHasVisibleText(node.expression);
  if (ts.isJsxFragment(node)) return jsxChildrenHaveVisibleText(node.children);
  if (ts.isJsxSelfClosingElement(node)) {
    if (node.tagName.getText() !== "img") return false;
    const alt = getJsxAttribute(node.attributes, "alt");
    if (!alt?.initializer) return false;
    return ts.isStringLiteral(alt.initializer) ? alt.initializer.text.trim().length > 0 : true;
  }
  if (ts.isJsxElement(node)) {
    if (node.openingElement.tagName.getText() === "svg") return false;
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

  function report(pos, message) {
    const { line } = sourceFile.getLineAndCharacterOfPosition(pos);
    violations.push({ file: normalized, line: line + 1, rule: "unlabeled-button", message });
  }

  function visit(node) {
    if (ts.isJsxElement(node) && node.openingElement.tagName.getText(sourceFile) === "button") {
      if (
        !hasNonEmptyAriaLabelAttribute(node.openingElement.attributes) &&
        !jsxChildrenHaveVisibleText(node.children)
      ) {
        report(
          node.openingElement.getStart(sourceFile),
          'Unlabeled <button> without aria-label, aria-labelledby, or visible text. Use <IconButton aria-label="..."> or add an accessible name.',
        );
      }
    } else if (
      ts.isJsxSelfClosingElement(node) &&
      node.tagName.getText(sourceFile) === "button" &&
      !hasNonEmptyAriaLabelAttribute(node.attributes)
    ) {
      report(
        node.getStart(sourceFile),
        'Unlabeled self-closing <button /> without aria-label or aria-labelledby. Use <IconButton aria-label="..."> or add an accessible name.',
      );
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
    allViolations.push(...scanFileContent(relPath, fs.readFileSync(absPath, "utf8")));
  }
  if (allViolations.length > 0) {
    console.error(`\nButton accessibility lint guard failed with ${allViolations.length} violation(s):\n`);
    for (const v of allViolations) {
      console.error(`  ${v.file}:${v.line} [${v.rule}] — ${v.message}`);
    }
    console.error("");
    process.exit(1);
  }
  console.log(`Button accessibility lint guard passed (${files.length} files scanned, 0 violations).`);
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  main();
}
