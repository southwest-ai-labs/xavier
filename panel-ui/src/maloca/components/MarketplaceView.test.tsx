import "@testing-library/jest-dom/vitest";
import { afterEach, describe, expect, it, vi } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import React from "react";
import { MarketplaceView } from "./MarketplaceView";
import { MarketplaceStatusCard } from "../../components/MarketplaceStatusCard";
import MalocaView from "../MalocaView";
import {
  bindApiToken,
  clearApiTokenBinding,
  getEffectiveApiOrigin,
} from "../../api/client";

function json(body: unknown, status = 200) {
  return new Response(JSON.stringify(body), {
    status,
    headers: { "Content-Type": "application/json" },
  });
}

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  clearApiTokenBinding();
});

describe("MarketplaceView and MarketplaceStatusCard", () => {
  const mockListing = {
    id: "list_bio_1",
    seller_id: "seller_node_alpha",
    title: "Biology Exam Questions",
    description: "Curated dataset for biology",
    price_credits: 25,
    license: "cc-by-4.0",
    terms_version: "v1.0",
    created_at_ms: 1000,
    revoked_at_ms: null,
  };

  // GET /v2/marketplace/consent?node_id=... returns one record, not a list.
  const mockConsent = {
    node_id: "local-node",
    state: "shared",
    terms_version: "v1.0",
    consent_version: "v1.0",
    updated_at_ms: 2000,
  };

  const packListing = {
    ...mockListing,
    id: "pack_1",
    seller_id: "me",
    title: "Mantenimiento de motos",
    price_credits: 5_000_000,
    license: "CC-BY-4.0",
    on_chain_dataset_id: "ab",
  };
  const purchase = {
    listing_id: "pack_1",
    title: packListing.title,
    price_micro: 5_000_000,
    created_at_ms: 1,
    delivered: true,
  };
  const status = {
    network_ready: true,
    seller_id: "me",
    seller_balance_micro: 0,
    buyer_balance_micro: 9_000_000,
    can_fund: true,
    purchases: [] as unknown[],
  };

  /** Node stub: `actions` answers the POST and open calls, by path suffix. */
  function stubNode(actions: Record<string, () => Response> = {}, trade: () => object = () => status) {
    const fetchMock = vi.fn(async (url: string, _init?: RequestInit) => {
      const action = Object.entries(actions).find(([suffix]) => url.endsWith(suffix));
      if (action) return action[1]();
      if (url.endsWith("/v2/marketplace/trade")) return json(trade());
      if (url.includes("/v2/marketplace/listings")) return json([packListing, mockListing]);
      if (url.includes("/v2/marketplace/consent")) return json(mockConsent);
      return json({ error: "Not Found" }, 404);
    });
    vi.stubGlobal("fetch", fetchMock);
    return fetchMock;
  }

  /** The format of `crates/xavier-market/src/pack.rs`. */
  function packFile(jsonl: string) {
    const enc = new TextEncoder();
    const body = enc.encode(jsonl);
    const manifest = enc.encode(
      JSON.stringify({ version: 1, entries: [{ name: "memories.jsonl", sha256: "", len: body.length }] }),
    );
    const head = new Uint8Array(18);
    head.set(enc.encode("SWALPACK1\n"));
    new DataView(head.buffer).setBigUint64(10, BigInt(manifest.length));
    const bytes = new Uint8Array([...head, ...manifest, ...body]);
    const file = new File([bytes], "datos.swalpack");
    file.arrayBuffer = async () => bytes.buffer;
    return file;
  }

  it("charges only after the buyer confirms the price, then opens the pack", async () => {
    let bought = false;
    const fetchMock = stubNode(
      {
        "/trade/pack_1/buy": () => {
          bought = true;
          return json({ listing_id: "pack_1", charged_micro: 5_000_000 });
        },
        "/trade/pack_1/open": () =>
          json({ listing_id: "pack_1", content_hash: "c".repeat(64), jsonl: '{"content":"Cambio de aceite"}\n' }),
      },
      () => ({ ...status, purchases: bought ? [purchase] : [] }),
    );
    render(<MarketplaceView />);

    expect(await screen.findByText("Mantenimiento de motos")).toBeTruthy();
    // A listing without a pack on the test network cannot be bought.
    expect(screen.queryByText("Biology Exam Questions")).toBeNull();
    fireEvent.click(screen.getAllByRole("button", { name: "Comprar" })[1]);
    expect(screen.getByText(/Vas a pagar 5 tokens de prueba/)).toBeTruthy();
    expect(bought).toBe(false);

    fireEvent.click(screen.getByRole("button", { name: "Confirmar compra" }));
    expect(await screen.findByText(/Compra lista. Pagaste 5 tokens/)).toBeTruthy();
    const call = fetchMock.mock.calls.find(([url]) => url.endsWith("/buy"));
    expect(JSON.parse(call?.[1]?.body as string)).toEqual({ price_micro: 5_000_000 });

    fireEvent.click(screen.getByRole("button", { name: "Abrir" }));
    expect(await screen.findByText("Cambio de aceite")).toBeTruthy();
  });

  it("offers to finish a purchase whose delivery failed", async () => {
    let failed = false;
    stubNode(
      {
        "/trade/pack_1/buy": () => {
          failed = true;
          return json({ error: "the test network did not answer" }, 503);
        },
      },
      () => ({ ...status, purchases: failed ? [{ ...purchase, delivered: false }] : [] }),
    );
    render(<MarketplaceView />);
    await screen.findByText("Mantenimiento de motos");
    fireEvent.click(screen.getAllByRole("button", { name: "Comprar" })[1]);
    fireEvent.click(screen.getByRole("button", { name: "Confirmar compra" }));
    expect((await screen.findByRole("alert")).textContent).toMatch(/Revisa tus compras/);
    expect(await screen.findByRole("button", { name: "Terminar compra" })).toBeTruthy();
    expect(screen.queryByText(/Compra lista/)).toBeNull();
  });

  it("does not sell or buy while the test network is down", async () => {
    stubNode({}, () => ({ ...status, network_ready: false, buyer_balance_micro: null }));
    render(<MarketplaceView />);
    expect(await screen.findByText(/red de prueba no está disponible/)).toBeTruthy();
    expect(screen.getAllByRole("button", { name: "Comprar" })[1]).toBeDisabled();
  });

  it("sells the last file chosen even when an earlier one finishes loading later", async () => {
    stubNode();
    render(<MarketplaceView />);
    fireEvent.click(await screen.findByRole("button", { name: "Vender" }));
    const input = screen.getByLabelText("Archivo .swalpack");
    const slow = packFile('{"content":"Archivo viejo"}\n');
    const bytes = await slow.arrayBuffer();
    let release = () => {};
    slow.arrayBuffer = () => new Promise((resolve) => { release = () => resolve(bytes); });
    fireEvent.change(input, { target: { files: [slow] } });
    fireEvent.change(input, { target: { files: [packFile('{"content":"Archivo nuevo","taller":"Norte"}\n')] } });
    expect(await screen.findByText("Archivo nuevo")).toBeTruthy();
    // Fields other than the content are sold too, so they are shown.
    expect(screen.getByText('{"taller":"Norte"}')).toBeTruthy();
    release();
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByText("Archivo viejo")).toBeNull();
  });

  it("says so when the trade state cannot be read", async () => {
    vi.stubGlobal("fetch", vi.fn(async (url: string) =>
      url.endsWith("/trade") ? json({ error: "x" }, 500) : json(url.includes("consent") ? mockConsent : [packListing])));
    render(<MarketplaceView />);
    expect((await screen.findByRole("alert")).textContent).toMatch(/No se pudo actualizar/);
  });

  it("publishes only a readable pack that the seller previewed and authorised", async () => {
    const fetchMock = stubNode({ "/trade/packs": () => json(packListing, 201) });
    render(<MarketplaceView />);
    fireEvent.click(await screen.findByRole("button", { name: "Vender" }));
    await screen.findByText("Tus paquetes");
    const file = screen.getByLabelText("Archivo .swalpack");
    const publish = screen.getByRole("button", { name: "Cifrar y publicar" });

    fireEvent.change(file, { target: { files: [new File(["hola, esto no es un paquete"], "x.swalpack")] } });
    expect(await screen.findByRole("alert")).toBeTruthy();

    fireEvent.change(file, { target: { files: [packFile('{"content":"Cambio de llantas"}\n')] } });
    expect(await screen.findByText("Cambio de llantas")).toBeTruthy();
    fireEvent.change(screen.getByLabelText(/Título/), { target: { value: "Llantas" } });
    expect(publish).toBeDisabled();
    fireEvent.click(screen.getByRole("checkbox"));
    fireEvent.change(screen.getByLabelText(/Precio/), { target: { value: "0,0000015" } });
    expect(publish).toBeDisabled();
    fireEvent.change(screen.getByLabelText(/Precio/), { target: { value: "2,5" } });
    fireEvent.click(publish);

    expect(await screen.findByText("Paquete cifrado y publicado.")).toBeTruthy();
    const call = fetchMock.mock.calls.find(([url]) => url.endsWith("/trade/packs"));
    const body = JSON.parse(call?.[1]?.body as string);
    expect(body).toMatchObject({ title: "Llantas", price_micro: 2_500_000, consent: true });
    expect(body.license).toBe("SWAL Data License v0");
    expect(body.pack_hex.startsWith("5357414c5041434b310a")).toBe(true);
  });

  it("renders read-only status card in panel-ui with active listings and consent", async () => {
    const fetchMock = vi.fn(async (url: string) => {
      if (url.includes("/v2/marketplace/listings")) return json([mockListing]);
      if (url.includes("/v2/marketplace/consent")) return json(mockConsent);
      return json([]);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<MarketplaceStatusCard />);

    expect(await screen.findByText("Marketplace v2")).toBeTruthy();
    const activeElem = await screen.findByTestId("card-active-listings");
    expect(activeElem.textContent).toBe("1");
    expect(await screen.findByText("shared")).toBeTruthy();

    // Consent is read only for the node the card shows, never unscoped.
    const consentUrls = fetchMock.mock.calls
      .map((call) => String(call[0]))
      .filter((url) => url.includes("/v2/marketplace/consent"));
    expect(consentUrls).toEqual(["/v2/marketplace/consent?node_id=local-node"]);
  });

  it("MalocaView checks marketplace availability with the origin-bound token", async () => {
    bindApiToken("tok_maloca_test", getEffectiveApiOrigin());
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      const headers = (init?.headers ?? {}) as Record<string, string>;
      if (url.includes("/v2/marketplace/listings")) {
        // The protected route answers 401 unless the token is sent.
        return headers["X-Xavier-Token"] === "tok_maloca_test"
          ? json([mockListing])
          : json({ error: "Unauthorized" }, 401);
      }
      if (url.includes("/maloca/pack")) return json(mockPack);
      return json([]);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<MalocaView />);
    expect(await screen.findByRole("button", { name: /Marketplace/i })).toBeTruthy();
  });

  const mockPack = {
    generated_at: "2026-01-01T00:00:00Z",
    features_total: 10,
    features_draft: 2,
    gaps_zero_symbol_modules: [],
    decisions_count: 5,
    support_open: 1,
    inbox_open: 0,
  };

  it("shows the Marketplace tab once the access token is given, without reloading", async () => {
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url.includes("/maloca/pack")) return json(mockPack);
      const headers = (init?.headers ?? {}) as Record<string, string>;
      if (headers["X-Xavier-Token"] !== "tok_late") return json({ error: "Unauthorized" }, 401);
      return json(url.includes("/v2/marketplace/listings") ? [mockListing] : []);
    });
    vi.stubGlobal("fetch", fetchMock);
    render(<MalocaView />);
    fireEvent.click(await screen.findByRole("button", { name: /Support Desk/i }));
    fireEvent.change(await screen.findByLabelText("Access token"), { target: { value: "tok_late" } });
    expect(screen.queryByRole("button", { name: /Marketplace/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Save and retry" }));
    expect(await screen.findByRole("button", { name: /Marketplace/i })).toBeTruthy();
  });

  it("hides Marketplace tab in MalocaView when v2 routes return 404", async () => {
    const fetchMock = vi.fn(async (url: string) => {
      if (url.includes("/maloca/pack")) return json(mockPack);
      if (url.includes("/v2/marketplace/listings")) return json({ error: "Not Found" }, 404);
      return json([]);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<MalocaView />);
    await waitFor(() => {
      expect(screen.queryByRole("button", { name: /Marketplace/i })).toBeNull();
    });
  });

  it("shows Marketplace tab in MalocaView when v2 routes return 200", async () => {
    const fetchMock = vi.fn(async (url: string) => {
      if (url.includes("/maloca/pack")) return json(mockPack);
      if (url.includes("/v2/marketplace/listings")) return json([mockListing]);
      return json([]);
    });
    vi.stubGlobal("fetch", fetchMock);

    render(<MalocaView />);
    expect(await screen.findByRole("button", { name: /Marketplace/i })).toBeTruthy();
  });
});
