import AxeBuilder from "@axe-core/playwright";
import { expect, test } from "@playwright/test";
import fs from "node:fs";
import path from "node:path";

const DEFAULT_ARTIFACT_DIR = path.join(process.cwd(), "test-results", "artifacts");

function getWritableDir(target: string): string {
  try {
    fs.mkdirSync(target, { recursive: true });
    fs.accessSync(target, fs.constants.W_OK);
    return target;
  } catch {
    fs.mkdirSync(DEFAULT_ARTIFACT_DIR, { recursive: true });
    return DEFAULT_ARTIFACT_DIR;
  }
}

const ARTIFACT_DIR = getWritableDir(process.env.ARTIFACT_DIR || DEFAULT_ARTIFACT_DIR);

const WCAG_AXE_TAGS = ["wcag2a", "wcag2aa", "wcag21a", "wcag21aa", "wcag22aa"];
const GATED_AXE_RULES = new Set(["label-content-name-mismatch", "aria-allowed-attr"]);

test.describe("Full panel accessibility & WCAG 2.2 automated audit E2E test", () => {
  test.beforeEach(async ({ page }) => {
    await page.route("**/build", async (route) => {
      await route.fulfill({ json: { features: ["experimental-telecom"] } });
    });

    // Mock health
    await page.route("**/health", async (route) => {
      await route.fulfill({ json: { status: "online" } });
    });

    await page.route("**/v1/config/providers", async (route) => {
      await route.fulfill({ json: { has_openai: true, has_gemini: true } });
    });

    // Mock initial threads
    await page.route("**/panel/api/threads", async (route) => {
      await route.fulfill({ json: [] });
    });

    // Mock initial state
    await page.route("**/panel/api/bookmarks", async (route) => {
      await route.fulfill({ json: [] });
    });
    await page.route("**/panel/api/widgets", async (route) => {
      await route.fulfill({ json: [] });
    });
    await page.route("**/panel/api/graph", async (route) => {
      await route.fulfill({ json: { data: { nodes: [], links: [] } } });
    });

    await page.route("**/auth/refresh", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ access_token: "mock-jwt-token", refresh_token: "mock-rt-token" }),
      });
    });
    await page.route("**/auth/login", async (route) => {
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
      window.localStorage.setItem("xavier_security_onboarding_completed", "true");
      window.localStorage.setItem("xavier_token", "mock-jwt-token");
      window.sessionStorage.setItem("xavier.rt", JSON.stringify({ origin: window.location.origin, token: "mock-rt-token" }));
      window.localStorage.setItem(
        "auth-storage",
        JSON.stringify({
          state: {
            token: "mock-jwt-token",
            isAuthenticated: true,
            user: { id: "1", email: "operator@xavier.local", role: "admin" },
          },
          version: 0,
        })
      );
      window.localStorage.setItem(
        "xavier_telecom_rooms",
        JSON.stringify([
          {
            id: "dir-1",
            name: "node_alpha_8f (Primary Gateway)",
            category: "direct",
            peerNodeId: "node_alpha_8f",
            unreadCount: 2,
            online: true,
            isEncrypted: true,
            securityClassification: "INTERNAL",
            type: "direct",
          },
          {
            id: "grp-1",
            name: "Sovereign Mesh Operators",
            category: "groups",
            unreadCount: 0,
            online: true,
            isEncrypted: true,
            securityClassification: "CONFIDENTIAL",
            type: "room",
          },
        ])
      );
      window.localStorage.setItem(
        "xavier_telecom_messages",
        JSON.stringify({
          "dir-1": [],
          "grp-1": [],
        })
      );
    });
  });

  test("runs automated accessibility assertions and axe-core checks on authenticated shell", async ({ page }) => {
    const pageErrors: Error[] = [];
    page.on("pageerror", (err) => pageErrors.push(err));

    // 1. Navigate to main shell
    await page.goto("/");
    await page.waitForLoadState("domcontentloaded");

    // If login is shown, log in (fallback, but auth storage is seeded)
    const loginButton = page.locator('button:has-text("Sign in")');
    if (await loginButton.isVisible()) {
      await page.fill('input[type="email"]', "operator@xavier.local");
      const passwordInput = page.locator('input[type="password"]');
      if (await passwordInput.isVisible()) {
        await passwordInput.fill("password123");
      }
      await loginButton.click();
    }

    // Wait for persistent sidebar settings button
    const settingsButton = page.getByTestId("sidebar-settings-btn");
    await expect(settingsButton).toBeVisible({ timeout: 20000 });

    // Capture main shell screenshot
    const mainShellPath = path.join(ARTIFACT_DIR, "a11y_main_shell.png");
    await page.screenshot({ path: mainShellPath, fullPage: true });

    // 2. Run axe-core WCAG 2.2 check on main shell
    const shellAxe = await new AxeBuilder({ page }).withTags(WCAG_AXE_TAGS).analyze();
    const shellGatedViolations = shellAxe.violations.filter((v) => GATED_AXE_RULES.has(v.id));
    expect(shellGatedViolations).toEqual([]);

    // 3. Open Config Modal via sidebar-settings-btn
    await settingsButton.click();

    // Wait for modal to be fully visible
    const modalCloseButton = page.locator('button[aria-label="Cerrar ventana de configuración"]');
    await expect(modalCloseButton).toBeVisible({ timeout: 20000 });

    // Capture config modal screenshot
    const configModalPath = path.join(ARTIFACT_DIR, "a11y_config_modal.png");
    await page.screenshot({ path: configModalPath, fullPage: true });

    // 4. Accessibility Assertions in Modal
    await expect(modalCloseButton).toHaveAttribute("aria-label", "Cerrar ventana de configuración");

    // Close modal to proceed
    await modalCloseButton.click();
    await expect(modalCloseButton).toBeHidden();

    // 5. Accessibility Assertions in Main Shell
    await expect(settingsButton).toHaveAccessibleName("Settings");

    const workspaceSwitcher = page.getByTestId("sidebar-workspace-switcher");
    await expect(workspaceSwitcher).toBeVisible();
    await expect(workspaceSwitcher).toHaveAccessibleName(/Default Workspace, switch workspace/i);

    const sendCommandButton = page.locator('button[aria-label="Send command"]');
    await expect(sendCommandButton).toBeVisible({ timeout: 20000 });
    await expect(sendCommandButton).toHaveAttribute("aria-label", "Send command");

    const notificationsButton = page.locator('button[aria-label="Notifications"]');
    await expect(notificationsButton).toBeVisible();
    await expect(notificationsButton).toHaveAttribute("aria-label", "Notifications");

    const connectionSettingsButton = page.getByTestId("header-node-badge");
    await expect(connectionSettingsButton).toBeVisible();
    await expect(connectionSettingsButton).toHaveAccessibleName(/Local Node.*open node connection settings/i);

    // Input element assertions
    const commandInput = page.locator('[data-testid="command-input"]');
    await expect(commandInput).toBeVisible();
    await expect(commandInput).toHaveAttribute("aria-label", "Command input");

    // 6. Simulate keyboard navigation for focus rings
    await commandInput.focus();
    await expect(commandInput).toBeFocused();

    await commandInput.fill("Test command");
    await sendCommandButton.focus();
    await expect(sendCommandButton).toBeFocused();

    const focusedButtonPath = path.join(ARTIFACT_DIR, "a11y_focused_button.png");
    await page.screenshot({ path: focusedButtonPath });

    expect(pageErrors).toEqual([]);
  });

  test("passes axe-core label-content-name-mismatch and aria-allowed-attr gates on Telecom route", async ({ page }) => {
    const pageErrors: Error[] = [];
    page.on("pageerror", (err) => pageErrors.push(err));

    await page.goto("/#/telecom");
    await page.waitForLoadState("domcontentloaded");

    await expect(page.locator("h1", { hasText: "Xavier Telecom Hub" })).toBeVisible({ timeout: 20000 });

    // Selected room uses aria-current="true" on native button (not aria-selected)
    const selectedRoomBtn = page.locator("button", { hasText: "node_alpha_8f (Primary Gateway)" });
    await expect(selectedRoomBtn).toBeVisible();
    await expect(selectedRoomBtn).toHaveAttribute("aria-current", "true");
    await expect(selectedRoomBtn).not.toHaveAttribute("aria-selected");

    // Ephemeral mode toggle derives accessible name from visible text and exposes aria-pressed
    const ephemeralToggle = page.getByRole("button", { name: /Ephemeral:\s*OFF/i });
    await expect(ephemeralToggle).toBeVisible();
    await expect(ephemeralToggle).toHaveAttribute("aria-pressed", "false");

    const telecomAxe = await new AxeBuilder({ page }).withTags(WCAG_AXE_TAGS).analyze();
    const telecomGatedViolations = telecomAxe.violations.filter((v) => GATED_AXE_RULES.has(v.id));
    expect(telecomGatedViolations).toEqual([]);

    expect(pageErrors).toEqual([]);
  });
});
