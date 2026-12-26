import { expect, test } from "@playwright/test";

test.describe("InputArea browser composer E2E Tests", () => {
  test("should hide desktop-only folder button, hidden file input, and simulated mic in browser mode", async ({
    page,
  }) => {
    // Intercept health check and auth login
    await page.route("**/health", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ status: "ok", system: { cpu_usage: 10, ram_usage_percent: 20 } }),
      });
    });

    await page.route("**/auth/refresh", async (route) => { await route.fulfill({ status: 200, contentType: "application/json", body: JSON.stringify({ access_token: "mock-jwt-token", refresh_token: "mock-rt-token" }) }); }); await page.route("**/auth/login", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          token: "mock-jwt-token",
          user: { id: "1", email: "operator@xavier.local", role: "admin" },
        }),
      });
    });

    await page.route("**/v1/auth/login", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({
          token: "mock-jwt-token",
          user: { id: "1", email: "operator@xavier.local", role: "admin" },
        }),
      });
    });

    await page.addInitScript(() => {
      window.localStorage.setItem("xavier_onboarding_completed", "true");
      window.localStorage.setItem("xavier_token", "mock-jwt-token");
      window.sessionStorage.setItem("xavier.rt", JSON.stringify({ origin: window.location.origin, token: "mock-rt-token" }));
    });

    // Navigate to application
    await page.goto("/");

    // Authenticate if on login page
    const loginButton = page.locator('button:has-text("INITIALIZE SESSION")');
    if (await loginButton.isVisible()) {
      await page.fill('input[type="email"]', "operator@xavier.local");
      const passwordInput = page.locator('input[type="password"]');
      if (await passwordInput.isVisible()) {
        await passwordInput.fill("password123");
      }
      await loginButton.click();
    }

    // Verify browser mode omits desktop-only folder button, hidden file input, and simulated mic button
    await expect(page.locator('[data-testid="command-input"]')).toBeVisible();
    await expect(page.locator('[data-testid="command-input"]')).toHaveAttribute(
      "placeholder",
      "Ask Xavier anything",
    );
    await expect(page.locator('button[aria-label="Add project codebase"]')).toHaveCount(0);
    await expect(page.locator('input[type="file"]')).toHaveCount(0);
    await expect(page.locator('button[aria-label="Record audio"]')).toHaveCount(0);
  });
});
