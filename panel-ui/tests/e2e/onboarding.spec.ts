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

test.describe("Onboarding Flow (pending wave-theme)", () => {
  test.beforeEach(async ({ page }) => {
    await page.route("**/build", async (route) => {
      await route.fulfill({ json: { features: ["telegram"] } });
    });
    // Mock health endpoint
    await page.route("**/health", async (route) => {
      await route.fulfill({
        status: 200,
        contentType: "application/json",
        body: JSON.stringify({ status: "online", version: "1.0.0" }),
      });
    });

    // Mock threads and other initial data to prevent crashes after onboarding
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

    // AuthProvider (panel-ui/src/auth/AuthProvider.tsx) calls authClient.refresh() on every
    // mount — a SEPARATE /auth/* email/password session from the onboarding flow's own
    // Skip/Register/Login steps. Left unmocked, that unmocked fetch hits the real network and
    // 401s (no refresh_token exists yet in a fresh onboarding session), which the browser logs
    // as a "Failed to load resource: 401" console error — exactly what
    // "Zero-Knowledge onboarding without 401 console errors" asserts never happens. Response
    // shape matches the real backend (refresh_handler's AuthResponse in src/auth2/mod.rs):
    // { access_token, refresh_token }.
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
      localStorage.removeItem("xavier_onboarding_completed");
      localStorage.removeItem("xavier_token");
      localStorage.removeItem("xavier_session_active");
    });

    await page.goto("/");
  });

  test("Cloud / Browser Flow (xavier.swal.network): Zero-Knowledge onboarding without 401 console errors", async ({
    page,
  }) => {
    // Raised from the 60s default: this flow drives every onboarding step including a
    // 30s-budgeted wait on the hardware step (see the timing comment below).
    test.setTimeout(90_000);
    const consoleErrors: string[] = [];
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });

    await page.goto("/");

    // Step 0: Welcome Step in Studio Dark
    const html = page.locator("html");
    await expect(html).toHaveAttribute("data-theme", "studio-dark");
    await expect(page.getByText("INITIALIZING XAVIER_")).toBeVisible();
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "onboarding_step_0_welcome.png"), fullPage: true });
    await page.getByRole("button", { name: /BEGIN_SCAN/i }).click();

    // Step 1: System Scan
    await expect(page.getByText("SYSTEM_DIAGNOSTICS")).toBeVisible();
    await expect(page.getByText("> Initiating deep system scan...")).toBeVisible();
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "tauri_step_1_system_scan.png"), fullPage: true });
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "onboarding_step_1_system_scan.png"), fullPage: true });

    // Step 2: Hardware Step
    // SystemScanStep (src/components/Onboarding/SystemScanStep.tsx) has ~4.6s of built-in
    // setTimeout pacing (1000+800+800ms of log-line delays, then a 2000ms delay after success
    // before calling onNext) before this view even mounts. That leaves too little slack in a
    // 10s budget under real CI contention (GitHub Actions shares vCPUs across parallel test
    // workers) — confirmed by reproducing this test under artificial 2-core contention locally,
    // where total test duration already reached ~10.2-10.6s. 30s gives ample headroom while
    // staying well inside the suite's 60s per-test default.
    await expect(page.getByText("NEURAL_EXECUTION_PLAN")).toBeVisible({
      timeout: 30000,
    });
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "onboarding_step_2_hardware.png"), fullPage: true });
    await page.getByRole("button", { name: "CONFIRM_ALLOCATION" }).click();

    // Step 3: Integrations Step
    await expect(page.getByText("EXTERNAL_UPLINK")).toBeVisible();
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "onboarding_step_3_integrations.png"), fullPage: true });
    await page.getByRole("button", { name: "INITIALIZE_SYSTEM" }).click();

    // Step 4: Auth Step
    await expect(page.getByText("Create Account")).toBeVisible();
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "onboarding_step_4_auth.png"), fullPage: true });
    await page.getByRole("button", { name: "Skip" }).click();

    // Verification: Onboarding completed flag set
    const completed = await page.evaluate(() =>
      localStorage.getItem("xavier_onboarding_completed"),
    );
    expect(completed).toBe("true");

    // Critical assertion: No 401 unauthorized errors occurred in console
    const unauthErrors = consoleErrors.filter((e) => e.includes("401"));
    expect(unauthErrors).toHaveLength(0);
  });

  test("Desktop Local Flow (Tauri): Deep system diagnostic scan and allocation", async ({
    page,
  }) => {
    // Raised from the 60s default: this flow drives every onboarding step including a
    // 30s-budgeted wait on the hardware step (see the timing comment on the Cloud/Browser test).
    test.setTimeout(90_000);
    await page.addInitScript(() => {
      (window as any).__TAURI_INTERNALS__ = {
        invoke: async (cmd: string, args: any) => {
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
      localStorage.removeItem("xavier_onboarding_completed");
    });

    await page.goto("/");

    // Step 0: Welcome Step
    await expect(page.getByText("INITIALIZING XAVIER_")).toBeVisible();
    await page.getByRole("button", { name: /BEGIN_SCAN/i }).click();

    // Step 1: System Scan
    await expect(page.getByText("SYSTEM_DIAGNOSTICS")).toBeVisible();
    await expect(page.getByText("> Initiating deep system scan...")).toBeVisible();

    // Step 2: Hardware Step — see the timing comment on the Cloud/Browser Flow test above for
    // why this needs a generous timeout under CI contention.
    await expect(page.getByText("NEURAL_EXECUTION_PLAN")).toBeVisible({
      timeout: 30000,
    });
    // Wait for the mock to resolve, and UI to update
    await expect(page.getByText("GPU Accleration")).toBeVisible({ timeout: 15000 });

    // CPU fallback
    await page.getByText("CPU Fallback").click();
    await page.getByRole("button", { name: "CONFIRM_ALLOCATION" }).click();

    // Step 3: Integrations Step
    await expect(page.getByText("EXTERNAL_UPLINK")).toBeVisible();
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "tauri_step_3_integrations.png"), fullPage: true });
    await page.getByRole("button", { name: "INITIALIZE_SYSTEM" }).click();

    // Step 4: Auth Step
    await expect(page.getByText("Create Account")).toBeVisible();
    await page.screenshot({ path: path.join(ARTIFACT_DIR, "tauri_step_4_auth.png"), fullPage: true });
    await page.getByRole("button", { name: "Skip" }).click();

    await expect
      .poll(
        async () =>
          await page.evaluate(() =>
            localStorage.getItem("xavier_onboarding_completed"),
          ),
      )
      .toBe("true");
  });


    test("Web Cloud Domain: automatically bypasses onboarding flow without hardware diagnostics", async ({ page }) => {
    test.setTimeout(60_000);
    const consoleErrors: string[] = [];
    page.on("console", (msg) => {
      if (msg.type() === "error") {
        consoleErrors.push(msg.text());
      }
    });

    // Navigate with a cloud environment trigger (hash starts with #/session)
    // We use about:blank first to force a full document load, as the beforeEach block
    // leaves us at "/" where the 2FA interstitial state is already initialized.
    // A hash-only navigation would not re-run the useState initializer that checks for #/session.
    await page.goto("about:blank");
    await page.goto("/#/session?cloud_domain_test=1");

    // Wait for the app to be fully loaded first to avoid a false positive in the negative hidden check.
    await expect(page.locator("#root")).toBeVisible();
    // Assert that 'INITIALIZING XAVIER_' is never rendered (i.e. onboarding is bypassed)
    await expect(page.getByText('INITIALIZING XAVIER_')).toBeHidden();

    // Assert that TopStatusBar or main dashboard layout is immediately visible
    await expect(page.getByTitle('Abrir Maloca (ops workspace)')).toBeVisible({ timeout: 10000 });

    const unauthErrors = consoleErrors.filter((e) => e.includes("401"));
    expect(unauthErrors).toHaveLength(0);
    const criticalErrors = consoleErrors.filter(e => !e.includes("404"));
    expect(criticalErrors).toHaveLength(0);
  });

  test("Magic Link Session Hash: verifies token against /auth/status before persisting session", async ({ page }) => {
    test.setTimeout(60_000);
    await page.route("**/auth/status", async (route) => {
      if (route.request().method() === "OPTIONS") {
        await route.fulfill({ status: 204 });
        return;
      }
      const authHeader = route.request().headers()["authorization"] ?? "";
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
        await route.fulfill({ status: 401, contentType: "application/json", body: JSON.stringify({ error: "unauthorized" }) });
      }
    });

    await page.goto("about:blank");
    await page.goto("/#/session?token=swal_sess_test_123&email=user@swal.network&tenant=swal");

    // Assert that 'INITIALIZING XAVIER_' is skipped only after /auth/status succeeds
    await expect(page.getByText('INITIALIZING XAVIER_')).toBeHidden();

    // The refresh token is stored bound to the origin that issued it: {origin, token}.
    await expect
      .poll(async () =>
        page.evaluate(() => {
          const raw = sessionStorage.getItem("xavier.rt");
          if (!raw) return null;
          try {
            const parsed = JSON.parse(raw) as { origin?: string; token?: string };
            return parsed.origin === window.location.origin ? parsed.token ?? null : `wrong-origin:${parsed.origin}`;
          } catch {
            return `unbound:${raw}`;
          }
        }),
      )
      .toBe("swal_sess_test_123");

    // Assert that window.location.hash is cleaned or updated to remove sensitive query parameters
    const hash = await page.evaluate(() => window.location.hash);
    expect(hash).not.toContain("token=swal_sess_test_123");
  });

  test("Magic Link Session Hash: rejects unverified token when /auth/status returns 401", async ({ page }) => {
    test.setTimeout(60_000);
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
    await page.goto("/#/session?token=swal_sess_forged_999&email=attacker@evil.local&tenant=evil");

    // Unverified session token must never persist into sessionStorage or onboarding flags
    await expect
      .poll(async () => page.evaluate(() => sessionStorage.getItem("xavier.rt")))
      .toBeNull();
    const onboardingCompleted = await page.evaluate(() =>
      localStorage.getItem("xavier_onboarding_completed"),
    );
    expect(onboardingCompleted).toBeNull();
  });
});
