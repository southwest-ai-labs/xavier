import { afterEach, describe, expect, it, vi } from "vitest";
import {
  ApiClient,
  bindTokenOrigin,
  getEffectiveApiOrigin,
} from "../src/api/client";
import {
  buildColabLaunchUrl,
  launchColabTrainingBundle,
  verifyArtifactSha256,
} from "../src/features/training-studio/colabDriveClient";
import {
  buildPkceAuthorizationUrl,
  createOAuthState,
  createPkcePair,
  exchangePkceAuthorizationCode,
  GOOGLE_OAUTH_TOKEN_ENDPOINT,
  parsePkceRedirect,
  PKCE_PENDING_STORAGE_KEY,
  resolveStudioOAuthAvailability,
  storePendingPkce,
  takePendingPkce,
  type StorageLike,
} from "../src/features/training-studio/oauthPkce";
import { isP3GateReady, parseP3AuditReport } from "../src/features/training-studio/p3Report";
import {
  type ImportedArtifactManifest,
  type P3AuditSummary,
  REQUIRED_DRIVE_OAUTH_SCOPE,
  type StudioJobDraft,
} from "../src/features/training-studio/types";

const CLEAN_AUDIT: P3AuditSummary = {
  privacy_level: "P3",
  total_scanned: 100,
  included_records: 95,
  excluded_records_secret_scope: 2,
  excluded_records_no_consent: 1,
  excluded_records_revoked: 1,
  excluded_records_secret_leak: 1,
  total_redactions: 14,
  secrets_remaining: 0,
  passed: true,
};

const SAMPLE_JOB: StudioJobDraft = {
  runId: "run-20261214-01",
  namespace: "app/xavier/default",
  target: "custom_embedding_onnx",
  baseModel: "google/embeddinggemma",
  expertName: "swal_embed_768",
  gpuProfile: "auto_detect",
  epochs: 3,
  learningRate: 2e-5,
  loraRank: 16,
  embeddingDim: 768,
};

const VALID_CLIENT_ID =
  "123456789012-abcdefghijklmnopqrstuvwxyz012345.apps.googleusercontent.com";

/** Independent base64url oracle (Buffer) so the assertion does not reuse the module code. */
function oracleBase64Url(bytes: Uint8Array): string {
  return Buffer.from(bytes).toString("base64url");
}

function memoryStorage(seed: Record<string, string> = {}): StorageLike & {
  readonly data: Map<string, string>;
} {
  const data = new Map<string, string>(Object.entries(seed));
  return {
    data,
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => {
      data.set(key, value);
    },
    removeItem: (key: string) => {
      data.delete(key);
    },
  };
}

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("Xavier Training Studio — Colab 1-Click & P3 Gate", () => {
  it("rejects broad OAuth scopes and requires minimal drive.file scope", async () => {
    await expect(
      launchColabTrainingBundle({
        auth: {
          accessToken: "ya29.mock_access_token_123456",
          grantedScopes: ["https://www.googleapis.com/auth/drive"],
        },
        job: SAMPLE_JOB,
        p3Audit: CLEAN_AUDIT,
        trainJsonl: "{}",
        notebookJson: "{}",
      }),
    ).rejects.toThrow(/drive\.file/);
  });

  it("blocks upload when P3 audit has remaining secrets", async () => {
    await expect(
      launchColabTrainingBundle({
        auth: {
          accessToken: "ya29.mock_access_token_123456",
          grantedScopes: [REQUIRED_DRIVE_OAUTH_SCOPE],
        },
        job: SAMPLE_JOB,
        p3Audit: { ...CLEAN_AUDIT, secrets_remaining: 1 },
        trainJsonl: "{}",
        notebookJson: "{}",
      }),
    ).rejects.toThrow(/Privacy Level P3/);
  });

  it("uploads sanitized bundle and returns official Colab launch URL", async () => {
    let seq = 0;
    const fakeFetch: typeof fetch = async () => {
      seq += 1;
      return new Response(JSON.stringify({ id: `driveFileId_00000${seq}` }), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    };

    const res = await launchColabTrainingBundle({
      auth: {
        accessToken: "ya29.mock_access_token_123456",
        grantedScopes: [REQUIRED_DRIVE_OAUTH_SCOPE],
      },
      job: SAMPLE_JOB,
      p3Audit: CLEAN_AUDIT,
      trainJsonl: '{"instruction":"a","output":"b"}\n',
      notebookJson: '{"nbformat":4,"cells":[]}',
      fetchImpl: fakeFetch,
    });

    expect(res.uploadedFiles).toHaveLength(3);
    expect(res.colabLaunchUrl).toBe(buildColabLaunchUrl(res.notebookFileId));
    expect(res.colabLaunchUrl.startsWith("https://colab.research.google.com/drive/")).toBe(true);
  });

  it("verifies imported artifact SHA-256 and fails closed on tampering", async () => {
    const bytes = new TextEncoder().encode("onnx-binary-weights-sample");
    const goodDigest = Array.from(
      new Uint8Array(await globalThis.crypto.subtle.digest("SHA-256", bytes)),
    )
      .map((b) => b.toString(16).padStart(2, "0"))
      .join("");

    const manifest: ImportedArtifactManifest = {
      run_id: SAMPLE_JOB.runId,
      target: "custom_embedding_onnx",
      filename: "swal_embed_768.onnx",
      sha256_hex: goodDigest,
      byte_size: bytes.byteLength,
      embedding_dim: 768,
      gpu_detected: "NVIDIA A100-SXM4-40GB",
      final_train_loss: 0.089,
    };

    const ok = await verifyArtifactSha256(manifest, bytes);
    expect(ok.valid).toBe(true);

    const tampered = new Uint8Array(bytes);
    tampered[0] = (tampered[0]! ^ 0xff) & 0xff;
    const fail = await verifyArtifactSha256(manifest, tampered);
    expect(fail.valid).toBe(false);
  });
});

describe("Training Studio — Google OAuth PKCE (public client, drive.file only)", () => {
  it("stays honestly unavailable when VITE_GOOGLE_OAUTH_CLIENT_ID is absent", () => {
    const result = resolveStudioOAuthAvailability({
      env: {},
      locationHref: "https://panel.example.org/",
      isSecureContext: true,
    });
    expect(result.available).toBe(false);
    if (!result.available) {
      expect(result.reason).toMatch(/VITE_GOOGLE_OAUTH_CLIENT_ID/);
      expect(result.reason).toMatch(/no está configurada/);
    }
  });

  it("rejects a client id that is not a Google web client id", () => {
    const result = resolveStudioOAuthAvailability({
      env: { VITE_GOOGLE_OAUTH_CLIENT_ID: "not-a-google-client" },
      locationHref: "https://panel.example.org/",
      isSecureContext: true,
    });
    expect(result.available).toBe(false);
    if (!result.available) expect(result.reason).toMatch(/formato de cliente OAuth/);
  });

  it("rejects plain http on a non-localhost origin", () => {
    const result = resolveStudioOAuthAvailability({
      env: { VITE_GOOGLE_OAUTH_CLIENT_ID: VALID_CLIENT_ID },
      locationHref: "http://panel.example.org/studio",
      isSecureContext: true,
    });
    expect(result.available).toBe(false);
  });

  it("rejects a non-secure context where WebCrypto PKCE is unavailable", () => {
    const result = resolveStudioOAuthAvailability({
      env: { VITE_GOOGLE_OAUTH_CLIENT_ID: VALID_CLIENT_ID },
      locationHref: "https://panel.example.org/studio",
      isSecureContext: false,
    });
    expect(result.available).toBe(false);
    if (!result.available) expect(result.reason).toMatch(/isSecureContext/);
  });

  it("derives the redirect_uri from origin+path (never the query or hash)", () => {
    const result = resolveStudioOAuthAvailability({
      env: { VITE_GOOGLE_OAUTH_CLIENT_ID: VALID_CLIENT_ID },
      locationHref: "https://panel.example.org/panel/index.html?tab=studio#/studio",
      isSecureContext: true,
    });
    expect(result).toEqual({
      available: true,
      clientId: VALID_CLIENT_ID,
      redirectUri: "https://panel.example.org/panel/index.html",
    });
  });

  it("builds an S256 verifier/challenge pair matching an independent base64url oracle", async () => {
    const randomBytes = new Uint8Array(32).fill(7);
    const pair = await createPkcePair(randomBytes);

    expect(pair.verifier).toMatch(/^[A-Za-z0-9\-._~]{43}$/);
    expect(pair.verifier).toBe(oracleBase64Url(randomBytes));
    expect(pair.challenge).toMatch(/^[A-Za-z0-9_-]{43}$/);

    const expectedDigest = new Uint8Array(
      await globalThis.crypto.subtle.digest(
        "SHA-256",
        new TextEncoder().encode(pair.verifier),
      ),
    );
    expect(pair.challenge).toBe(oracleBase64Url(expectedDigest));
  });

  it("refuses fewer than 32 random bytes for the verifier", async () => {
    await expect(createPkcePair(new Uint8Array(16))).rejects.toThrow(/32 bytes/);
  });

  it("produces a 22 char base64url state", () => {
    const state = createOAuthState(new Uint8Array(16).fill(1));
    expect(state).toMatch(/^[A-Za-z0-9_-]{22}$/);
    expect(state).toBe(oracleBase64Url(new Uint8Array(16).fill(1)));
  });

  it("requests exactly the minimal drive.file scope and never a client secret", async () => {
    const pair = await createPkcePair(new Uint8Array(32).fill(3));
    const url = new URL(
      buildPkceAuthorizationUrl({
        clientId: VALID_CLIENT_ID,
        redirectUri: "https://panel.example.org/",
        challenge: pair.challenge,
        state: "abcdefghijklmnopqrst",
      }),
    );

    expect(url.origin + url.pathname).toBe("https://accounts.google.com/o/oauth2/v2/auth");
    expect(url.searchParams.get("scope")).toBe(REQUIRED_DRIVE_OAUTH_SCOPE);
    expect(url.searchParams.get("scope")).not.toContain("auth/drive ");
    expect(url.searchParams.get("response_type")).toBe("code");
    expect(url.searchParams.get("code_challenge_method")).toBe("S256");
    expect(url.searchParams.get("code_challenge")).toBe(pair.challenge);
    expect(url.searchParams.get("state")).toBe("abcdefghijklmnopqrst");
    expect(url.searchParams.get("redirect_uri")).toBe("https://panel.example.org/");
    expect(url.search).not.toContain("client_secret");
  });

  it("rejects a tampered challenge or a short state before redirecting", async () => {
    await expect(
      Promise.resolve().then(() =>
        buildPkceAuthorizationUrl({
          clientId: VALID_CLIENT_ID,
          redirectUri: "https://panel.example.org/",
          challenge: "too-short",
          state: "abcdefghijklmnopqrst",
        }),
      ),
    ).rejects.toThrow(/code_challenge/);

    const pair = await createPkcePair(new Uint8Array(32).fill(3));
    await expect(
      Promise.resolve().then(() =>
        buildPkceAuthorizationUrl({
          clientId: VALID_CLIENT_ID,
          redirectUri: "https://panel.example.org/",
          challenge: pair.challenge,
          state: "short",
        }),
      ),
    ).rejects.toThrow(/state de OAuth/);
  });

  it("aborts the redirect on a state mismatch (CSRF) or a Google error", () => {
    expect(() =>
      parsePkceRedirect("?code=abc123&state=other", "abcdefghijklmnopqrst"),
    ).toThrow(/CSRF/);
    expect(() =>
      parsePkceRedirect("?error=access_denied&error_description=user+denied", "s"),
    ).toThrow(/access_denied/);
    expect(() => parsePkceRedirect("?state=abcdefghijklmnopqrst", "abcdefghijklmnopqrst")).toThrow(
      /code/,
    );
    expect(parsePkceRedirect("?code=abc123&state=st4te", "st4te")).toEqual({
      code: "abc123",
      state: "st4te",
    });
  });

  it("exchanges the code without a client secret and keeps only drive.file", async () => {
    const verifier = oracleBase64Url(new Uint8Array(32).fill(9));
    const calls: Array<{ url: string; init?: RequestInit }> = [];
    const fakeFetch: typeof fetch = async (input, init) => {
      calls.push({ url: String(input), init });
      return new Response(
        JSON.stringify({
          access_token: "ya29.real_looking_access_token_value",
          expires_in: 3599,
          scope: REQUIRED_DRIVE_OAUTH_SCOPE,
          token_type: "Bearer",
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );
    };

    const result = await exchangePkceAuthorizationCode({
      clientId: VALID_CLIENT_ID,
      code: "4/0AX4XfWh",
      codeVerifier: verifier,
      redirectUri: "https://panel.example.org/",
      fetchImpl: fakeFetch,
    });

    expect(calls).toHaveLength(1);
    expect(calls[0]!.url).toBe(GOOGLE_OAUTH_TOKEN_ENDPOINT);
    expect(calls[0]!.init?.method).toBe("POST");
    expect(calls[0]!.init?.credentials).toBe("omit");
    const sentBody = String(calls[0]!.init?.body);
    expect(sentBody).toContain("grant_type=authorization_code");
    expect(sentBody).toContain(`code_verifier=${verifier}`);
    expect(sentBody).not.toContain("client_secret");
    expect(result.accessToken).toBe("ya29.real_looking_access_token_value");
    expect(result.grantedScopes).toEqual([REQUIRED_DRIVE_OAUTH_SCOPE]);
    expect(result.expiresInSeconds).toBe(3599);
  });

  it("discards a token that lacks the minimal drive.file scope", async () => {
    const fakeFetch: typeof fetch = async () =>
      new Response(
        JSON.stringify({
          access_token: "ya29.real_looking_access_token_value",
          expires_in: 3599,
          scope: "https://www.googleapis.com/auth/drive",
        }),
        { status: 200, headers: { "Content-Type": "application/json" } },
      );

    await expect(
      exchangePkceAuthorizationCode({
        clientId: VALID_CLIENT_ID,
        code: "4/0AX4XfWh",
        codeVerifier: oracleBase64Url(new Uint8Array(32).fill(9)),
        redirectUri: "https://panel.example.org/",
        fetchImpl: fakeFetch,
      }),
    ).rejects.toThrow(/scope mínimo/);
  });

  it("fails closed when Google rejects the code exchange", async () => {
    const fakeFetch: typeof fetch = async () => new Response("invalid_grant", { status: 400 });
    await expect(
      exchangePkceAuthorizationCode({
        clientId: VALID_CLIENT_ID,
        code: "4/0AX4XfWh",
        codeVerifier: oracleBase64Url(new Uint8Array(32).fill(9)),
        redirectUri: "https://panel.example.org/",
        fetchImpl: fakeFetch,
      }),
    ).rejects.toThrow(/HTTP 400/);
  });
});

describe("Training Studio — PKCE pending state storage", () => {
  it("roundtrips the verifier once and then forgets it", () => {
    const storage = memoryStorage();
    const pending = { verifier: "v".repeat(43), state: "s".repeat(22), createdAt: 1000 };
    expect(storePendingPkce(pending, storage)).toBe(true);
    expect(takePendingPkce(1000, storage)).toEqual(pending);
    expect(storage.data.has(PKCE_PENDING_STORAGE_KEY)).toBe(false);
    expect(takePendingPkce(1000, storage)).toBeNull();
  });

  it("drops an expired pending verifier", () => {
    const storage = memoryStorage();
    storePendingPkce({ verifier: "v".repeat(43), state: "s".repeat(22), createdAt: 1000 }, storage);
    expect(takePendingPkce(1000 + 11 * 60 * 1000, storage)).toBeNull();
  });

  it("drops a malformed pending payload", () => {
    const storage = memoryStorage({ [PKCE_PENDING_STORAGE_KEY]: '{"state":"x"}' });
    expect(takePendingPkce(Date.now(), storage)).toBeNull();
  });
});

describe("Training Studio — Rust P3 report validation (fail closed)", () => {
  it("accepts the privacy_p3.rs shape and exposes the real numbers", () => {
    expect(parseP3AuditReport(CLEAN_AUDIT)).toEqual(CLEAN_AUDIT);
    expect(isP3GateReady(CLEAN_AUDIT)).toBe(true);
  });

  it("rejects a payload that is not a P3 report", () => {
    expect(() => parseP3AuditReport("<html>proxy error</html>")).toThrow(/objeto JSON/);
    expect(() => parseP3AuditReport(null)).toThrow(/objeto JSON/);
    expect(() => parseP3AuditReport({ ...CLEAN_AUDIT, privacy_level: "P2" })).toThrow(
      /privacy_level/,
    );
  });

  it("rejects missing, negative or fractional counters instead of defaulting them", () => {
    const { included_records: _omitted, ...withoutIncluded } = CLEAN_AUDIT;
    expect(() => parseP3AuditReport(withoutIncluded)).toThrow(/included_records/);
    expect(() => parseP3AuditReport({ ...CLEAN_AUDIT, total_scanned: -1 })).toThrow(
      /total_scanned/,
    );
    expect(() => parseP3AuditReport({ ...CLEAN_AUDIT, total_redactions: 1.5 })).toThrow(
      /total_redactions/,
    );
  });

  it("rejects self-contradicting reports", () => {
    expect(() =>
      parseP3AuditReport({ ...CLEAN_AUDIT, secrets_remaining: 2, passed: true }),
    ).toThrow(/secrets_remaining/);
    expect(() =>
      parseP3AuditReport({ ...CLEAN_AUDIT, included_records: 0, passed: true }),
    ).toThrow(/0 registros incluidos/);
    expect(() =>
      parseP3AuditReport({ ...CLEAN_AUDIT, included_records: 100, total_scanned: 10 }),
    ).toThrow(/incoherente|supera/);
  });

  it("keeps the gate closed for a legitimately failed audit", () => {
    const failed = parseP3AuditReport({ ...CLEAN_AUDIT, passed: false, secrets_remaining: 1 });
    expect(failed.passed).toBe(false);
    expect(isP3GateReady(failed)).toBe(false);
    expect(isP3GateReady(null)).toBe(false);
  });
});

describe("Training Studio — authenticated panel client for POST /v1/studio/audit-p3", () => {
  it("calls the real route with the session token and the namespace body", async () => {
    const seen: Array<{ url: string; init?: RequestInit }> = [];
    vi.stubGlobal("fetch", async (input: RequestInfo | URL, init?: RequestInit) => {
      seen.push({ url: String(input), init });
      return new Response(JSON.stringify(CLEAN_AUDIT), {
        status: 200,
        headers: { "Content-Type": "application/json" },
      });
    });

    bindTokenOrigin("session-token-abc", getEffectiveApiOrigin());
    const client = new ApiClient("session-token-abc");
    const payload = await client.auditTrainingStudioP3("app/xavier/default");

    expect(seen).toHaveLength(1);
    expect(seen[0]!.url).toBe("/v1/studio/audit-p3");
    expect(seen[0]!.init?.method).toBe("POST");
    expect(JSON.parse(String(seen[0]!.init?.body))).toEqual({
      namespace: "app/xavier/default",
    });
    const headers = seen[0]!.init?.headers as Record<string, string>;
    expect(headers["X-Xavier-Token"]).toBe("session-token-abc");
    expect(parseP3AuditReport(payload)).toEqual(CLEAN_AUDIT);
  });

  it("refuses an empty namespace without calling the node", async () => {
    const fetchSpy = vi.fn();
    vi.stubGlobal("fetch", fetchSpy);
    const client = new ApiClient("session-token-abc");
    await expect(client.auditTrainingStudioP3("   ")).rejects.toThrow(/Namespace vacío/);
    expect(fetchSpy).not.toHaveBeenCalled();
  });

  it("reports the route as unavailable instead of inventing a report on 404", async () => {
    vi.stubGlobal("fetch", async () => new Response("", { status: 404 }));
    const client = new ApiClient("session-token-abc");
    await expect(client.auditTrainingStudioP3("app/xavier/default")).rejects.toThrow(
      /POST \/v1\/studio\/audit-p3 no devolvió un reporte P3/,
    );
  });

  it("does not treat a non-P3 JSON payload as a passed audit", async () => {
    vi.stubGlobal(
      "fetch",
      async () =>
        new Response(JSON.stringify({ status: "ok" }), {
          status: 200,
          headers: { "Content-Type": "application/json" },
        }),
    );
    const client = new ApiClient("session-token-abc");
    const payload = await client.auditTrainingStudioP3("app/xavier/default");
    expect(() => parseP3AuditReport(payload)).toThrow(/privacy_level/);
  });
});

import { parsePreparedBundle } from "../src/features/training-studio/prepareBundle";

it("checks the run, namespace and JSONL digest before approval", async () => {
  const train_jsonl = "{}\n";
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(train_jsonl));
  const data = {
    train_jsonl, notebook: JSON.stringify({ nbformat: 4, cells: [] }),
    manifest: {
      schema_version: "xavier-studio-bundle/1",
      job: { run_id: "run-1", namespace: "app/demo" },
      drive_folder_path: "Xavier-Studio/run-1",
      p3_audit: { ...CLEAN_AUDIT, total_scanned: 6, included_records: 1 },
      train_jsonl_sha256: Array.from(new Uint8Array(digest), b => b.toString(16).padStart(2, "0")).join(""),
    },
  };
  await expect(parsePreparedBundle(data, "run-1", "app/demo")).resolves.toBeDefined();
  await expect(parsePreparedBundle(data, "run-2", "app/demo")).rejects.toThrow();
  await expect(parsePreparedBundle(data, "run-1", "app/other")).rejects.toThrow();
  await expect(parsePreparedBundle({ ...data, train_jsonl: "altered" }, "run-1", "app/demo")).rejects.toThrow();
});
