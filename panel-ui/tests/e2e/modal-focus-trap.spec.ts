import { expect, test } from "@playwright/test";

async function mockBaseRoutes(page: import("@playwright/test").Page) {
	await page.route("**/build", async (route) => {
		await route.fulfill({ json: { features: ["telegram"] } });
	});
	await page.route("**/health", async (route) => {
		await route.fulfill({
			status: 200,
			contentType: "application/json",
			body: JSON.stringify({
				status: "online",
				version: "1.0.0",
				system: { memory_total_mb: 16384, cpu_usage_pct: 12.5 },
			}),
		});
	});
	await page.route("**/panel/api/threads", async (route) => {
		await route.fulfill({ json: [] });
	});
	await page.route("**/panel/api/bookmarks", async (route) => {
		await route.fulfill({ json: [] });
	});
	await page.route("**/panel/api/widgets", async (route) => {
		await route.fulfill({ json: [] });
	});
	await page.route("**/panel/api/graph", async (route) => {
		await route.fulfill({ json: { data: { nodes: [], links: [] } } });
	});
	await page.route("**/v1/config/providers", async (route) => {
		await route.fulfill({ json: { providers: [] } });
	});
	await page.route("**/auth/refresh", async (route) => {
		await route.fulfill({
			status: 200,
			contentType: "application/json",
			body: JSON.stringify({
				access_token: "mock.jwt.access-token-a11y",
				refresh_token: "mock-refresh-token-a11y",
			}),
		});
	});
}

test.describe("ModalDialog keyboard focus trapping and restoration", () => {
	test("OnboardingFlow traps Tab focus inside the dialog and dismisses on Escape", async ({
		page,
	}) => {
		const pageErrors: Error[] = [];
		page.on("pageerror", (err) => pageErrors.push(err));

		await mockBaseRoutes(page);
		await page.addInitScript(() => {
			localStorage.setItem("xavier_locale", "en");
			localStorage.removeItem("xavier_onboarding_completed");
		});

		await page.goto("/");

		const modal = page.getByTestId("quickstart-modal");
		await expect(modal).toBeVisible();
		await expect(modal).toHaveAttribute("role", "dialog");
		await expect(modal).toHaveAttribute("aria-modal", "true");

		// Press Tab several times and assert focus never escapes the dialog
		for (let i = 0; i < 8; i++) {
			await page.keyboard.press("Tab");
			const focusInside = await modal.evaluate((el) =>
				el.contains(document.activeElement),
			);
			expect(focusInside).toBe(true);
		}

		// Escape dismisses quickstart onboarding
		await page.keyboard.press("Escape");
		await expect(modal).toBeHidden();
		expect(pageErrors).toEqual([]);
	});

	test("ConfigModal and nested ShortcutsModal coordinate Escape stack and restore focus", async ({
		page,
	}) => {
		const pageErrors: Error[] = [];
		page.on("pageerror", (err) => pageErrors.push(err));

		await mockBaseRoutes(page);
		await page.addInitScript(() => {
			localStorage.setItem("xavier_locale", "en");
			localStorage.setItem("xavier_onboarding_completed", "true");
			localStorage.setItem("xavier_token", "mock.jwt.access-token-a11y");
		});

		await page.goto("/");

		const settingsBtn = page.getByTestId("sidebar-settings-btn");
		await expect(settingsBtn).toBeVisible();
		await settingsBtn.click();

		const configModal = page.getByTestId("config-modal");
		await expect(configModal).toBeVisible();
		await expect(configModal).toHaveAttribute("role", "dialog");
		await expect(configModal).toHaveAttribute("aria-modal", "true");

		// Tab stays trapped inside ConfigModal
		for (let i = 0; i < 6; i++) {
			await page.keyboard.press("Tab");
			const focusInside = await configModal.evaluate((el) =>
				el.contains(document.activeElement),
			);
			expect(focusInside).toBe(true);
		}

		// Open nested ShortcutsModal
		const shortcutsBtn = configModal.getByRole("button", { name: "Shortcuts" });
		await shortcutsBtn.click();
		const shortcutsDialog = page.getByRole("dialog", {
			name: "Keyboard Shortcuts",
		});
		await expect(shortcutsDialog).toBeVisible();

		// First Escape closes only ShortcutsModal, leaving ConfigModal open
		await page.keyboard.press("Escape");
		await expect(shortcutsDialog).toBeHidden();
		await expect(configModal).toBeVisible();

		// Second Escape closes ConfigModal and restores focus to settings button
		await page.keyboard.press("Escape");
		await expect(configModal).toBeHidden();
		await expect(settingsBtn).toBeFocused();
		expect(pageErrors).toEqual([]);
	});

	test("AppSidebar mobile drawer traps Tab focus and restores focus to mobile trigger on Escape", async ({
		page,
	}) => {
		const pageErrors: Error[] = [];
		page.on("pageerror", (err) => pageErrors.push(err));

		await page.setViewportSize({ width: 375, height: 812 });
		await mockBaseRoutes(page);
		await page.addInitScript(() => {
			localStorage.setItem("xavier_locale", "en");
			localStorage.setItem("xavier_onboarding_completed", "true");
			localStorage.setItem("xavier_token", "mock.jwt.access-token-a11y");
		});

		await page.goto("/");

		const trigger = page.getByTestId("mobile-menu-trigger");
		await expect(trigger).toBeVisible();
		await trigger.click();

		const drawer = page.getByTestId("mobile-sidebar-drawer");
		await expect(drawer).toBeVisible();
		await expect(drawer).toHaveAttribute("role", "dialog");
		await expect(drawer).toHaveAttribute("aria-modal", "true");

		for (let i = 0; i < 6; i++) {
			await page.keyboard.press("Tab");
			const focusInside = await drawer.evaluate((el) =>
				el.contains(document.activeElement),
			);
			expect(focusInside).toBe(true);
		}

		await page.keyboard.press("Escape");
		await expect(drawer).toBeHidden();
		await expect(trigger).toBeFocused();
		expect(pageErrors).toEqual([]);
	});
});
