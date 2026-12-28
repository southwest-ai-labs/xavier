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
					access_token: "mock.jwt.access-token-onboarding",
					refresh_token: "mock-refresh-token-onboarding",
				}),
			});
		});

		await page.addInitScript(() => {
			localStorage.setItem("xavier_locale", "en");
			localStorage.removeItem("xavier_onboarding_completed");
			localStorage.removeItem("xavier_security_onboarding_completed");
			localStorage.removeItem("xavier_initial_config");
			localStorage.removeItem("xavier_token");
			localStorage.removeItem("xavier_session_active");
		});
	});

	test("Browser Flow: 2-step quickstart modal completes in 2 clicks with no 401 errors or AuthStep", async ({
		page,
	}) => {
		const consoleErrors: string[] = [];
		const pageErrors: Error[] = [];
		page.on("console", (msg) => {
			if (msg.type() === "error") consoleErrors.push(msg.text());
		});
		page.on("pageerror", (err) => pageErrors.push(err));

		await page.goto("/");

		const html = page.locator("html");
		await expect(html).toHaveAttribute("data-theme", "studio-dark");

		// Step 1: Quickstart modal over dimmed workspace (no WelcomeStep or SystemScanStep delay)
		await expect(page.getByTestId("quickstart-modal")).toBeVisible();
		await expect(page.getByText("Local Quickstart")).toBeVisible();
		await expect(page.getByTestId("quickstart-step-subtitle")).toContainText(
			"Step 1 of 3",
		);
		await expect(page.getByText("GPU Acceleration")).toBeVisible();
		await expect(page.getByText("CPU Fallback")).toBeVisible();
		await expect(page.getByText(/16 GB detected/)).toBeVisible();

		// Workspace shell and 2FA banner are rendered behind the modal
		await expect(page.getByTestId("security-2fa-banner")).toBeVisible();
		await expect(page.getByText("INITIALIZING XAVIER_")).toBeHidden();
		await expect(page.getByText("Bienvenido a Xavier OS")).toBeHidden();

		// Click 1: Continue to Step 2 (Connect MCP Clients)
		await page.getByTestId("quickstart-primary-btn").click();
		await expect(page.getByTestId("quickstart-step-subtitle")).toContainText(
			"Step 2 of 3",
		);
		await expect(page.getByTestId("onboarding-mcp-step")).toBeVisible();
		await expect(page.getByTestId("quickstart-back-btn")).toBeVisible();

		// Click 2: Continue to Step 3 (Telegram)
		await page.getByTestId("quickstart-primary-btn").click();
		await expect(page.getByTestId("quickstart-step-subtitle")).toContainText(
			"Step 3 of 3",
		);
		await expect(
			page.getByTestId("onboarding-telegram-token-input"),
		).toBeVisible();
		await expect(page.getByTestId("quickstart-back-btn")).toBeVisible();

		// Click 3: Finish
		await page.getByTestId("quickstart-primary-btn").click();

		// Modal closes immediately; never shows AuthStep or FirstLoginSecurityOnboarding
		await expect(page.getByTestId("quickstart-modal")).toBeHidden();
		await expect(page.getByText("Create Account")).toBeHidden();
		await expect(page.getByText("Bienvenido a Xavier OS")).toBeHidden();
		await expect(page.getByTestId("chat-empty-state")).toBeVisible();

		await expect
			.poll(async () =>
				page.evaluate(() => localStorage.getItem("xavier_onboarding_completed")),
			)
			.toBe("true");

		const unauthErrors = consoleErrors.filter((e) => e.includes("401"));
		expect(unauthErrors).toHaveLength(0);
		expect(pageErrors).toHaveLength(0);
	});

	test("Skip on Step 1 unlocks Chat immediately and 2FA banner links to #/2fa/setup and dismisses permanently", async ({
		page,
	}) => {
		const pageErrors: Error[] = [];
		page.on("pageerror", (err) => pageErrors.push(err));

		await page.goto("/");

		await expect(page.getByTestId("quickstart-modal")).toBeVisible();

		// 1-click skip from Step 1
		await page.getByTestId("quickstart-skip-header-btn").click();
		await expect(page.getByTestId("quickstart-modal")).toBeHidden();
		await expect(page.getByTestId("chat-empty-state")).toBeVisible();

		// Hardware defaults and completion flag persisted
		await expect
			.poll(async () =>
				page.evaluate(() => localStorage.getItem("xavier_onboarding_completed")),
			)
			.toBe("true");
		const initialConfig = await page.evaluate(() =>
			localStorage.getItem("xavier_initial_config"),
		);
		expect(initialConfig).not.toBeNull();

		// 2FA banner is visible with live daemon status (no hardcoded Gemma string)
		const banner = page.getByTestId("security-2fa-banner");
		await expect(banner).toBeVisible();
		await expect(page.getByTestId("security-banner-status")).toContainText(
			"Daemon: Online",
		);
		await expect(page.getByText(/Gemma 2 768d/i)).toBeHidden();

		// Dismissing banner sets xavier_security_onboarding_completed and hides it
		await page.getByTestId("security-banner-dismiss-btn").click();
		await expect(banner).toBeHidden();
		await expect
			.poll(async () =>
				page.evaluate(() =>
					localStorage.getItem("xavier_security_onboarding_completed"),
				),
			)
			.toBe("true");
		expect(pageErrors).toHaveLength(0);
	});

	test("2FA banner Set up 2FA button opens #/2fa/setup and marks security onboarding completed", async ({
		page,
	}) => {
		const pageErrors: Error[] = [];
		page.on("pageerror", (err) => pageErrors.push(err));

		await page.goto("/");
		await page.getByTestId("quickstart-skip-footer-btn").click();
		await expect(page.getByTestId("quickstart-modal")).toBeHidden();

		await expect(page.getByTestId("security-2fa-banner")).toBeVisible();
		await page.getByTestId("security-banner-setup-2fa-btn").click();

		await expect
			.poll(async () => page.evaluate(() => window.location.hash))
			.toBe("#/2fa/setup");
		await expect
			.poll(async () =>
				page.evaluate(() =>
					localStorage.getItem("xavier_security_onboarding_completed"),
				),
			)
			.toBe("true");
		expect(pageErrors).toHaveLength(0);
	});

	test("Desktop Local Flow (Tauri): background scan_system populates hardware and saves via save_initial_config", async ({
		page,
	}) => {
		await page.addInitScript(() => {
			const calls: Array<{ cmd: string; args: unknown }> = [];
			(
				window as unknown as {
					__TAURI_CALLS__: Array<{ cmd: string; args: unknown }>;
					__TAURI_INTERNALS__: {
						invoke: (cmd: string, args: unknown) => Promise<unknown>;
					};
				}
			).__TAURI_CALLS__ = calls;
			(
				window as unknown as {
					__TAURI_INTERNALS__: {
						invoke: (cmd: string, args: unknown) => Promise<unknown>;
					};
				}
			).__TAURI_INTERNALS__ = {
				invoke: async (cmd: string, args: unknown) => {
					calls.push({ cmd, args });
					if (cmd === "scan_system") {
						return {
							total_ram_gb: 32.0,
							cpu_cores: 12,
							has_gpu: true,
							openclaw_running: true,
							hermes_running: false,
						};
					}
					if (cmd === "save_initial_config") return null;
					if (cmd === "get_xavier_token") return "mock-token";
					return null;
				},
			};
		});

		await page.goto("/");

		await expect(page.getByTestId("quickstart-modal")).toBeVisible();
		await expect(page.getByText(/32 GB detected/)).toBeVisible();

		// Select CPU Fallback, continue through Connect MCP Clients and Telegram, then finish
		await page.getByTestId("hardware-card-cpu").click();
		await page.getByTestId("quickstart-primary-btn").click();
		await expect(page.getByTestId("onboarding-mcp-step")).toBeVisible();
		await page.getByTestId("quickstart-primary-btn").click();
		await page.getByTestId("quickstart-primary-btn").click();

		await expect(page.getByTestId("quickstart-modal")).toBeHidden();
		await expect
			.poll(async () =>
				page.evaluate(() => localStorage.getItem("xavier_onboarding_completed")),
			)
			.toBe("true");

		const saved = await page.evaluate(() => {
			const calls = (
				window as unknown as {
					__TAURI_CALLS__: Array<{ cmd: string; args: unknown }>;
				}
			).__TAURI_CALLS__;
			return calls.find((c) => c.cmd === "save_initial_config");
		});
		expect(saved).toBeTruthy();
	});

	test("Web Cloud Domain: automatically bypasses onboarding modal and local 2FA banner", async ({
		page,
	}) => {
		const consoleErrors: string[] = [];
		page.on("console", (msg) => {
			if (msg.type() === "error") consoleErrors.push(msg.text());
		});

		await page.goto("about:blank");
		await page.goto("/#/session?cloud_domain_test=1");

		await expect(page.locator("#root")).toBeVisible();
		await expect(page.getByTestId("quickstart-modal")).toBeHidden();
		await expect(page.getByTestId("security-2fa-banner")).toBeHidden();
		await expect(page.getByTestId("top-status-bar")).toBeVisible({
			timeout: 10000,
		});

		const unauthErrors = consoleErrors.filter((e) => e.includes("401"));
		expect(unauthErrors).toHaveLength(0);
		const criticalErrors = consoleErrors.filter((e) => !e.includes("404"));
		expect(criticalErrors).toHaveLength(0);
	});

	test("Magic Link Session Hash: verifies token against /auth/status before persisting session", async ({
		page,
	}) => {
		await page.route("**/auth/status", async (route) => {
			if (route.request().method() === "OPTIONS") {
				await route.fulfill({ status: 204 });
				return;
			}
			const authHeader = route.request().headers().authorization ?? "";
			if (authHeader === "Bearer swal_sess_test_123") {
				await route.fulfill({
					status: 200,
					contentType: "application/json",
					body: JSON.stringify({
						status: "authenticated",
						user_id: "swal",
						email: "user@swal.network",
						role: "operator",
					}),
				});
			} else {
				await route.fulfill({
					status: 401,
					contentType: "application/json",
					body: JSON.stringify({ error: "unauthorized" }),
				});
			}
		});

		await page.goto("about:blank");
		await page.goto(
			"/#/session?token=swal_sess_test_123&email=user@swal.network&tenant=swal",
		);

		await expect(page.getByTestId("quickstart-modal")).toBeHidden();

		await expect
			.poll(async () =>
				page.evaluate(() => {
					const raw = sessionStorage.getItem("xavier.rt");
					if (!raw) return null;
					try {
						const parsed = JSON.parse(raw) as {
							origin?: string;
							token?: string;
						};
						return parsed.origin === window.location.origin
							? (parsed.token ?? null)
							: `wrong-origin:${parsed.origin}`;
					} catch {
						return `unbound:${raw}`;
					}
				}),
			)
			.toBe("swal_sess_test_123");

		const hash = await page.evaluate(() => window.location.hash);
		expect(hash).not.toContain("token=swal_sess_test_123");
	});

	test("Magic Link Session Hash: rejects unverified token when /auth/status returns 401", async ({
		page,
	}) => {
		await page.route("**/auth/refresh", async (route) => {
			await route.fulfill({
				status: 401,
				contentType: "application/json",
				body: JSON.stringify({ error: "unauthorized" }),
			});
		});
		await page.route("**/auth/status", async (route) => {
			if (route.request().method() === "OPTIONS") {
				await route.fulfill({ status: 204 });
				return;
			}
			await route.fulfill({
				status: 401,
				contentType: "application/json",
				body: JSON.stringify({ error: "invalid_token" }),
			});
		});

		await page.goto("about:blank");
		await page.goto(
			"/#/session?token=swal_sess_forged_999&email=attacker@evil.local&tenant=evil",
		);

		await expect
			.poll(async () =>
				page.evaluate(() => sessionStorage.getItem("xavier.rt")),
			)
			.toBeNull();
		const onboardingCompleted = await page.evaluate(() =>
			localStorage.getItem("xavier_onboarding_completed"),
		);
		expect(onboardingCompleted).toBeNull();
	});
});
