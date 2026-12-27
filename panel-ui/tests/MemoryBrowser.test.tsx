import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { beforeEach, describe, expect, it, vi } from "vitest";
import MemoryBrowser from "../src/components/MemoryBrowser";
import { parseMarkdownVault } from "../src/utils/markdownVault";

const SAMPLE_MEMORIES = [
  {
    id: "mem-1",
    memory: "First architecture note about [[Memory Engine]]",
    user_id: "notes/1",
    metadata: {
      kind: "document",
      priority: "high",
      source: "panel-ui",
      created_at: "2026-12-01T10:00:00Z",
      lifecycle_state: "active",
      revision: 2,
    },
  },
  {
    id: "mem-2",
    memory: "SQLite vec stores embeddings locally",
    user_id: "facts/2",
    metadata: {
      kind: "fact",
      priority: "medium",
      source: "panel-ui",
      created_at: "2026-12-02T10:00:00Z",
      lifecycle_state: "active",
      revision: 1,
    },
  },
];

describe("parseMarkdownVault", () => {
  it("parses multi-note Export Vault markdown with YAML frontmatter", () => {
    const exported = [
      '---\nid: "m1"\nkind: "fact"\npriority: "high"\nsource: "panel-ui"\ncreated_at: "2026-12-01T00:00:00Z"\n---\n\nFact body one',
      '---\nid: "m2"\nkind: "document"\npriority: "low"\n---\n\nSecond note body',
    ].join("\n\n---\n\n");

    const parsed = parseMarkdownVault(exported, "xavier-vault.md");
    expect(parsed).toHaveLength(2);
    expect(parsed[0]).toMatchObject({
      content: "Fact body one",
      kind: "fact",
      priority: "high",
      source: "panel-ui",
    });
    expect(parsed[1]).toMatchObject({
      content: "Second note body",
      kind: "note",
      priority: "low",
    });
  });

  it("parses plain markdown without frontmatter", () => {
    const parsed = parseMarkdownVault("# Heading\nSome plain content", "notes.md");
    expect(parsed).toHaveLength(1);
    expect(parsed[0]).toMatchObject({
      content: "# Heading\nSome plain content",
      kind: "note",
      path: "vault-import/notes",
    });
  });
});

describe("MemoryBrowser", () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    localStorage.setItem("xavier_active_workspace", "ws-main");
  });

  it("routes kind, status, and workspace filters to POST /v1/memories/search", async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({ status: "ok", results: SAMPLE_MEMORIES }),
    });
    global.fetch = fetchMock;

    render(<MemoryBrowser token="tok-123" />);

    await screen.findByText(/First architecture note/);

    // Select kind = "fact"
    fireEvent.change(screen.getByLabelText("Filter by kind"), {
      target: { value: "fact" },
    });

    await waitFor(() => {
      const calls = fetchMock.mock.calls;
      const lastCall = calls[calls.length - 1];
      expect(String(lastCall[0])).toContain("/v1/memories/search");
      const body = JSON.parse(String(lastCall[1].body));
      expect(body.filters).toEqual({
        kinds: ["fact"],
        workspace_id: "ws-main",
      });
    });

    // Select status = "archived"
    fireEvent.change(screen.getByLabelText("Filter by status"), {
      target: { value: "archived" },
    });

    await waitFor(() => {
      const calls = fetchMock.mock.calls;
      const lastCall = calls[calls.length - 1];
      const body = JSON.parse(String(lastCall[1].body));
      expect(body.filters).toEqual({
        kinds: ["fact"],
        workspace_id: "ws-main",
        lifecycle_states: ["archived"],
      });
    });
  });

  it("reveals bulk toolbar on selection and executes bulk archive and confirmed bulk delete", async () => {
    const fetchMock = vi.fn(async (url: string) => {
      if (url.includes("/v1/memories/search")) {
        return {
          ok: true,
          json: async () => ({ status: "ok", results: SAMPLE_MEMORIES }),
        };
      }
      if (url.includes("/v1/memories/bulk/lifecycle")) {
        return {
          ok: true,
          json: async () => ({
            status: "ok",
            action: "archive",
            succeeded: ["mem-1", "mem-2"],
            failed: [],
            total: 2,
          }),
        };
      }
      if (url.includes("/v1/memories/bulk/delete")) {
        return {
          ok: true,
          json: async () => ({
            status: "ok",
            action: "delete",
            succeeded: ["mem-1"],
            failed: [],
            total: 1,
          }),
        };
      }
      return { ok: true, json: async () => ({ status: "ok" }) };
    });
    global.fetch = fetchMock as unknown as typeof fetch;

    render(<MemoryBrowser token="tok-123" />);
    await screen.findByText(/First architecture note/);

    // Select All
    fireEvent.click(screen.getByLabelText("Select all memories on this page"));
    expect(screen.getByTestId("bulk-lifecycle-toolbar")).toBeInTheDocument();
    expect(screen.getByText("2 selected")).toBeInTheDocument();

    // Archive both
    fireEvent.click(screen.getByRole("button", { name: "Archive" }));
    await screen.findByText("Archived 2 memories.");

    // Select one and delete with confirmation
    fireEvent.click(screen.getByLabelText("Select memory mem-1"));
    fireEvent.click(screen.getByRole("button", { name: "Delete" }));
    expect(
      screen.getByRole("button", { name: "Confirm Delete (1)" }),
    ).toBeInTheDocument();
    fireEvent.click(screen.getByRole("button", { name: "Confirm Delete (1)" }));
    await screen.findByText("Deleted 1 memories.");
  });

  it("supports detail modal revision history, one-click restore, and confirmed delete", async () => {
    const revisionsPayload = {
      status: "ok",
      id: "mem-1",
      current_revision: 2,
      revisions: [
        {
          revision: 2,
          recorded_at: "2026-12-02T12:00:00Z",
          path: "notes/1",
          content: "First architecture note about [[Memory Engine]]",
          metadata: {},
        },
        {
          revision: 1,
          recorded_at: "2026-12-01T10:00:00Z",
          path: "notes/1",
          content: "Original draft content",
          metadata: {},
        },
      ],
    };

    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.includes("/v1/memories/search")) {
        return {
          ok: true,
          json: async () => ({ status: "ok", results: SAMPLE_MEMORIES }),
        };
      }
      if (url.includes("/v1/memories/mem-1/revisions/1/restore")) {
        revisionsPayload.current_revision = 3;
        revisionsPayload.revisions.unshift({
          revision: 3,
          recorded_at: "2026-12-03T12:00:00Z",
          path: "notes/1",
          content: "Original draft content",
          metadata: { restored_from_revision: 1 },
        });
        return {
          ok: true,
          json: async () => ({
            status: "ok",
            id: "mem-1",
            restored_from_revision: 1,
            revision: 3,
            content: "Original draft content",
          }),
        };
      }
      if (url.includes("/v1/memories/mem-1/revisions")) {
        return {
          ok: true,
          json: async () => revisionsPayload,
        };
      }
      if (url.includes("/v1/memories/mem-1") && init?.method === "DELETE") {
        return {
          ok: true,
          json: async () => ({ status: "ok", message: "Memory deleted successfully" }),
        };
      }
      return { ok: true, json: async () => ({ status: "ok" }) };
    });
    global.fetch = fetchMock as unknown as typeof fetch;

    render(<MemoryBrowser token="tok-123" />);
    await screen.findByText(/First architecture note/);

    // Open detail modal
    fireEvent.click(screen.getByText(/First architecture note/));
    expect(screen.getByTestId("memory-detail-lifecycle-badge")).toHaveTextContent(
      "active",
    );

    // Open History tab
    fireEvent.click(screen.getByRole("tab", { name: /History/i }));
    await screen.findByText("Original draft content");

    // Click Restore on v1
    fireEvent.click(screen.getByRole("button", { name: "Restore" }));
    await screen.findByText("Restored revision v1 as v3.");

    // Delete with confirmation
    fireEvent.click(screen.getByLabelText("Delete memory"));
    fireEvent.click(screen.getByRole("button", { name: "Confirm Delete" }));
    await screen.findByText("Memory deleted.");
  });

  it("imports Markdown vault files with preview and confirmation", async () => {
    const fetchMock = vi.fn(async (url: string) => {
      if (url.includes("/v1/memories/search")) {
        return {
          ok: true,
          json: async () => ({ status: "ok", results: SAMPLE_MEMORIES }),
        };
      }
      if (url.includes("/v1/memories/bulk/import")) {
        return {
          ok: true,
          json: async () => ({
            status: "ok",
            imported: 2,
            failed_count: 0,
            created_ids: ["imp-1", "imp-2"],
            failures: [],
          }),
        };
      }
      return { ok: true, json: async () => ({ status: "ok" }) };
    });
    global.fetch = fetchMock as unknown as typeof fetch;

    render(<MemoryBrowser token="tok-123" />);
    await screen.findByText(/First architecture note/);

    const vaultMarkdown =
      '---\nkind: "fact"\n---\n\nImported fact 1\n\n---\n\n---\nkind: "note"\n---\n\nImported note 2';
    const file = new File([vaultMarkdown], "backup.md", {
      type: "text/markdown",
    });
    Object.defineProperty(file, "text", {
      value: async () => vaultMarkdown,
    });

    const input = screen.getByTestId("import-vault-input");
    fireEvent.change(input, { target: { files: [file] } });

    await screen.findByTestId("import-vault-preview");
    expect(
      screen.getByText(/Ready to import 2 memories from backup\.md/),
    ).toBeInTheDocument();

    fireEvent.click(screen.getByRole("button", { name: "Confirm Import (2)" }));
    await screen.findByText("Imported 2 memories from vault.");
  });
});
