import "@testing-library/jest-dom/vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { MediaOverview } from "../api";
import { MediaShareView } from "./MediaShareView";

const contract = {
  id: "c1", file_id: "f1", device_id: "d1", name: "Playa.mp4", mime: "video/mp4",
  size: 20, state: "active" as const, expires_ms: 2_000_000_000_000, requested: false,
};
let state: MediaOverview;
let calls: { url: string; method: string; body: unknown }[];
let refuse: { path: string; status: number; message: string } | null;

beforeEach(() => {
  calls = [];
  refuse = null;
  state = {
    files: [{ id: "f1", name: "Playa.mp4", mime: "video/mp4", size: 20, ready: true }],
    devices: [{ id: "d1", name: "Samsung" }],
    contracts: [contract],
    part_size: 8,
  };
  vi.stubGlobal("confirm", vi.fn(() => true));
  vi.stubGlobal("fetch", vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
    const url = new URL(String(input), "http://localhost").pathname;
    const method = init?.method ?? "GET";
    calls.push({ url, method, body: init?.body });
    const reply = (body: unknown, status = 200) =>
      new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
    if (refuse && url.endsWith(refuse.path)) return reply({ message: refuse.message }, refuse.status);
    if (url === "/v2/media") return reply(state);
    if (url.endsWith("/files")) return reply({ id: "f2", part_size: 8 });
    if (url.endsWith("/code")) return reply({ code: "abc123" });
    return reply({ status: "ok" });
  }));
});
afterEach(() => vi.unstubAllGlobals());

const posted = (path: string) => calls.find((c) => c.method !== "GET" && c.url === `/v2/media${path}`);

describe("MediaShareView", () => {
  it("cuts an active contract", async () => {
    render(<MediaShareView />);
    fireEvent.click(await screen.findByRole("button", { name: /Cortar acceso a Playa.mp4 en Samsung/ }));
    await screen.findByText("Acceso cortado.");
    expect(posted("/contracts/c1/cut")).toBeTruthy();
  });

  it("warns when the cut could not be saved", async () => {
    refuse = { path: "/cut", status: 500, message: "the cut could not be saved" };
    render(<MediaShareView />);
    fireEvent.click(await screen.findByRole("button", { name: /Cortar acceso/ }));
    expect(await screen.findByRole("alert")).toHaveTextContent(/No cierres Xavier/);
    expect(screen.queryByText("Acceso cortado.")).toBeNull();
  });

  it("shows a request and renews with the chosen time", async () => {
    state.contracts = [{ ...contract, state: "cut" as never, requested: true }];
    render(<MediaShareView />);
    await screen.findByText("Pide volver a verlo");
    fireEvent.change(screen.getByLabelText("Durante"), { target: { value: "1" } });
    fireEvent.click(screen.getByRole("button", { name: /Volver a permitir/ }));
    await screen.findByText("Acceso abierto otra vez.");
    expect(posted("/contracts/c1/renew")?.body).toBe(JSON.stringify({ hours: 1 }));
  });

  it("offers nothing on an ended contract", async () => {
    state.contracts = [{ ...contract, state: "ended" as never }];
    render(<MediaShareView />);
    await screen.findByText(/Terminado/);
    expect(screen.queryByRole("button", { name: /Playa.mp4 en Samsung/ })).toBeNull();
  });

  it("uploads every part and then finishes", async () => {
    render(<MediaShareView />);
    const input = await screen.findByLabelText(/Agregar foto o video/);
    fireEvent.change(input, { target: { files: [new File([new Uint8Array(20)], "nuevo.mp4")] } });
    await screen.findByText(/Archivo cifrado/);
    const puts = calls.filter((c) => c.method === "PUT");
    expect(puts.map((c) => [c.url, (c.body as Blob).size])).toEqual([
      ["/v2/media/files/f2/parts/0", 8],
      ["/v2/media/files/f2/parts/1", 8],
      ["/v2/media/files/f2/parts/2", 4],
    ]);
    expect(posted("/files/f2/finish")).toBeTruthy();
  });

  it("can cut access while a file is still uploading", async () => {
    const answer = fetch;
    vi.stubGlobal("fetch", vi.fn((input: RequestInfo | URL, init?: RequestInit) =>
      init?.method === "PUT" ? new Promise<Response>(() => {}) : answer(input, init)));
    render(<MediaShareView />);
    fireEvent.change(await screen.findByLabelText(/Agregar foto o video/), {
      target: { files: [new File([new Uint8Array(20)], "largo.mp4")] },
    });
    await screen.findByText(/Cifrando/);
    fireEvent.click(screen.getByRole("button", { name: /Cortar acceso/ }));
    await screen.findByText("Acceso cortado.");
  });

  it("never shares with a device nobody chose", async () => {
    render(<MediaShareView />);
    const share = await screen.findByRole("button", { name: "Compartir" });
    expect(share).toBeDisabled();
    fireEvent.change(screen.getByLabelText("Archivo"), { target: { value: "f1" } });
    fireEvent.change(screen.getByLabelText("Equipo"), { target: { value: "d1" } });
    expect(share).toBeEnabled();
    state.devices = [{ id: "d2", name: "Otro" }];
    fireEvent.click(screen.getByRole("button", { name: "Actualizar" }));
    await screen.findByRole("option", { name: "Otro" });
    expect(share).toBeDisabled();
  });

  it("shows why a file was refused", async () => {
    refuse = { path: "/finish", status: 422, message: "Las fotos HEIC todavía no se pueden limpiar." };
    render(<MediaShareView />);
    fireEvent.change(await screen.findByLabelText(/Agregar foto o video/), {
      target: { files: [new File(["x"], "a.heic")] },
    });
    expect(await screen.findByRole("alert")).toHaveTextContent(/HEIC/);
  });

  it("creates a link that keeps the code after the hash", async () => {
    render(<MediaShareView />);
    fireEvent.change(await screen.findByLabelText("Nombre del equipo"), { target: { value: "Tablet" } });
    fireEvent.click(screen.getByRole("button", { name: "Crear enlace" }));
    const link = (await screen.findByLabelText(/Enlace del equipo nuevo/)) as HTMLInputElement;
    expect(new URL(link.value).pathname).toBe("/media");
    expect(new URL(link.value).hash).toBe("#abc123");
  });

  it("does not remove a device without confirmation", async () => {
    vi.stubGlobal("confirm", vi.fn(() => false));
    render(<MediaShareView />);
    fireEvent.click(await screen.findByRole("button", { name: "Retirar Samsung" }));
    await waitFor(() => expect(window.confirm).toHaveBeenCalled());
    expect(calls.some((c) => c.method === "DELETE")).toBe(false);
  });
});
