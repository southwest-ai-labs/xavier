import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { useAuthStore } from "../src/auth/AuthProvider";
import AgentsView from "../src/components/AgentsView";
import MemoryDetailModal from "../src/components/MemoryDetailModal";
import type { MemoryEntry } from "../src/types";

function jsonResponse(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

describe("AgentsView governance & MemoryDetailModal access logs", () => {
  const fetchMock = vi.fn();

  beforeEach(() => {
    vi.stubGlobal("fetch", fetchMock);
    useAuthStore.setState({
      user: {
        id: "admin-1",
        email: "admin@xavier.local",
        name: "Admin",
        role: "admin",
        created_at: 0,
        updated_at: 0,
      },
      token: "test-admin-token",
      isAuthenticated: true,
    });
  });

  afterEach(() => {
    vi.unstubAllGlobals();
    fetchMock.mockReset();
  });

  it("renders created/accessed counts, toggles pause, revokes with confirmation, and drills down to client memories", async () => {
    let paused = false;
    let revoked = false;

    fetchMock.mockImplementation(
      async (input: RequestInfo | URL, init?: RequestInit) => {
        const url = String(input);
        const method = init?.method ?? "GET";

        if (url.endsWith("/agents")) {
          return jsonResponse({
            agents: [
              {
                id: "claude-code",
                name: "claude-code",
                status: "running",
                last_seen: "2026-12-27T12:00:00Z",
              },
            ],
            count: 1,
          });
        }
        if (url.endsWith("/security/tokens") && method === "GET") {
          return jsonResponse({
            status: "ok",
            tokens: revoked
              ? []
              : [
                  {
                    id: "tok-claude-1",
                    name: "claude-code",
                    partial_hash: "a1b2c3d4e5f6...",
                    scopes: ["read", "write"],
                    expires_at: "2027-01-01T00:00:00Z",
                    created_at: "2026-12-01T00:00:00Z",
                    last_used_at: "2026-12-27T12:00:00Z",
                    paused,
                  },
                ],
          });
        }
        if (url.endsWith("/security/tokens/tok-claude-1") && method === "PATCH") {
          const parsed = JSON.parse(String(init?.body ?? "{}"));
          paused = Boolean(parsed.paused);
          return jsonResponse({
            status: "ok",
            metadata: {
              id: "tok-claude-1",
              name: "claude-code",
              partial_hash: "a1b2c3d4e5f6...",
              scopes: ["read", "write"],
              expires_at: "2027-01-01T00:00:00Z",
              created_at: "2026-12-01T00:00:00Z",
              last_used_at: "2026-12-27T12:00:00Z",
              paused,
            },
          });
        }
        if (
          url.endsWith("/security/tokens/tok-claude-1") &&
          method === "DELETE"
        ) {
          revoked = true;
          return jsonResponse({ status: "ok" });
        }
        if (url.endsWith("/v1/memories/clients/counts")) {
          return jsonResponse({
            status: "ok",
            counts: [
              {
                client_name: "claude-code",
                token_id: "tok-claude-1",
                created_count: 7,
                accessed_count: 14,
              },
            ],
          });
        }
        if (url.includes("/v1/memories/clients/claude-code/memories")) {
          return jsonResponse({
            status: "ok",
            client: "claude-code",
            mode: "created",
            memories: [
              {
                id: "mem-42",
                memory: "Architecture decision for vector storage",
                metadata: {
                  kind: "note",
                  priority: "high",
                  client_name: "claude-code",
                },
              },
            ],
          });
        }
        if (url.includes("/v1/memories/mem-42/access-logs")) {
          return jsonResponse({
            status: "ok",
            memory_id: "mem-42",
            logs: [
              {
                id: 2,
                memory_id: "mem-42",
                client_name: "cursor-agent",
                token_id: "tok-cursor",
                access_type: "search",
                accessed_at: "2026-12-27T14:00:00Z",
              },
              {
                id: 1,
                memory_id: "mem-42",
                client_name: "claude-code",
                token_id: "tok-claude-1",
                access_type: "read",
                accessed_at: "2026-12-27T13:00:00Z",
              },
            ],
          });
        }
        return jsonResponse({});
      },
    );

    render(<AgentsView token="test-admin-token" />);

    // Wait for counts and token metadata
    await waitFor(() => {
      expect(screen.getByTestId("client-created-count-claude-code")).toHaveTextContent(
        "7",
      );
      expect(screen.getByTestId("client-accessed-count-claude-code")).toHaveTextContent(
        "14",
      );
    });
    expect(screen.getByText("a1b2c3d4e5f6...")).toBeInTheDocument();

    // Pause toggle
    const pauseToggle = screen.getByTestId("toggle-pause-claude-code");
    expect(pauseToggle).toHaveAttribute("aria-checked", "true");
    fireEvent.click(pauseToggle);
    await waitFor(() => {
      expect(screen.getByTestId("toggle-pause-claude-code")).toHaveAttribute(
        "aria-checked",
        "false",
      );
      expect(screen.getByTestId("agent-status-badge")).toHaveTextContent(
        "paused",
      );
    });

    // Drill down to created memories
    fireEvent.click(screen.getByTestId("client-created-count-claude-code"));
    await waitFor(() => {
      expect(
        screen.getByTestId("client-memory-filter-banner"),
      ).toHaveTextContent("claude-code");
      expect(
        screen.getByText("Architecture decision for vector storage"),
      ).toBeInTheDocument();
    });

    // Return to agents and revoke in 2 clicks
    fireEvent.click(screen.getByRole("button", { name: /back to agents/i }));
    await waitFor(() => {
      expect(screen.getByTestId("revoke-token-claude-code")).toBeInTheDocument();
    });
    fireEvent.click(screen.getByTestId("revoke-token-claude-code"));
    fireEvent.click(screen.getByTestId("confirm-revoke-claude-code"));
    await waitFor(() => {
      expect(
        screen.queryByTestId("toggle-pause-claude-code"),
      ).not.toBeInTheDocument();
    });
  });

  it("disables pause and revoke controls for non-admin operators", async () => {
    useAuthStore.setState({
      user: {
        id: "user-1",
        email: "viewer@xavier.local",
        name: "Viewer",
        role: "readonly",
        created_at: 0,
        updated_at: 0,
      },
      token: "test-viewer-token",
      isAuthenticated: true,
    });

    fetchMock.mockImplementation(async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/agents")) return jsonResponse([]);
      if (url.endsWith("/security/tokens")) {
        return jsonResponse({
          status: "ok",
          tokens: [
            {
              id: "tok-readonly-1",
              name: "codex-cli",
              partial_hash: "123456789abc...",
              scopes: ["read"],
              created_at: "2026-12-01T00:00:00Z",
              paused: false,
            },
          ],
        });
      }
      if (url.endsWith("/v1/memories/clients/counts")) {
        return jsonResponse({
          status: "ok",
          counts: [
            {
              client_name: "codex-cli",
              token_id: "tok-readonly-1",
              created_count: 2,
              accessed_count: 5,
            },
          ],
        });
      }
      return jsonResponse({});
    });

    render(<AgentsView token="test-viewer-token" />);

    await waitFor(() => {
      expect(screen.getByTestId("client-created-count-codex-cli")).toHaveTextContent(
        "2",
      );
    });
    expect(screen.getByTestId("readonly-governance-notice")).toBeInTheDocument();
    expect(screen.getByTestId("toggle-pause-codex-cli")).toBeDisabled();
    expect(screen.getByTestId("revoke-token-codex-cli")).toBeDisabled();
  });

  it("renders MemoryDetailModal Access Log in reverse chronological order and empty state", async () => {
    const sampleMemory: MemoryEntry = {
      id: "mem-audit-1",
      content: "Sensitive deployment runbook",
      kind: "note",
      priority: "high",
      source: "claude-code",
      created_at: "2026-12-27T10:00:00Z",
    };

    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        status: "ok",
        memory_id: "mem-audit-1",
        logs: [
          {
            id: 1,
            memory_id: "mem-audit-1",
            client_name: "older-client",
            token_id: "tok-1",
            access_type: "read",
            accessed_at: "2026-12-27T11:00:00Z",
          },
          {
            id: 2,
            memory_id: "mem-audit-1",
            client_name: "newer-client",
            token_id: "tok-2",
            access_type: "search",
            accessed_at: "2026-12-27T13:30:00Z",
          },
        ],
      }),
    );

    const { unmount } = render(
      <MemoryDetailModal
        memory={sampleMemory}
        token="test-admin-token"
        onClose={() => {}}
      />,
    );

    await waitFor(() => {
      const entries = screen.getAllByTestId("access-log-entry");
      expect(entries).toHaveLength(2);
      expect(entries[0]).toHaveTextContent("newer-client");
      expect(entries[0]).toHaveTextContent("search");
      expect(entries[1]).toHaveTextContent("older-client");
      expect(entries[1]).toHaveTextContent("read");
    });

    unmount();

    // Empty state
    fetchMock.mockResolvedValueOnce(
      jsonResponse({
        status: "ok",
        memory_id: "mem-audit-1",
        logs: [],
      }),
    );

    render(
      <MemoryDetailModal
        memory={sampleMemory}
        token="test-admin-token"
        onClose={() => {}}
      />,
    );

    await waitFor(() => {
      expect(screen.getByTestId("access-log-empty")).toBeInTheDocument();
    });
  });
});
