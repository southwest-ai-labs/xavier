import { webcrypto } from "node:crypto";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
	DEFAULT_XAVIER_PRF_SALT,
	deriveHardwareSeedWithPrf,
	getGenesisEndpoint,
	getOrCreateNodeIdentity,
	getSavedNodeSession,
	isWebAuthnPrfSupported,
	performNodeLogin,
	sendNodeHeartbeat,
} from "../src/auth/nodeIdentity";
import { resolveAuthorizedTokenForOrigin } from "../src/api/client";
import {
	deriveHardwareSeedWithPrf as deriveFromBridge,
	isWebAuthnPrfSupported as isSupportedFromBridge,
} from "../src/auth/webauthnPrf";

function hexToBytes(hex: string): Uint8Array {
	const out = new Uint8Array(hex.length / 2);
	for (let i = 0; i < out.length; i++) {
		out[i] = Number.parseInt(hex.slice(i * 2, i * 2 + 2), 16);
	}
	return out;
}

function bytesToHex(bytes: Uint8Array): string {
	return Array.from(bytes)
		.map((b) => b.toString(16).padStart(2, "0"))
		.join("");
}

/**
 * Deterministic 32-byte PRF output simulator keyed by credential secret + eval.first salt.
 */
async function simulateHardwarePrf(
	secret: string,
	salt: Uint8Array,
): Promise<ArrayBuffer> {
	const input = new Uint8Array(secret.length + salt.length);
	for (let i = 0; i < secret.length; i++) {
		input[i] = secret.charCodeAt(i);
	}
	input.set(salt, secret.length);
	return webcrypto.subtle.digest("SHA-256", input);
}

describe("WebAuthn PRF Hardware Bridge & Node Identity", () => {
	const originalPublicKeyCredential = window.PublicKeyCredential;
	const originalCredentialsDescriptor = Object.getOwnPropertyDescriptor(
		navigator,
		"credentials",
	);
	const originalFetch = global.fetch;

	beforeEach(() => {
		vi.restoreAllMocks();
		localStorage.clear();
		sessionStorage.clear();
		// Ensure WebCrypto Ed25519 + SHA-256 are available in jsdom
		if (!globalThis.crypto?.subtle) {
			Object.defineProperty(globalThis, "crypto", {
				value: webcrypto,
				configurable: true,
			});
		}
	});

	afterEach(() => {
		if (originalPublicKeyCredential === undefined) {
			delete (window as unknown as Record<string, unknown>).PublicKeyCredential;
		} else {
			Object.defineProperty(window, "PublicKeyCredential", {
				value: originalPublicKeyCredential,
				configurable: true,
				writable: true,
			});
		}

		if (originalCredentialsDescriptor) {
			Object.defineProperty(
				navigator,
				"credentials",
				originalCredentialsDescriptor,
			);
		} else {
			delete (navigator as unknown as Record<string, unknown>).credentials;
		}

		global.fetch = originalFetch;
	});

	function setMockWebAuthnEnvironment(opts: {
		hasPublicKeyCredential?: boolean;
		hasCredentialsContainer?: boolean;
		getClientCapabilities?: () => Promise<Record<string, unknown>>;
		get?: (options?: CredentialRequestOptions) => Promise<Credential | null>;
		create?: (
			options?: CredentialCreationOptions,
		) => Promise<Credential | null>;
	}) {
		if (opts.hasPublicKeyCredential === false) {
			delete (window as unknown as Record<string, unknown>).PublicKeyCredential;
		} else {
			const mockPublicKeyCredential: {
				getClientCapabilities?: () => Promise<Record<string, unknown>>;
			} = {};
			if (opts.getClientCapabilities) {
				mockPublicKeyCredential.getClientCapabilities =
					opts.getClientCapabilities;
			}
			Object.defineProperty(window, "PublicKeyCredential", {
				value: mockPublicKeyCredential,
				configurable: true,
				writable: true,
			});
		}

		if (opts.hasCredentialsContainer === false) {
			Object.defineProperty(navigator, "credentials", {
				value: undefined,
				configurable: true,
			});
		} else {
			Object.defineProperty(navigator, "credentials", {
				value: {
					get: opts.get ?? vi.fn(),
					create: opts.create ?? vi.fn(),
				},
				configurable: true,
			});
		}
	}

	describe("isWebAuthnPrfSupported()", () => {
		it("re-exports identical bridge helpers from nodeIdentity", () => {
			expect(isWebAuthnPrfSupported).toBe(isSupportedFromBridge);
			expect(deriveHardwareSeedWithPrf).toBe(deriveFromBridge);
			expect(DEFAULT_XAVIER_PRF_SALT).toBeInstanceOf(Uint8Array);
			expect(DEFAULT_XAVIER_PRF_SALT).toHaveLength(32);
		});

		it("returns false when PublicKeyCredential is undefined", async () => {
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: false,
				hasCredentialsContainer: true,
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(false);
		});

		it("returns false when navigator.credentials is unavailable", async () => {
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: false,
				getClientCapabilities: async () => ({
					prf: true,
					userVerifyingPlatformAuthenticator: true,
				}),
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(false);
		});

		it("returns true when platform authenticator & getClientCapabilities report prf: true", async () => {
			const getClientCapabilities = vi.fn().mockResolvedValue({
				userVerifyingPlatformAuthenticator: true,
				conditionalGet: true,
				prf: true,
			});
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: true,
				getClientCapabilities,
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(true);
			expect(getClientCapabilities).toHaveBeenCalledTimes(1);
		});

		it("returns false when getClientCapabilities reports prf: false or omits prf", async () => {
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: true,
				getClientCapabilities: async () => ({
					userVerifyingPlatformAuthenticator: true,
					prf: false,
				}),
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(false);

			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: true,
				getClientCapabilities: async () => ({}),
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(false);
		});

		it("returns false when getClientCapabilities throws/rejects", async () => {
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: true,
				getClientCapabilities: async () => {
					throw new Error("Capabilities query failed");
				},
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(false);
		});

		it("returns true when PublicKeyCredential exists without getClientCapabilities", async () => {
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: true,
			});

			await expect(isWebAuthnPrfSupported()).resolves.toBe(true);
		});
	});

	describe("deriveHardwareSeedWithPrf()", () => {
		it("returns null immediately when WebAuthn PRF is unsupported", async () => {
			const getSpy = vi.fn();
			const createSpy = vi.fn();
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: true,
				hasCredentialsContainer: true,
				getClientCapabilities: async () => ({ prf: false }),
				get: getSpy,
				create: createSpy,
			});

			const result = await deriveHardwareSeedWithPrf();
			expect(result).toBeNull();
			expect(getSpy).not.toHaveBeenCalled();
			expect(createSpy).not.toHaveBeenCalled();
		});

		it("derives a deterministic 32-byte seed for the same salt across calls", async () => {
			const getMock = vi.fn(async (options?: CredentialRequestOptions) => {
				const prfSalt = (
					options?.publicKey?.extensions as {
						prf?: { eval?: { first: Uint8Array } };
					}
				)?.prf?.eval?.first;
				expect(prfSalt).toBeInstanceOf(Uint8Array);
				const firstBuf = await simulateHardwarePrf(
					"hw-enclave-secret-v1",
					prfSalt as Uint8Array,
				);
				return {
					id: "cred-prf-01",
					rawId: new Uint8Array([0x01, 0x02, 0x03]).buffer,
					getClientExtensionResults: () => ({
						prf: {
							enabled: true,
							results: { first: firstBuf },
						},
					}),
				} as unknown as Credential;
			});

			setMockWebAuthnEnvironment({
				getClientCapabilities: async () => ({ prf: true }),
				get: getMock,
			});

			const first = await deriveHardwareSeedWithPrf(
				undefined,
				DEFAULT_XAVIER_PRF_SALT,
			);
			const second = await deriveHardwareSeedWithPrf(
				undefined,
				DEFAULT_XAVIER_PRF_SALT,
			);

			expect(first).not.toBeNull();
			expect(second).not.toBeNull();
			expect(first?.seed).toBeInstanceOf(Uint8Array);
			expect(first?.seed).toHaveLength(32);
			expect(second?.seed).toHaveLength(32);
			expect(bytesToHex(first?.seed ?? new Uint8Array())).toBe(
				bytesToHex(second?.seed ?? new Uint8Array()),
			);
			expect(first?.credentialId).toBe("cred-prf-01");

			// Distinct salt yields distinct 32-byte deterministic seed
			const altSalt = new Uint8Array(32).fill(0xab);
			const third = await deriveHardwareSeedWithPrf(undefined, altSalt);
			expect(third?.seed).toHaveLength(32);
			expect(bytesToHex(third?.seed ?? new Uint8Array())).not.toBe(
				bytesToHex(first?.seed ?? new Uint8Array()),
			);
		});

		it("targets allowCredentials when credentialId hex is provided", async () => {
			const getMock = vi.fn(async (options?: CredentialRequestOptions) => {
				expect(options?.publicKey?.allowCredentials).toHaveLength(1);
				const descriptor = options?.publicKey?.allowCredentials?.[0];
				expect(descriptor?.type).toBe("public-key");
				expect(bytesToHex(new Uint8Array(descriptor?.id as ArrayBuffer))).toBe(
					"deadbeef",
				);

				const firstBuf = await simulateHardwarePrf(
					"specific-cred",
					DEFAULT_XAVIER_PRF_SALT,
				);
				return {
					id: "",
					rawId: new Uint8Array([0xde, 0xad, 0xbe, 0xef]).buffer,
					getClientExtensionResults: () => ({
						prf: { results: { first: firstBuf } },
					}),
				} as unknown as Credential;
			});

			setMockWebAuthnEnvironment({
				getClientCapabilities: async () => ({ prf: true }),
				get: getMock,
			});

			const result = await deriveHardwareSeedWithPrf("deadbeef");
			expect(result).not.toBeNull();
			expect(result?.seed).toHaveLength(32);
			expect(result?.credentialId).toBe("deadbeef");
			expect(getMock).toHaveBeenCalledTimes(1);
		});

		it("falls back to navigator.credentials.create() when assertion get() rejects", async () => {
			const getMock = vi
				.fn()
				.mockRejectedValue(
					new DOMException("No credentials", "NotAllowedError"),
				);

			const createMock = vi.fn(async (options?: CredentialCreationOptions) => {
				expect(options?.publicKey?.rp.name).toBe("Xavier Sovereign Mesh Node");
				expect(options?.publicKey?.pubKeyCredParams).toEqual([
					{ alg: -7, type: "public-key" },
					{ alg: -257, type: "public-key" },
				]);
				const firstBuf = await simulateHardwarePrf(
					"newly-created-cred",
					DEFAULT_XAVIER_PRF_SALT,
				);
				return {
					id: "",
					rawId: new Uint8Array([0xca, 0xfe, 0xba, 0xbe]).buffer,
					getClientExtensionResults: () => ({
						prf: { enabled: true, results: { first: firstBuf } },
					}),
				} as unknown as Credential;
			});

			setMockWebAuthnEnvironment({
				getClientCapabilities: async () => ({ prf: true }),
				get: getMock,
				create: createMock,
			});

			const result = await deriveHardwareSeedWithPrf();
			expect(getMock).toHaveBeenCalledTimes(1);
			expect(createMock).toHaveBeenCalledTimes(1);
			expect(result).not.toBeNull();
			expect(result?.seed).toHaveLength(32);
			expect(result?.credentialId).toBe("cafebabe");
		});

		it("returns null gracefully when user cancels or authenticator rejects both get and create", async () => {
			const warnSpy = vi.spyOn(console, "warn").mockImplementation(() => {});
			const notAllowed = new DOMException(
				"The operation either timed out or was not allowed.",
				"NotAllowedError",
			);

			setMockWebAuthnEnvironment({
				getClientCapabilities: async () => ({ prf: true }),
				get: vi.fn().mockRejectedValue(notAllowed),
				create: vi.fn().mockRejectedValue(notAllowed),
			});

			const result = await deriveHardwareSeedWithPrf();
			expect(result).toBeNull();
			expect(warnSpy).toHaveBeenCalledTimes(1);
		});

		it("returns null when authenticator returns a credential without prf.results.first", async () => {
			setMockWebAuthnEnvironment({
				getClientCapabilities: async () => ({ prf: true }),
				get: vi.fn().mockResolvedValue({
					id: "cred-no-prf",
					rawId: new Uint8Array([1, 2]).buffer,
					getClientExtensionResults: () => ({ prf: { enabled: false } }),
				}),
				create: vi.fn().mockResolvedValue({
					id: "cred-no-prf-create",
					rawId: new Uint8Array([3, 4]).buffer,
					getClientExtensionResults: () => ({}),
				}),
			});

			await expect(deriveHardwareSeedWithPrf()).resolves.toBeNull();
		});
	});

	describe("getOrCreateNodeIdentity() & SWAL Mesh Ed25519 Protocol", () => {
		it("creates a persistent software Ed25519 identity when hardware PRF fails or is bypassed", async () => {
			// Simulate unsupported/rejected hardware PRF first
			setMockWebAuthnEnvironment({
				hasPublicKeyCredential: false,
				hasCredentialsContainer: false,
			});
			await expect(deriveHardwareSeedWithPrf()).resolves.toBeNull();

			// Software Ed25519 fallback succeeds
			const first = await getOrCreateNodeIdentity();
			expect(first.identity.nodeId).toMatch(/^node_[a-f0-9]{16}$/);
			expect(first.identity.publicKeyHex).toMatch(/^[a-f0-9]{64}$/);
			expect(first.identity.createdAt).toBeGreaterThan(0);
			expect(first.privateKey.algorithm.name).toBe("Ed25519");
			expect(first.publicKey.algorithm.name).toBe("Ed25519");

			// Verify nodeId equals `node_${sha256(rawPublicKey).slice(0, 16)}`
			const rawPub = new Uint8Array(
				await crypto.subtle.exportKey("raw", first.publicKey),
			);
			expect(bytesToHex(rawPub)).toBe(first.identity.publicKeyHex);
			const expectedDigest = new Uint8Array(
				await crypto.subtle.digest("SHA-256", rawPub),
			);
			expect(first.identity.nodeId).toBe(
				`node_${bytesToHex(expectedDigest).slice(0, 16)}`,
			);

			// Calling again reuses the persisted JWK pair from localStorage
			const storedRaw = localStorage.getItem("swal_node_keypair_v1");
			expect(storedRaw).toBeTruthy();

			const second = await getOrCreateNodeIdentity();
			expect(second.identity).toEqual(first.identity);
			expect(second.privateKey.extractable).toBe(false);
		});

		it("recovers cleanly by regenerating identity if stored keypair JSON is corrupted", async () => {
			localStorage.setItem("swal_node_keypair_v1", "{corrupted-json");

			const recovered = await getOrCreateNodeIdentity();
			expect(recovered.identity.nodeId).toMatch(/^node_[a-f0-9]{16}$/);
			expect(recovered.identity.publicKeyHex).toHaveLength(64);
			expect(() =>
				JSON.parse(localStorage.getItem("swal_node_keypair_v1") || ""),
			).not.toThrow();
		});

		it("produces Ed25519 keys compatible with WebCrypto sign/verify", async () => {
			const { privateKey, publicKey } = await getOrCreateNodeIdentity();
			const payload = new TextEncoder().encode("swal-node-auth-probe-v1");
			const signature = await crypto.subtle.sign(
				"Ed25519",
				privateKey,
				payload,
			);

			const isValid = await crypto.subtle.verify(
				"Ed25519",
				publicKey,
				signature,
				payload,
			);
			expect(isValid).toBe(true);

			const tampered = new TextEncoder().encode("swal-node-auth-probe-v2");
			const isTamperedValid = await crypto.subtle.verify(
				"Ed25519",
				publicKey,
				signature,
				tampered,
			);
			expect(isTamperedValid).toBe(false);
		});

		it("executes performNodeLogin() with valid Ed25519 signature over canonical nonce payload", async () => {
			const { identity, publicKey } = await getOrCreateNodeIdentity();
			const challengePayload = {
				ok: true,
				challenge_id: "chg-unit-001",
				nonce_hex: "0123456789abcdef0123456789abcdef",
				issued_at: 1700000000,
				expires_at: 1700000060,
				domain: "swal-mesh-signed-nonce-v1",
			};

			let capturedVerifyBody: {
				challenge_id: string;
				node_id: string;
				public_key_hex: string;
				signature_hex: string;
			} | null = null;
			const fetchCalls: Array<{ url: string; init?: RequestInit }> = [];

			global.fetch = vi.fn(async (input, init) => {
				const url = String(input);
				fetchCalls.push({ url, init });
				if (url.endsWith("/v1/auth/challenge")) {
					return new Response(JSON.stringify(challengePayload), {
						status: 200,
						headers: { "Content-Type": "application/json" },
					});
				}
				if (url.endsWith("/v1/auth/verify")) {
					capturedVerifyBody = JSON.parse(String(init?.body));
					return new Response(
						JSON.stringify({
							ok: true,
							token: "stub-session",
							node_id: identity.nodeId,
							karma: 10,
							genesis_node: "xavier-cloud.swal.network",
							genesis_status: "connected",
						}),
						{
							status: 200,
							headers: { "Content-Type": "application/json" },
						},
					);
				}
				throw new Error(`Unexpected fetch URL: ${url}`);
			}) as typeof fetch;

			const session = await performNodeLogin();

			expect(fetchCalls).toHaveLength(2);
			for (const call of fetchCalls) {
				expect(call.init?.redirect).toBe("error");
			}
			expect(session.nodeId).toBe(identity.nodeId);
			expect(session.token).toBe("stub-session");
			expect(session.karma).toBe(10);
			expect(session.genesisStatus).toBe("connected");
			const saved = getSavedNodeSession();
			expect(saved).toEqual({
				nodeId: session.nodeId,
				issuingOrigin: "https://xavier-cloud.swal.network",
				karma: session.karma,
				genesisNode: session.genesisNode,
				genesisStatus: session.genesisStatus,
				connectedAt: session.connectedAt,
			});
			expect(saved as Record<string, unknown>).not.toHaveProperty("token");

			expect(capturedVerifyBody).not.toBeNull();
			expect(capturedVerifyBody?.challenge_id).toBe(
				challengePayload.challenge_id,
			);
			expect(capturedVerifyBody?.node_id).toBe(identity.nodeId);
			expect(capturedVerifyBody?.public_key_hex).toBe(identity.publicKeyHex);

			// Verify cryptographic signature against the canonical payload
			const canonical = `swal-mesh-signed-nonce-v1|${challengePayload.challenge_id}|${challengePayload.nonce_hex}|${challengePayload.issued_at}|${challengePayload.expires_at}|${identity.nodeId}`;
			const verified = await crypto.subtle.verify(
				"Ed25519",
				publicKey,
				hexToBytes(capturedVerifyBody?.signature_hex ?? ""),
				new TextEncoder().encode(canonical),
			);
			expect(verified).toBe(true);
		});

		it("surfaces Genesis Node challenge and verification failures cleanly", async () => {
			global.fetch = vi.fn(async () => {
				return new Response("Service Unavailable", { status: 503 });
			}) as typeof fetch;

			await expect(performNodeLogin()).rejects.toThrow("HTTP 503");

			global.fetch = vi.fn(async (input) => {
				const url = String(input);
				if (url.endsWith("/v1/auth/challenge")) {
					return new Response(
						JSON.stringify({
							ok: true,
							challenge_id: "chg-2",
							nonce_hex: "abcd",
							issued_at: 10,
							expires_at: 70,
							domain: "swal-mesh-signed-nonce-v1",
						}),
						{ status: 200 },
					);
				}
				return new Response(
					JSON.stringify({ message: "Invalid node signature" }),
					{ status: 401 },
				);
			}) as typeof fetch;

			await expect(performNodeLogin()).rejects.toThrow(
				"Invalid node signature",
			);
		});

		it("handles getGenesisEndpoint(), getSavedNodeSession(), and sendNodeHeartbeat()", async () => {
			expect(getGenesisEndpoint()).toBe("https://xavier-cloud.swal.network");
			expect(getSavedNodeSession()).toBeNull();

			localStorage.setItem("swal_node_session_v1", "{bad-json");
			expect(getSavedNodeSession()).toBeNull();
			localStorage.removeItem("swal_node_session_v1");

			await expect(sendNodeHeartbeat()).resolves.toEqual({
				karma: 0,
				ok: false,
			});

			localStorage.setItem(
				"swal_node_session_v1",
				JSON.stringify({
					nodeId: "node_0123456789abcdef",
					token: "swal_sess_hb",
					issuingOrigin: "https://xavier-cloud.swal.network",
					karma: 10,
					genesisNode: "xavier-cloud.swal.network",
					genesisStatus: "connected",
					connectedAt: 1700000000000,
				}),
			);

			global.fetch = vi.fn(async (_input, init) => {
				expect(init?.headers).toMatchObject({
					Authorization: "Bearer swal_sess_hb",
				});
				return new Response(JSON.stringify({ karma: 15 }), { status: 200 });
			}) as typeof fetch;

			await expect(sendNodeHeartbeat()).resolves.toEqual({
				karma: 15,
				ok: true,
			});
			expect(getSavedNodeSession()?.karma).toBe(15);
		});

		it("M4: heartbeats use the stored issuing origin, never the current endpoint", async () => {
			localStorage.setItem(
				"swal_node_session_v1",
				JSON.stringify({
					nodeId: "node_m4_origin",
					token: "swal_sess_m4_origin_token",
					issuingOrigin: "https://issuer-a.example",
					karma: 4,
					genesisNode: "issuer-a.example",
					genesisStatus: "connected",
					connectedAt: 1700000000000,
				}),
			);
			const calls: Array<{ url: string; init?: RequestInit }> = [];
			global.fetch = vi.fn(async (input, init) => {
				calls.push({ url: String(input), init });
				return new Response(JSON.stringify({ karma: 9 }), { status: 200 });
			}) as typeof fetch;

			await expect(sendNodeHeartbeat()).resolves.toEqual({
				karma: 9,
				ok: true,
			});
			expect(calls).toHaveLength(1);
			expect(calls[0]?.url).toBe(
				"https://issuer-a.example/v1/mesh/heartbeat",
			);
			const headers = new Headers(calls[0]?.init?.headers as HeadersInit);
			expect(headers.get("Authorization")).toBe(
				"Bearer swal_sess_m4_origin_token",
			);
			expect(
				resolveAuthorizedTokenForOrigin(
					"https://issuer-a.example",
					"swal_sess_m4_origin_token",
				),
			).toBe("swal_sess_m4_origin_token");
			expect(
				resolveAuthorizedTokenForOrigin(
					"https://xavier-cloud.swal.network",
					"swal_sess_m4_origin_token",
				),
			).toBe("");
		});

		it("M4: legacy node session without an issuing origin is not sent", async () => {
			localStorage.setItem(
				"swal_node_session_v1",
				JSON.stringify({
					nodeId: "node_m4_legacy",
					token: "swal_sess_m4_legacy_token",
					karma: 4,
					genesisNode: "xavier-cloud.swal.network",
					genesisStatus: "connected",
					connectedAt: 1700000000000,
				}),
			);
			const fetchMock = vi.fn(async () =>
				new Response(JSON.stringify({ karma: 9 }), { status: 200 }),
			);
			global.fetch = fetchMock as unknown as typeof fetch;

			await expect(sendNodeHeartbeat()).resolves.toEqual({
				karma: 0,
				ok: false,
			});
			expect(fetchMock).not.toHaveBeenCalled();
		});
	});
});
