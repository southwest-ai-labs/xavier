import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  bindApiToken,
  clearApiTokenBinding,
  getEffectiveApiOrigin,
  setRemoteUrl,
} from "../api/client";
import { MalocaHttpError, malocaApi, probeMarketplaceAvailable } from "./api";

const session = {
  id: "is_1",
  challenge_id: "hc_1",
  technique: "pre_mortem",
  turns: [{ role: "llm_guide", content: "Why?", timestamp: "2026-01-01T00:00:00Z" }],
  depth_score: 0,
  insights: [],
  status: "active",
  started_at: "2026-01-01T00:00:00Z",
  completed_at: null,
};

function mockFetch(body: unknown, status = 200) {
  const fn = vi.fn().mockImplementation(async () =>
    new Response(JSON.stringify(body), { status, headers: { "Content-Type": "application/json" } }),
  );
  vi.stubGlobal("fetch", fn);
  return fn;
}

describe("malocaApi prefixes and introspection contract", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => vi.unstubAllGlobals());

  it("serves legacy ops endpoints under /maloca (not /api/v1/maloca)", async () => {
    const fn = mockFetch({});
    await malocaApi.getPack();
    expect(fn.mock.calls[0][0]).toBe("/maloca/pack");
  });

  it("start posts the backend StartIntrospectionRequest to /v1/maloca", async () => {
    const fn = mockFetch({ session }, 201);
    const res = await malocaApi.startIntrospection({
      challenge_id: "hc_1",
      challenge_type: "decision",
      description: "d",
      technique: "pre_mortem",
    });
    expect(fn.mock.calls[0][0]).toBe("/v1/maloca/introspection/start");
    expect(fn.mock.calls[0][1].method).toBe("POST");
    expect(JSON.parse(fn.mock.calls[0][1].body)).toEqual({
      challenge_id: "hc_1",
      challenge_type: "decision",
      description: "d",
      technique: "pre_mortem",
    });
    expect(res.session.id).toBe("is_1");
  });

  it("turn, complete and get hit the session routes", async () => {
    const fn = mockFetch({ session });
    await malocaApi.introspectionTurn("is_1", { human_input: "x", challenge_description: "d" });
    await malocaApi.completeIntrospection("is_1");
    await malocaApi.getIntrospection("is_1");
    expect(fn.mock.calls.map((c) => c[0])).toEqual([
      "/v1/maloca/introspection/is_1/turn",
      "/v1/maloca/introspection/is_1/complete",
      "/v1/maloca/introspection/is_1",
    ]);
    expect(JSON.parse(fn.mock.calls[0][1].body)).toEqual({
      human_input: "x",
      challenge_description: "d",
    });
  });

  it("surfaces the backend { error } message", async () => {
    mockFetch({ error: "Introspection session not found" }, 404);
    await expect(malocaApi.getIntrospection("nope")).rejects.toThrow("Introspection session not found");
  });

  it("buys with the price the user saw and escapes the listing id", async () => {
    const fn = mockFetch({ listing_id: "a/b", charged_micro: 5_000_000 });
    const bought = await malocaApi.buyPack("a/b", 5_000_000);
    expect(fn.mock.calls[0][0]).toBe("/v2/marketplace/trade/a%2Fb/buy");
    expect(fn.mock.calls[0][1].method).toBe("POST");
    expect(JSON.parse(fn.mock.calls[0][1].body)).toEqual({ price_micro: 5_000_000 });
    expect(bought.charged_micro).toBe(5_000_000);
  });
});

describe("marketplace availability probe and consent scope", () => {
  beforeEach(() => {
    localStorage.clear();
    setRemoteUrl(null);
    clearApiTokenBinding();
  });
  afterEach(() => {
    vi.unstubAllGlobals();
    setRemoteUrl(null);
    clearApiTokenBinding();
  });

  it("sends the origin-bound X-Xavier-Token when checking the marketplace routes", async () => {
    bindApiToken("tok_probe", getEffectiveApiOrigin());
    const fn = mockFetch([]);
    expect(await probeMarketplaceAvailable()).toBe(true);
    expect(fn.mock.calls[0][0]).toBe("/v2/marketplace/listings");
    expect(fn.mock.calls[0][1].headers["X-Xavier-Token"]).toBe("tok_probe");
  });

  it("omits the token header when no token is stored", async () => {
    const fn = mockFetch([]);
    expect(await probeMarketplaceAvailable()).toBe(true);
    expect(fn.mock.calls[0][1].headers["X-Xavier-Token"]).toBeUndefined();
  });

  it("sends no token to a newly configured server after a remote switch", async () => {
    setRemoteUrl("https://server-a.example");
    bindApiToken("tok_origin_a", "https://server-a.example");
    // A stale legacy credential store must never be read or forwarded either.
    localStorage.setItem("auth_token", "tok_legacy_store");
    setRemoteUrl("https://server-b.example");
    const fn = mockFetch({});
    await malocaApi.getPack();
    expect(fn.mock.calls[0][0]).toBe("https://server-b.example/maloca/pack");
    expect(fn.mock.calls[0][1].headers["X-Xavier-Token"]).toBeUndefined();
    expect(JSON.stringify(fn.mock.calls[0][1].headers)).not.toContain("tok_origin_a");
    expect(JSON.stringify(fn.mock.calls[0][1].headers)).not.toContain("tok_legacy_store");
  });

  it("reports the marketplace unavailable on 404 or 401", async () => {
    mockFetch({ error: "Not Found" }, 404);
    expect(await probeMarketplaceAvailable()).toBe(false);

    mockFetch({ error: "Unauthorized" }, 401);
    expect(await probeMarketplaceAvailable()).toBe(false);
  });

  it("reports the marketplace unavailable when the request fails", async () => {
    vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("offline")));
    expect(await probeMarketplaceAvailable()).toBe(false);
  });

  it("reads consent for one node only", async () => {
    const fn = mockFetch({
      node_id: "node_1",
      state: "off",
      terms_version: "",
      consent_version: "",
      updated_at_ms: 0,
    });
    await malocaApi.getMarketplaceConsent("node_1");
    expect(fn.mock.calls[0][0]).toBe("/v2/marketplace/consent?node_id=node_1");
  });
});

describe("fetchMaloca non-JSON responses", () => {
  afterEach(() => {
    vi.unstubAllGlobals();
  });

  it("reports an HTML fallback page as a readable MalocaHttpError", async () => {
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => new Response("<!doctype html><html></html>", { status: 200, headers: { "Content-Type": "text/html" } })),
    );
    const err = await malocaApi.getPack().catch((e) => e);
    expect(err).toBeInstanceOf(MalocaHttpError);
    expect(String(err.message)).toContain("non-JSON response for /maloca/pack");
    expect(String(err.message)).not.toContain("Unexpected token");
  });
});
