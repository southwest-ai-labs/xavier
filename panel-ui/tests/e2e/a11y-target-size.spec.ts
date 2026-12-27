import { expect, test } from "@playwright/test";

test.describe("WCAG 2.2 SC 2.5.8 target size regression", () => {
  test("password toggle buttons on #/register and #/recovery meet >=36x24px full-height minimum", async ({
    page,
  }) => {
    const pageErrors: Error[] = [];
    page.on("pageerror", (err) => pageErrors.push(err));

    await page.route("**/health", async (route) => {
      await route.fulfill({ json: { status: "online" } });
    });
    await page.route("**/auth/status", async (route) => {
      await route.fulfill({
        json: { initialized: false, authenticated: false, requires_setup: true },
      });
    });

    for (const hashRoute of ["/#/register", "/#/recovery"]) {
      await page.goto(hashRoute);

      const toggles = page.getByRole("button", { name: /Show password/i });
      await expect(toggles.first()).toBeVisible();

      const toggleCount = await toggles.count();
      expect(toggleCount).toBeGreaterThanOrEqual(2);

      for (let i = 0; i < toggleCount; i++) {
        const toggle = toggles.nth(i);
        const box = await toggle.boundingBox();
        expect(box).not.toBeNull();
        expect(box!.width).toBeGreaterThanOrEqual(36);
        expect(box!.height).toBeGreaterThanOrEqual(36);
      }
    }

    expect(pageErrors).toEqual([]);
  });
});
