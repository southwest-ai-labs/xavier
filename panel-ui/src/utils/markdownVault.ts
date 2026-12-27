import type { BulkImportItem } from "../types";

const RESERVED_KEYS = new Set([
  "id",
  "workspace_id",
  "created_at",
  "updated_at",
  "revision",
]);

function unquoteYamlValue(raw: string): string {
  const trimmed = raw.trim();
  if (
    (trimmed.startsWith('"') && trimmed.endsWith('"')) ||
    (trimmed.startsWith("'") && trimmed.endsWith("'"))
  ) {
    return trimmed.slice(1, -1).replace(/\\"/g, '"').replace(/\\n/g, "\n");
  }
  return trimmed;
}

function parseSimpleYaml(block: string): Record<string, unknown> {
  const result: Record<string, unknown> = {};
  const lines = block.split(/\r?\n/);
  let currentListKey: string | null = null;
  let currentList: string[] = [];

  const flushList = () => {
    if (currentListKey) {
      result[currentListKey] = currentList;
      currentListKey = null;
      currentList = [];
    }
  };

  for (const rawLine of lines) {
    const line = rawLine.trimEnd();
    if (!line.trim() || line.trim().startsWith("#")) {
      continue;
    }

    const listMatch = line.match(/^\s*-\s+(.*)$/);
    if (listMatch && currentListKey) {
      currentList.push(unquoteYamlValue(listMatch[1]));
      continue;
    }

    flushList();

    const kvMatch = line.match(/^([A-Za-z0-9_.-]+)\s*:\s*(.*)$/);
    if (!kvMatch) {
      continue;
    }
    const key = kvMatch[1];
    const valueRaw = kvMatch[2].trim();

    if (valueRaw === "") {
      currentListKey = key;
      currentList = [];
      continue;
    }

    if (valueRaw.startsWith("[") && valueRaw.endsWith("]")) {
      const inner = valueRaw.slice(1, -1).trim();
      result[key] = inner
        ? inner.split(",").map((part) => unquoteYamlValue(part))
        : [];
      continue;
    }

    if (valueRaw === "true") {
      result[key] = true;
    } else if (valueRaw === "false") {
      result[key] = false;
    } else {
      result[key] = unquoteYamlValue(valueRaw);
    }
  }

  flushList();
  return result;
}

function parseSingleNote(
  noteText: string,
  fallbackPath?: string,
): BulkImportItem | null {
  const trimmed = noteText.trim();
  if (!trimmed) return null;

  const frontmatterMatch = trimmed.match(/^---\r?\n([\s\S]*?)\r?\n---\r?\n*([\s\S]*)$/);
  if (!frontmatterMatch) {
    return {
      content: trimmed,
      kind: "note",
      priority: "medium",
      source: "vault-import",
      ...(fallbackPath ? { path: fallbackPath } : {}),
    };
  }

  const frontmatter = parseSimpleYaml(frontmatterMatch[1]);
  const body = frontmatterMatch[2].trim();
  if (!body) return null;

  const rawKind = typeof frontmatter.kind === "string" ? frontmatter.kind.trim() : undefined;
  const kind = rawKind === "document" ? "note" : rawKind || "note";
  const priority =
    typeof frontmatter.priority === "string" && frontmatter.priority.trim()
      ? frontmatter.priority.trim()
      : "medium";
  const source =
    typeof frontmatter.source === "string" && frontmatter.source.trim()
      ? frontmatter.source.trim()
      : "vault-import";
  const path =
    typeof frontmatter.path === "string" && frontmatter.path.trim()
      ? frontmatter.path.trim()
      : fallbackPath;

  const metadata: Record<string, unknown> = {};
  for (const [key, value] of Object.entries(frontmatter)) {
    if (!RESERVED_KEYS.has(key)) {
      metadata[key] = value;
    }
  }

  return {
    content: body,
    kind,
    priority,
    source,
    ...(path ? { path } : {}),
    ...(Object.keys(metadata).length > 0 ? { metadata } : {}),
  };
}

/**
 * Parse a Markdown file produced by Export Vault (single note or multi-note
 * separated by `\n\n---\n\n` with YAML frontmatter) or a plain Obsidian note.
 */
export function parseMarkdownVault(
  rawText: string,
  fileName?: string,
): BulkImportItem[] {
  const normalized = rawText.replace(/\r\n/g, "\n").trim();
  if (!normalized) return [];

  // Export Vault joins individual frontmatter-prefixed notes with `\n\n---\n\n`.
  // Split only when `\n\n---\n\n` is immediately followed by another frontmatter block (`---\n`).
  const chunks = normalized.split(/\n\n---\n\n(?=---\n)/);
  const basePath = fileName
    ? `vault-import/${fileName.replace(/\.[^.]+$/, "")}`
    : undefined;

  const items: BulkImportItem[] = [];
  chunks.forEach((chunk, index) => {
    const fallbackPath =
      basePath && chunks.length > 1
        ? `${basePath}-${index + 1}`
        : basePath;
    const parsed = parseSingleNote(chunk, fallbackPath);
    if (parsed) {
      items.push(parsed);
    }
  });

  return items;
}
