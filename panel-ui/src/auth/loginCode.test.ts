import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { getEffectiveApiOrigin } from "../api/client";
import { useAuthStore } from "./AuthProvider";

const RT_KEY = "xavier.rt";
const boundRt = (token: string) =>
	JSON.stringify({ origin: getEffectiveApiOrigin(), token });
const okBody = {
	user: { id: "u1", email: "a@b.c" },
	access_token: "jwt",
	refresh_token: "rt1",
	requires_2fa: false,
};

const reset = () =>
	useAuthStore.setState({
		user: null,
		token: null,
		accessToken: null,
		refreshToken: null,
		isAuthenticated: false,
	});

describe("auth store with login codes", () => {
	beforeEach(() => {
		sessionStorage.clear();
		reset();
	});
	afterEach(() => vi.unstubAllGlobals());

	it("loginWithCode success stores session and persists only the refresh token", async () => {
		const f = vi.fn().mockResolvedValue(new Response(JSON.stringify(okBody)));
		vi.stubGlobal("fetch", f);
		await useAuthStore.getState().loginWithCode("a@b.c", "123456");
		expect(String(f.mock.calls[0][0])).toContain("/auth/exchange");
		expect(JSON.parse(f.mock.calls[0][1].body)).toEqual({
			email: "a@b.c",
			code: "123456",
		});
		expect(useAuthStore.getState().isAuthenticated).toBe(true);
		const stored = JSON.parse(sessionStorage.getItem(RT_KEY) ?? "{}");
		expect(stored.token).toBe("rt1");
		expect(typeof stored.origin).toBe("string");
		expect(stored.origin.length).toBeGreaterThan(0);
		expect(JSON.stringify({ ...sessionStorage })).not.toContain("jwt");
	});

	it("loginWithCode 401 throws invalid_code and stores nothing", async () => {
		vi.stubGlobal(
			"fetch",
			vi
				.fn()
				.mockResolvedValue(
					new Response('{"error":"invalid_code"}', { status: 401 }),
				),
		);
		await expect(
			useAuthStore.getState().loginWithCode("a@b.c", "000000"),
		).rejects.toMatchObject({ code: "invalid_code" });
		expect(useAuthStore.getState().isAuthenticated).toBe(false);
		expect(sessionStorage.getItem(RT_KEY)).toBeNull();
	});

	it("refreshSession reads the stored token, rotates it, and clears on failure", async () => {
		sessionStorage.setItem(RT_KEY, boundRt("old"));
		const f = vi
			.fn()
			.mockResolvedValueOnce(
				new Response(
					JSON.stringify({ access_token: "j2", refresh_token: "new" }),
				),
			)
			.mockResolvedValueOnce(new Response("", { status: 401 }));
		vi.stubGlobal("fetch", f);
		await useAuthStore.getState().refreshSession();
		expect(JSON.parse(f.mock.calls[0][1].body).refresh_token).toBe("old");
		expect(JSON.parse(sessionStorage.getItem(RT_KEY) ?? "{}").token).toBe(
			"new",
		);
		await useAuthStore.getState().refreshSession();
		expect(sessionStorage.getItem(RT_KEY)).toBeNull();
		expect(useAuthStore.getState().isAuthenticated).toBe(false);
	});

	it("logout removes the stored refresh token", async () => {
		sessionStorage.setItem(RT_KEY, boundRt("rt"));
		vi.stubGlobal("fetch", vi.fn().mockResolvedValue(new Response("")));
		await useAuthStore.getState().logout();
		expect(sessionStorage.getItem(RT_KEY)).toBeNull();
	});
});
