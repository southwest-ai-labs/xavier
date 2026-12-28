import { expect, test } from "@playwright/test";

test.describe("Onboarding Flow", () => {
	test.beforeEach(async ({ page }) => {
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
					system: { memory_total_mb: 16384, cpu_usage_pct: 10 },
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
		await page.route("**/auth/refresh", async (route) => {
			await route.fulfill({
				status: 200,
				contentType: "application/json",
				body: JSON.stringify({
					access_token: "mock.jwt.access-token-onboarding",
					refresh_token: "mock-refresh-token-onboarding",
				}),
			});
		});

		await page.addInitScript(() => {
			localStorage.setItem("xavier_locale", "en");
			localStorage.removeItem("xavier_onboarding_completed");
			localStorage.removeItem("xavier_security_onboarding_completed");
			(window as unknown as { __TAURI_INTERNALS__: unknown }).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string) => {
					if (cmd === "scan_system") {
						return {
							total_ram_gb: 16.0,
							cpu_cores: 8,
							has_gpu: true,
							openclaw_running: true,
							hermes_running: false,
						};
					}
					if (cmd === "save_initial_config") {
						return null;
					}
					if (cmd === "get_xavier_token") {
						return "mock-token";
					}
					return null;
				},
			};
		});

		await page.goto("/");
	});

	test("should complete the 2-step quickstart modal flow", async ({ page }) => {
		await expect(page.getByTestId("quickstart-modal")).toBeVisible();
		await expect(page.getByText("Local Quickstart")).toBeVisible();
		await expect(page.getByText("GPU Acceleration")).toBeVisible();

		await page.getByTestId("hardware-card-cpu").click();
		await page.getByTestId("quickstart-primary-btn").click();

		await expect(page.getByTestId("onboarding-mcp-step")).toBeVisible();
		await page.getByTestId("quickstart-primary-btn").click();

		await expect(
			page.getByTestId("onboarding-telegram-token-input"),
		).toBeVisible();
		await page
			.getByTestId("onboarding-telegram-token-input")
			.fill("test-bot-token");

		await page.getByTestId("quickstart-primary-btn").click();

		await expect(page.getByTestId("quickstart-modal")).toBeHidden();
		await expect(page.getByTestId("security-2fa-banner")).toBeVisible();

		await expect
			.poll(async () =>
				page.evaluate(() => localStorage.getItem("xavier_onboarding_completed")),
			)
			.toBe("true");
	});
});
