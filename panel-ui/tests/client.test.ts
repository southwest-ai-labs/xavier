import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import {
  ApiClient,
  RateLimitError,
  bindTokenOrigin,
  getApiUrl,
  getApiBaseUrl,
  getEffectiveApiOrigin,
  normalizeApiBaseUrl,
  getRemoteUrl,
  setRemoteUrl,
  parseRateLimitRemaining,
  parseRetryAfter,
} from "../src/api/client";

describe("Rate limiting helpers", () => {
  it("parses Retry-After values correctly", () => {
    expect(parseRetryAfter(null)).toBeNull();
    expect(parseRetryAfter("")).toBeNull();
    expect(parseRetryAfter("30")).toBe(30);
    expect(parseRetryAfter("12.4")).toBe(13);

    const futureDate = new Date(Date.now() + 10000).toUTCString();
    const parsedDateDiff = parseRetryAfter(futureDate);
    expect(parsedDateDiff).toBeGreaterThanOrEqual(9);
    expect(parsedDateDiff).toBeLessThanOrEqual(11);

    const pastDate = new Date(Date.now() - 5000).toUTCString();
    expect(parseRetryAfter(pastDate)).toBe(1);
  });

  it("parses X-RateLimit-Remaining values correctly", () => {
    expect(parseRateLimitRemaining(null)).toBeNull();
    expect(parseRateLimitRemaining("")).toBeNull();
    expect(parseRateLimitRemaining("invalid")).toBeNull();
    expect(parseRateLimitRemaining("42")).toBe(42);
    expect(parseRateLimitRemaining("0")).toBe(0);
  });
});

describe("ApiClient unit tests", () => {
  const globalFetch = global.fetch;

  beforeEach(() => {
    vi.clearAllMocks();
    localStorage.clear();
  });

  afterEach(() => {
    global.fetch = globalFetch;
    localStorage.clear();
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    delete (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__;
    vi.unstubAllEnvs();
  });

  it("resolves getApiUrl correctly in web and Tauri environments", () => {
    expect(getApiUrl("/v1/test")).toBe("/v1/test");

    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    expect(getApiUrl("/v1/test")).toBe("http://127.0.0.1:8006/v1/test");

    (window as unknown as Record<string, unknown>).__XAVIER_API_BASE__ =
      "http://127.0.0.1:9123/";
    expect(getApiUrl("/v1/test")).toBe("http://127.0.0.1:9123/v1/test");
  });

  it("supports a build-time VITE_XAVIER_API_URL for remote/Android clients", () => {
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    vi.stubEnv("VITE_XAVIER_API_URL", "https://remote.example:8443/");
    expect(getApiUrl("/v1/memories")).toBe(
      "https://remote.example:8443/v1/memories",
    );
    expect(getApiUrl("v1/memories")).toBe(
      "https://remote.example:8443/v1/memories",
    );
    expect(getApiBaseUrl()).toBe("https://remote.example:8443");

    // The operator runtime setting overrides the build-time default.
    setRemoteUrl("https://10.0.0.5:8006");
    expect(getApiUrl("/health")).toBe("https://10.0.0.5:8006/health");
    setRemoteUrl(null);
    expect(getApiUrl("/health")).toBe("https://remote.example:8443/health");
  });

  it("rejects invalid or unsafe base URLs and falls back fail-closed", () => {
    expect(normalizeApiBaseUrl("")).toBe("");
    expect(normalizeApiBaseUrl("javascript:alert(1)")).toBe("");
    expect(normalizeApiBaseUrl("ftp://host:8006")).toBe("");
    expect(normalizeApiBaseUrl("https://user:pass@host:8006")).toBe("");
    expect(normalizeApiBaseUrl("https://host:8006/?x=1")).toBe("");
    expect(normalizeApiBaseUrl(" https://host:8006/base/ ")).toBe(
      "https://host:8006/base",
    );
    // Plaintext http:// is only allowed on loopback; remote servers must use https.
    expect(normalizeApiBaseUrl("http://10.0.0.5:8006")).toBe("");
    expect(normalizeApiBaseUrl("http://example.com:8006")).toBe("");
    expect(normalizeApiBaseUrl("http://user:pass@127.0.0.1:8006")).toBe("");
    expect(normalizeApiBaseUrl("http://127.0.0.1:8006")).toBe(
      "http://127.0.0.1:8006",
    );
    expect(normalizeApiBaseUrl("http://localhost:8006")).toBe(
      "http://localhost:8006",
    );
    expect(normalizeApiBaseUrl("http://[::1]:8006")).toBe("http://[::1]:8006");
    expect(normalizeApiBaseUrl("https://xavier.example.com:8443")).toBe(
      "https://xavier.example.com:8443",
    );

    vi.stubEnv("VITE_XAVIER_API_URL", "javascript:alert(1)");
    expect(getApiBaseUrl()).toBe("");
    expect(getApiUrl("/v1/test")).toBe("/v1/test");

    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    expect(getApiUrl("/v1/test")).toBe("http://127.0.0.1:8006/v1/test");

    localStorage.setItem("xavier_remote_url", "not-a-url");
    expect(getApiUrl("/v1/test")).toBe("http://127.0.0.1:8006/v1/test");
  });

  it("resolves getApiUrl with remote URL when xavier_remote_url is set in localStorage", () => {
    expect(getApiUrl("/v1/memories")).toBe("/v1/memories");

    setRemoteUrl("https://node.swal.local:8006/");
    expect(getRemoteUrl()).toBe("https://node.swal.local:8006/");
    expect(getApiUrl("/v1/memories")).toBe("https://node.swal.local:8006/v1/memories");
    expect(getApiUrl("v1/memories")).toBe("https://node.swal.local:8006/v1/memories");

    setRemoteUrl(null);
    expect(getRemoteUrl()).toBe("");
    expect(getApiUrl("/v1/memories")).toBe("/v1/memories");
  });

  it("never sends a token issued for a previous server origin to the new server", async () => {
    setRemoteUrl("https://server-a.example");
    let calls = 0;
    global.fetch = vi.fn().mockImplementation(async () => {
      calls += 1;
      return {
        ok: true,
        json: vi.fn().mockResolvedValue({ status: "ok", providers: [] }),
      };
    });

    bindTokenOrigin("token-issued-for-server-a", "https://server-a.example");
    const client = new ApiClient("token-issued-for-server-a");
    await client.getProvidersConfig();
    let sent = (global.fetch as ReturnType<typeof vi.fn>).mock.calls[0][1].headers as Record<string, string>;
    expect(sent["X-Xavier-Token"]).toBe("token-issued-for-server-a");

    // Switching servers must clear the old token: the next request carries no
    // X-Xavier-Token header at all (it requires re-authentication).
    setRemoteUrl("https://server-b.example");
    await client.getProvidersConfig();
    sent = (global.fetch as ReturnType<typeof vi.fn>).mock.calls[1][1].headers as Record<string, string>;
    expect(sent["X-Xavier-Token"]).toBeUndefined();
    expect(calls).toBe(2);

    // Subsequent requests stay unauthenticated until a new token is bound.
    await client.getProvidersConfig();
    sent = (global.fetch as ReturnType<typeof vi.fn>).mock.calls[2][1].headers as Record<string, string>;
    expect(sent["X-Xavier-Token"]).toBeUndefined();
    setRemoteUrl(null);
  });

  it("throws an error when HTTP fetch response is not ok", async () => {
    global.fetch = vi.fn().mockResolvedValue({
      ok: false,
      text: vi.fn().mockResolvedValue("Unauthorized access"),
    });

    const client = new ApiClient("bad-token");
    await expect(client.getProvidersConfig()).rejects.toThrow("Unauthorized access");
  });

  it("fetches and updates providers config", async () => {
    const mockProviders = [{ provider: "openai", model: "gpt-4o" }];
    global.fetch = vi.fn()
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue({ providers: mockProviders }),
      })
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue({ status: "ok", message: "updated" }),
      })
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue({ status: "ok", message: "tested" }),
      });

    const client = new ApiClient("test-token");
    const getRes = await client.getProvidersConfig();
    expect(getRes).toEqual({ providers: mockProviders });

    const updateRes = await client.updateProvidersConfig(mockProviders);
    expect(updateRes).toEqual({ status: "ok", message: "updated" });

    const testRes = await client.testProvider("openai");
    expect(testRes).toEqual({ status: "ok", message: "tested" });
  });

  it("fetches system scan and quota", async () => {
    const mockScan = { version: "1.0", os: "linux", arch: "x64", providers: [], workspace_id: "w1", memory_backend: "sqlite" };
    const mockQuota = [{ provider: "openai", used_hourly: 10, used_today: 100, used_weekly: 500, used_monthly: 2000, weekly_quota: 5000, cache_hits: 5, rate_limited_until: null, last_update: "2026-08-28" }];

    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockScan) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockQuota) });

    const client = new ApiClient("test-token");
    expect(await client.systemScan()).toEqual(mockScan);
    expect(await client.getProvidersQuota()).toEqual(mockQuota);
  });

  it("performs memory search and memory addition", async () => {
    const mockMemories = [{ id: "1", content: "test memory", kind: "note" }];
    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockMemories) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockMemories[0]) });

    const client = new ApiClient("test-token");
    const searchRes = await client.searchMemories("query", "note", 10);
    expect(searchRes).toEqual(mockMemories);
    expect(global.fetch).toHaveBeenCalledWith(
      expect.stringContaining("/memory/search"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ query: "query", limit: 10 }),
      })
    );

    const addRes = await client.addMemory("new content");
    expect(addRes).toEqual(mockMemories[0]);
    expect(global.fetch).toHaveBeenCalledWith(
      expect.stringContaining("/memory/add"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          content: "new content",
          metadata: { kind: "note", priority: "medium", source: "panel-ui" }
        })
      })
    );
  });

  it("fetches agents, cloud node, updates cloud node, and data commons", async () => {
    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue([{ id: "a1", name: "Agent1" }]) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ url: "http://cloud", token: "ctok", instance_id: "inst1" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ enabled: true, consent_given: true }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok" }) });

    const client = new ApiClient("test-token");

    const agents = await client.getAgents();
    expect(agents).toEqual([{ id: "a1", name: "Agent1" }]);
    expect(global.fetch).toHaveBeenCalledWith(
      expect.stringContaining("/agents"),
      expect.anything()
    );

    const cloudNode = await client.getCloudNode();
    expect(cloudNode.data.url).toBe("http://cloud");

    const updateCloud = await client.updateCloudNode({ url: "u", token: "t", instance_id: "i" });
    expect(updateCloud).toEqual({ status: "ok" });

    const dataCommons = await client.getDataCommons();
    expect(dataCommons.data).toEqual({ enabled: true, consent_given: true });

    const optIn = await client.optInDataCommons({ enabled: true, consent_given: true });
    expect(optIn).toEqual({ status: "ok" });
  });

  it("handles cloud node null fallback values", async () => {
    global.fetch = vi.fn().mockResolvedValueOnce({
      ok: true,
      json: vi.fn().mockResolvedValue({ url: null, token: null, instance_id: null }),
    });

    const client = new ApiClient("test-token");
    const cloudNode = await client.getCloudNode();
    expect(cloudNode.data).toEqual({
      url: "",
      token: "",
      instance_id: "",
      sync_interval_ms: 300000,
      auto_heartbeat: true,
    });
  });

  it("handles mesh status, peer pairing, pairing code, ACL update, and peer removal", async () => {
    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "online", peers: [] }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok", node_id: "n1" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ code: "123456" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok" }) });

    const client = new ApiClient("test-token");

    expect(await client.getMeshStatus()).toEqual({ status: "online", peers: [] });
    expect(await client.pairPeer("123456")).toEqual({ status: "ok", node_id: "n1" });
    expect(await client.generatePairingCode("http://ep")).toEqual({ code: "123456" });
    expect(await client.updatePeerAcl("n1", "peer" as any, "user" as any)).toEqual({ status: "ok" });
    expect(await client.removePeer("n1")).toEqual({ status: "ok" });
  });

  it("handles secret leases and audit history", async () => {
    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue([]) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue([]) });

    const client = new ApiClient("test-token");

    expect(await client.getLeases()).toEqual([]);
    expect(await client.revokeLease("lease-tok")).toEqual({ status: "ok" });
    expect(await client.getLeaseHistory()).toEqual([]);
  });

  it("handles Ollama models and active configuration", async () => {
    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ models: ["llama3"] }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "success" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ llm: "llama3" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ ok: true }) });

    const client = new ApiClient("test-token");

    expect(await client.getOllamaModels()).toEqual({ models: ["llama3"] });
    expect(await client.pullOllamaModel("llama3")).toEqual({ status: "success" });
    expect(await client.getOllamaActive()).toEqual({ llm: "llama3" });
    expect(await client.setOllamaActive("llama3", "llm")).toEqual({ ok: true });
  });

  it("handles offline models and config management", async () => {
    const mockOfflineConfig = { local_model_dirs: ["/models"], auto_start_last_model: true };
    const mockOfflineModels = { models: [{ name: "m1", path: "/models/m1", size_bytes: 1000, quantization: "q4" }] };
    const mockOfflineStatus = { gpu_detected: true, gpu_vendor: "nvidia", vram_mb: 8192, engine_status: "running", active_model: "m1", port: 8080 };

    global.fetch = vi.fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockOfflineConfig) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok", message: "updated" }) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockOfflineModels) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(mockOfflineStatus) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue({ status: "ok", message: "done", filename: "m1", path: "/p" }) });

    const client = new ApiClient("test-token");

    expect(await client.getOfflineConfig()).toEqual(mockOfflineConfig);
    expect(await client.updateOfflineConfig(mockOfflineConfig)).toEqual({ status: "ok", message: "updated" });
    expect(await client.getOfflineModels()).toEqual(mockOfflineModels);
    expect(await client.getOfflineStatus()).toEqual(mockOfflineStatus);
    expect(await client.downloadOfflineModel("http://url/m1")).toEqual({ status: "ok", message: "done", filename: "m1", path: "/p" });
  });

  it("handles 429 rate limit responses and emits custom event", async () => {
    const mockHeaders = new Headers({
      "Retry-After": "10",
      "X-RateLimit-Remaining": "0",
    });

    global.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 429,
      headers: mockHeaders,
      text: vi.fn().mockResolvedValue("Rate limit exceeded for tests"),
    });

    const eventListener = vi.fn();
    window.addEventListener("xavier-rate-limit", eventListener);

    const client = new ApiClient("test-token");

    let thrownErr: unknown;
    try {
      await client.getProvidersConfig();
    } catch (e) {
      thrownErr = e;
    }

    expect(thrownErr).toBeInstanceOf(RateLimitError);
    const rlErr = thrownErr as RateLimitError;
    expect(rlErr.status).toBe(429);
    expect(rlErr.retryAfterSeconds).toBe(10);
    expect(rlErr.remaining).toBe(0);
    expect(rlErr.message).toBe("Rate limit exceeded for tests");

    expect(eventListener).toHaveBeenCalledTimes(1);
    const eventDetail = (eventListener.mock.calls[0][0] as CustomEvent).detail;
    expect(eventDetail).toEqual({
      message: "Rate limit exceeded for tests",
      retryAfterSeconds: 10,
      remaining: 0,
      type: "rate-limit",
    });

    window.removeEventListener("xavier-rate-limit", eventListener);
  });

  it("handles background polling requests on 429 without throwing unhandled rejections", async () => {
    const mockHeaders = new Headers({
      "Retry-After": "1",
      "X-RateLimit-Remaining": "0",
    });

    global.fetch = vi.fn().mockResolvedValue({
      ok: false,
      status: 429,
      headers: mockHeaders,
      text: vi.fn().mockResolvedValue("Background rate limit"),
    });

    const client = new ApiClient("test-token");
    // Explicitly call with isBackground: true option via private fetch or custom background options
    const result = await (client as any).fetch("/v1/system/scan", {
      isBackground: true,
      maxRetries: 0,
    });

    expect(result).toBeNull();
  });

  it("fetches code sidecar status and installs code sidecar", async () => {
    const mockStatus = {
      available: true,
      path: "/usr/local/bin/colby-sidecar",
      version: "0.8.0",
      engine: "colby",
    };
    const mockInstallRes = {
      status: "ok",
      path: "/usr/local/bin/colby-sidecar",
    };

    global.fetch = vi.fn()
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue(mockStatus),
      })
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue(mockInstallRes),
      })
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue(mockInstallRes),
      });

    bindTokenOrigin("test-token", getEffectiveApiOrigin());
    const client = new ApiClient("test-token");

    const statusRes = await client.getCodeSidecarStatus();
    expect(statusRes).toEqual(mockStatus);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/code/sidecar/status"),
      expect.objectContaining({
        headers: expect.objectContaining({
          "X-Xavier-Token": "test-token",
        }),
      })
    );

    const installDefaultRes = await client.installCodeSidecar();
    expect(installDefaultRes).toEqual(mockInstallRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/code/sidecar/install"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ from_source: false }),
        headers: expect.objectContaining({
          "X-Xavier-Token": "test-token",
        }),
      })
    );

    const installSourceRes = await client.installCodeSidecar(true);
    expect(installSourceRes).toEqual(mockInstallRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/code/sidecar/install"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ from_source: true }),
      })
    );
  });

  it("switches active provider with optional strategy", async () => {
    const mockSwitchRes = {
      success: true,
      previous: "openai",
      new: "anthropic",
      strategy: "default",
      timestamp: "2026-12-28T00:00:00Z",
    };

    global.fetch = vi
      .fn()
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue(mockSwitchRes),
      })
      .mockResolvedValueOnce({
        ok: true,
        json: vi.fn().mockResolvedValue({
          ...mockSwitchRes,
          strategy: "cost_optimized",
        }),
      });

    bindTokenOrigin("test-token", getEffectiveApiOrigin());
    const client = new ApiClient("test-token");

    expect(await client.switchProvider("anthropic")).toEqual(mockSwitchRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/v1/providers/switch"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({ provider: "anthropic" }),
      }),
    );

    expect(await client.switchProvider("anthropic", "cost_optimized")).toEqual({
      ...mockSwitchRes,
      strategy: "cost_optimized",
    });
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/v1/providers/switch"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify({
          provider: "anthropic",
          strategy: "cost_optimized",
        }),
      }),
    );
  });

  it("lists, creates, rotates, and revokes API tokens via daemon endpoints", async () => {
    const metadata = {
      id: "tok/1",
      name: "CI Operator",
      partial_hash: "xav_ci_4b1c...",
      scopes: ["read", "write"],
      expires_at: null,
      created_at: "2026-12-28T00:00:00Z",
      last_used_at: null,
    };
    const listRes = { status: "ok", tokens: [metadata] };
    const createRes = {
      status: "ok",
      token: "xav_secret_created",
      metadata,
    };
    const rotateRes = {
      status: "ok",
      token: "xav_secret_rotated",
      metadata,
    };
    const revokeRes = { status: "revoked" };

    global.fetch = vi
      .fn()
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(listRes) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(createRes) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(rotateRes) })
      .mockResolvedValueOnce({ ok: true, json: vi.fn().mockResolvedValue(revokeRes) });

    bindTokenOrigin("test-token", getEffectiveApiOrigin());
    const client = new ApiClient("test-token");

    expect(await client.listApiTokens()).toEqual(listRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/security/tokens"),
      expect.objectContaining({
        headers: expect.objectContaining({ "X-Xavier-Token": "test-token" }),
      }),
    );

    const payload = { name: "CI Operator", scopes: ["read", "write"] };
    expect(await client.createApiToken(payload)).toEqual(createRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/security/tokens"),
      expect.objectContaining({
        method: "POST",
        body: JSON.stringify(payload),
      }),
    );

    expect(await client.rotateApiToken("tok/1")).toEqual(rotateRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/security/tokens/tok%2F1/rotate"),
      expect.objectContaining({ method: "POST" }),
    );

    expect(await client.revokeApiToken("tok/1")).toEqual(revokeRes);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/security/tokens/tok%2F1"),
      expect.objectContaining({ method: "DELETE" }),
    );
  });

  it("fetches messaging channel status from daemon", async () => {
    const mockStatus = {
      discord: { configured: true, active: true },
      slack: { configured: false, active: false },
      telegram: { configured: true, active: false },
      whatsapp: { configured: false, active: false },
      teams: { configured: false, active: false },
    };

    global.fetch = vi.fn().mockResolvedValueOnce({
      ok: true,
      json: vi.fn().mockResolvedValue(mockStatus),
    });

    bindTokenOrigin("test-token", getEffectiveApiOrigin());
    const client = new ApiClient("test-token");

    expect(await client.getMessagingStatus()).toEqual(mockStatus);
    expect(global.fetch).toHaveBeenCalledWith(
      getApiUrl("/v1/messaging/status"),
      expect.objectContaining({
        headers: expect.objectContaining({ "X-Xavier-Token": "test-token" }),
      }),
    );
  });
});
