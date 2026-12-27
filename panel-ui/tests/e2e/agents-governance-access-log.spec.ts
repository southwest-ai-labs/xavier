import { expect, test } from "@playwright/test";

test.describe("Client Memory Governance & Access Logs", () => {
  test("displays counts, toggles pause, drills down to memories, opens Access Log, and revokes token", async ({
    page,
  }, testInfo) => {
    let paused = false;
    let revoked = false;

    await page.route("**/health", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          system: { cpu_usage: 12, ram_usage_percent: 28 },
        }),
      });
    });

    await page.route("**/auth/refresh", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          access_token: "mock-jwt-token",
          refresh_token: "mock-rt-token",
          user: { id: "1", email: "operator@xavier.local", name: "Operator", role: "admin" },
        }),
      });
    });

    await page.route("**/auth/status", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "authenticated",
          user_id: "1",
          email: "operator@xavier.local",
          role: "admin",
        }),
      });
    });

    await page.route("**/panel/api/**", async (route) => {
      await route.fulfill({ json: [] });
    });

    await page.route("**/agents", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          agents: [
            {
              id: "claude-code",
              name: "claude-code",
              status: "running",
              last_seen: "2026-12-27T14:20:00Z",
            },
          ],
          count: 1,
        }),
      });
    });

    await page.route("**/security/tokens", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          tokens: revoked
            ? []
            : [
                {
                  id: "tok-claude-1",
                  name: "claude-code",
                  partial_hash: "8f3a19c0d4e2...",
                  scopes: ["read", "write"],
                  expires_at: "2027-06-01T00:00:00Z",
                  created_at: "2026-12-01T00:00:00Z",
                  last_used_at: "2026-12-27T14:20:00Z",
                  paused,
                },
              ],
        }),
      });
    });

    await page.route("**/security/tokens/tok-claude-1", async (route) => {
      const method = route.request().method();
      if (method === "PATCH") {
        const body = route.request().postDataJSON() as { paused?: boolean };
        paused = Boolean(body.paused);
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            status: "ok",
            metadata: {
              id: "tok-claude-1",
              name: "claude-code",
              partial_hash: "8f3a19c0d4e2...",
              scopes: ["read", "write"],
              expires_at: "2027-06-01T00:00:00Z",
              created_at: "2026-12-01T00:00:00Z",
              last_used_at: "2026-12-27T14:20:00Z",
              paused,
            },
          }),
        });
        return;
      }
      if (method === "DELETE") {
        revoked = true;
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({ status: "ok" }),
        });
        return;
      }
      await route.continue();
    });

    await page.route("**/v1/memories/clients/counts", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          counts: [
            {
              client_name: "claude-code",
              token_id: "tok-claude-1",
              created_count: 12,
              accessed_count: 29,
            },
          ],
        }),
      });
    });

    await page.route(
      "**/v1/memories/clients/claude-code/memories**",
      async (route) => {
        await route.fulfill({
          status: 200,
          contentType: "application/json",
          body: JSON.stringify({
            status: "ok",
            client: "claude-code",
            mode: "created",
            memories: [
              {
                id: "mem-prod-01",
                memory: "Production vector index tuning parameters and benchmarks",
                metadata: {
                  kind: "note",
                  priority: "high",
                  client_name: "claude-code",
                },
                created_at: "2026-12-27T10:15:00Z",
              },
            ],
          }),
        });
      },
    );

    await page.route("**/v1/memories/mem-prod-01/access-logs**", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          memory_id: "mem-prod-01",
          logs: [
            {
              id: 2,
              memory_id: "mem-prod-01",
              client_name: "cursor-agent",
              token_id: "tok-cursor",
              access_type: "search",
              accessed_at: "2026-12-27T14:30:00Z",
            },
            {
              id: 1,
              memory_id: "mem-prod-01",
              client_name: "claude-code",
              token_id: "tok-claude-1",
              access_type: "read",
              accessed_at: "2026-12-27T13:10:00Z",
            },
          ],
        }),
      });
    });

    await page.addInitScript(() => {
      window.localStorage.setItem("xavier_onboarding_completed", "true");
      window.localStorage.setItem("xavier_token", "swal_sess_admin_test");
      window.sessionStorage.setItem(
        "xavier.rt",
        JSON.stringify({ origin: window.location.origin, token: "swal_sess_admin_test" }),
      );
      window.localStorage.setItem("vite-ui-theme", "dark");
      window.localStorage.setItem(
        "auth-storage",
        JSON.stringify({
          state: {
            token: "mock-jwt-token",
            isAuthenticated: true,
            user: { id: "1", email: "operator@xavier.local", role: "admin" },
          },
          version: 0,
        }),
      );
    });

    const pageErrors: string[] = [];
    page.on("pageerror", (err) => pageErrors.push(String(err)));

    await page.goto("/");
    await page.waitForLoadState("domcontentloaded");

    const agentsTab = page.getByTestId("nav-agents");
    await expect(agentsTab).toBeVisible();
    await agentsTab.click();

    await expect(page.getByTestId("client-created-count-claude-code")).toContainText(
      "12",
    );
    await expect(page.getByTestId("client-accessed-count-claude-code")).toContainText(
      "29",
    );

    await page.screenshot({
      path: testInfo.outputPath("agents-governance-view.png"),
      fullPage: false,
    });

    // Toggle pause
    const toggle = page.getByTestId("toggle-pause-claude-code");
    await expect(toggle).toHaveAttribute("aria-checked", "true");
    await toggle.click();
    await expect(toggle).toHaveAttribute("aria-checked", "false");
    await expect(page.getByTestId("agent-status-badge")).toHaveText("paused");

    // Drill down to client created memories
    await page.getByTestId("client-created-count-claude-code").click();
    await expect(page.getByTestId("client-memory-filter-banner")).toContainText(
      "claude-code",
    );
    await expect(
      page.getByText("Production vector index tuning parameters and benchmarks"),
    ).toBeVisible();

    // Open MemoryDetailModal and verify Access Log
    await page
      .getByText("Production vector index tuning parameters and benchmarks")
      .click();
    await expect(page.getByTestId("memory-access-log")).toBeVisible();
    const logEntries = page.getByTestId("access-log-entry");
    await expect(logEntries).toHaveCount(2);
    await expect(logEntries.nth(0)).toContainText("cursor-agent");
    await expect(logEntries.nth(1)).toContainText("claude-code");

    await page.screenshot({
      path: testInfo.outputPath("memory-detail-access-log.png"),
      fullPage: false,
    });

    // Close modal, return to Agents, revoke token in 2 clicks
    await page.getByLabel("Close note preview").click();
    await page.getByRole("button", { name: /back to agents/i }).click();
    await page.getByTestId("revoke-token-claude-code").click();
    await page.getByTestId("confirm-revoke-claude-code").click();
    await expect(page.getByTestId("toggle-pause-claude-code")).toHaveCount(0);

    expect(pageErrors).toEqual([]);
  });

  test("disables pause and revoke controls for non-admin operators", async ({ page }) => {
    await page.route("**/health", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          system: { cpu_usage: 8, ram_usage_percent: 22 },
        }),
      });
    });

    await page.route("**/auth/status", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "authenticated",
          user_id: "2",
          email: "viewer@xavier.local",
          role: "readonly",
        }),
      });
    });

    await page.route("**/panel/api/**", async (route) => {
      await route.fulfill({ json: [] });
    });

    await page.route("**/agents", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          agents: [
            {
              id: "claude-code",
              name: "claude-code",
              status: "running",
              last_seen: "2026-12-27T14:20:00Z",
            },
          ],
          count: 1,
        }),
      });
    });

    await page.route("**/security/tokens", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          tokens: [
            {
              id: "tok-claude-1",
              name: "claude-code",
              partial_hash: "8f3a19c0d4e2...",
              scopes: ["read", "write"],
              expires_at: "2027-06-01T00:00:00Z",
              created_at: "2026-12-01T00:00:00Z",
              last_used_at: "2026-12-27T14:20:00Z",
              paused: false,
            },
          ],
        }),
      });
    });

    await page.route("**/v1/memories/clients/counts", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          status: "ok",
          counts: [
            {
              client_name: "claude-code",
              token_id: "tok-claude-1",
              created_count: 12,
              accessed_count: 29,
            },
          ],
        }),
      });
    });

    await page.addInitScript(() => {
      window.localStorage.setItem("xavier_onboarding_completed", "true");
      window.localStorage.setItem("xavier_token", "swal_sess_readonly_test");
      window.sessionStorage.setItem(
        "xavier.rt",
        JSON.stringify({ origin: window.location.origin, token: "swal_sess_readonly_test" }),
      );
      window.localStorage.setItem("vite-ui-theme", "dark");
    });

    await page.goto("/");
    await page.waitForLoadState("domcontentloaded");
    await page.getByTestId("nav-agents").click();

    await expect(page.getByTestId("client-created-count-claude-code")).toContainText("12");
    await expect(page.getByTestId("toggle-pause-claude-code")).toBeDisabled();
    await expect(page.getByTestId("revoke-token-claude-code")).toBeDisabled();
    await expect(page.getByTestId("readonly-governance-notice")).toBeVisible();
  });
});
