import { AlertCircle, CheckCircle2, RefreshCw } from "lucide-react";
import React, { useCallback, useEffect, useId, useRef, useState } from "react";
import {
  MalocaHttpError,
  type MarketConsentRecord,
  type MarketListing,
  malocaApi,
  type OpenedPack,
  type TradeStatus,
} from "../api";
import { type PackPreview, type PackRecord, readPack, readRecords } from "../swalPack";

const MICRO = 1_000_000;
const MAX_PRICE_MICRO = 1_000_000 * MICRO;
const MAX_PACK_BYTES = 4 * 1024 * 1024;
const CONSENT_NODE_ID = "local-node";
const LICENSES = [
  { id: "SWAL Data License v0", label: "Licencia de datos SWAL v0" },
  { id: "CC-BY-4.0", label: "CC BY 4.0" },
  { id: "CC-BY-NC-4.0", label: "CC BY-NC 4.0 (sin uso comercial)" },
];
const CONSENT_LABELS: Record<MarketConsentRecord["state"], string> = {
  off: "Nada: ningún dato sale de este equipo",
  local: "Solo local: se recogen datos, pero no salen",
  shared: "Compartido: pueden salir datos depurados",
  shared_sensitive: "Compartido con datos sensibles",
};

const button =
  "min-h-11 px-4 rounded-lg border border-[var(--border-subtle)] text-sm font-semibold text-[var(--foreground)] disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-2 focus-visible:outline-[var(--accent)]";
const primary = `${button} bg-[var(--accent)] text-[var(--accent-foreground)]!`;
const field =
  "w-full min-h-11 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] px-3 text-sm text-[var(--foreground)]";
const card = "p-4 rounded-xl border border-[var(--border-subtle)] bg-[var(--surface)]";

const tokens = (micro: number) =>
  `${(micro / MICRO).toLocaleString("es", { maximumFractionDigits: 6 })} tokens de prueba`;

/** The node answers in English; these are the refusals a person can act on. */
const REFUSALS: [RegExp, string][] = [
  [/line (\d+) contains personal data/, "El registro de la línea $1 tiene datos personales o una clave. No se publicó nada."],
  [/refused by privacy gate/, "El título o la licencia no se puede publicar. Quita datos personales del título."],
  [/price or the pack changed/, "El precio o el paquete cambió. No se cobró nada. Actualiza y revisa."],
  [/seller withdrew/, "El vendedor retiró este paquete. No se cobró nada."],
  [/purchase of this pack is unfinished/, "Hay una compra sin terminar. Termínala en Comprar y vuelve a retirar el paquete."],
  [/not sold by this node/, "Este paquete no se vende desde este equipo."],
  [/insufficient/i, "No tienes saldo suficiente. No se cobró nada."],
];

function message(err: unknown): string {
  if (!(err instanceof MalocaHttpError)) {
    return err instanceof Error ? err.message : "Algo falló. Inténtalo de nuevo.";
  }
  for (const [pattern, text] of REFUSALS) {
    const match = pattern.exec(err.message);
    if (match) return text.replace("$1", match[1] ?? "");
  }
  if (err.status === 503) return "La red de prueba no respondió. Revisa tus compras antes de intentarlo otra vez.";
  if (err.status === 401 || err.status === 403) return "Tu cuenta no tiene permiso para hacer esto.";
  return `El equipo rechazó la operación: ${err.message}`;
}

type Tab = "buy" | "sell" | "consent";
type Run = (action: () => Promise<string>) => Promise<boolean>;

export function MarketplaceView() {
  const [tab, setTab] = useState<Tab>("buy");
  const [listings, setListings] = useState<MarketListing[] | null>(null);
  const [trade, setTrade] = useState<TradeStatus | null>(null);
  const [consent, setConsent] = useState<MarketConsentRecord | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [stale, setStale] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);

  const latest = useRef(0);

  const refresh = useCallback(async () => {
    const turn = ++latest.current;
    const [packs, status, tier] = await Promise.allSettled([
      malocaApi.getMarketplaceListings(),
      malocaApi.getTradeStatus(),
      malocaApi.getMarketplaceConsent(CONSENT_NODE_ID),
    ]);
    // A slower, older answer must not hide a purchase that just finished.
    if (turn !== latest.current) return;
    if (packs.status === "fulfilled") setListings(packs.value);
    if (status.status === "fulfilled") setTrade(status.value);
    if (tier.status === "fulfilled") setConsent(tier.value);
    const failed = [packs, status].find((x) => x.status === "rejected");
    setStale(failed?.status === "rejected" ? message(failed.reason) : null);
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  /** Runs one action at a time. Refreshes even on failure: a sale may be half done. */
  const run: Run = async (action) => {
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      setDone(await action());
      return true;
    } catch (err) {
      setError(message(err));
      return false;
    } finally {
      await refresh();
      setBusy(false);
    }
  };

  const tabs: { id: Tab; label: string }[] = [
    { id: "buy", label: "Comprar" },
    { id: "sell", label: "Vender" },
    { id: "consent", label: "Permisos" },
  ];

  return (
    <div className="space-y-5" data-testid="marketplace-view">
      <div className="flex flex-wrap items-center gap-2">
        {tabs.map(({ id, label }) => (
          <button
            key={id}
            type="button"
            aria-pressed={tab === id}
            onClick={() => setTab(id)}
            className={tab === id ? primary : button}
          >
            {label}
          </button>
        ))}
        <button
          type="button"
          aria-label="Actualizar"
          disabled={busy}
          onClick={() => void refresh()}
          className={`${button} ml-auto`}
        >
          <RefreshCw size={16} aria-hidden />
        </button>
      </div>

      <p className="text-sm text-[var(--foreground)]">
        <strong>Modo de prueba.</strong> Los tokens no tienen valor y la venta ocurre dentro de este equipo.
      </p>
      {trade && !trade.network_ready && (
        <p role="status" className={`${card} text-sm`}>
          La red de prueba no está disponible. Puedes abrir lo que ya compraste, pero no publicar ni comprar.
        </p>
      )}
      <div aria-live="polite">
        {done && (
          <p className={`${card} flex items-center gap-2 text-sm`}>
            <CheckCircle2 size={18} className="shrink-0" aria-hidden /> {done}
          </p>
        )}
      </div>
      {error && (
        <p role="alert" className={`${card} flex items-center gap-2 text-sm border-rose-500`}>
          <AlertCircle size={18} className="shrink-0" aria-hidden /> {error}
        </p>
      )}

      {stale && (
        <p role="alert" className={`${card} text-sm border-rose-500`}>
          No se pudo actualizar esta pantalla. {stale}
        </p>
      )}

      {tab === "buy" && <BuyTab listings={listings} trade={trade} busy={busy} run={run} />}
      {tab === "sell" && <SellTab listings={listings} trade={trade} busy={busy} run={run} />}
      {tab === "consent" && (
        <section className={`${card} space-y-2 text-sm`}>
          <h2 className="text-base font-semibold">Datos que puede compartir este equipo</h2>
          <p>{consent ? CONSENT_LABELS[consent.state] : "No se pudo leer el permiso actual."}</p>
          <p>Todavía no se puede cambiar desde esta pantalla. Vender un paquete pide su propio permiso.</p>
        </section>
      )}
    </div>
  );
}

interface TabProps {
  listings: MarketListing[] | null;
  trade: TradeStatus | null;
  busy: boolean;
  run: Run;
}

function BuyTab({ listings, trade, busy, run }: TabProps) {
  const [confirming, setConfirming] = useState<string | null>(null);
  const [opened, setOpened] = useState<(OpenedPack & { title: string }) | null>(null);
  const purchases = trade?.purchases ?? [];
  const forSale = (listings ?? []).filter(
    (l) => !l.revoked_at_ms && l.on_chain_dataset_id && l.seller_id === trade?.seller_id && !purchases.some((p) => p.listing_id === l.id),
  );
  const ready = Boolean(trade?.network_ready) && !busy;

  const buy = (id: string, price: number) =>
    run(async () => {
      const { charged_micro } = await malocaApi.buyPack(id, price);
      setConfirming(null);
      return charged_micro > 0 ? `Compra lista. Pagaste ${tokens(charged_micro)}.` : "Entrega lista, sin nuevo cobro.";
    });
  const open = (id: string, title: string) =>
    run(async () => {
      setOpened(null);
      setOpened({ ...(await malocaApi.openPack(id)), title });
      return "Paquete verificado y abierto.";
    });

  return (
    <div className="space-y-5">
      {trade && trade.buyer_balance_micro !== null && (
        <div className="flex flex-wrap items-center gap-3 text-sm">
          <span>Tu saldo: {tokens(trade.buyer_balance_micro)}</span>
          {trade.can_fund && (
            <button
              type="button"
              className={button}
              disabled={!ready}
              onClick={() =>
                void run(async () => {
                  await malocaApi.fundTrade();
                  return "Tokens de prueba agregados.";
                })
              }
            >
              Agregar tokens de prueba
            </button>
          )}
        </div>
      )}

      <section className="space-y-3">
        <h2 className="text-base font-semibold">Paquetes en venta</h2>
        {listings === null ? (
          <p className="text-sm">Cargando…</p>
        ) : forSale.length === 0 ? (
          <p className="text-sm">No hay paquetes en venta.</p>
        ) : (
          <ul className="grid gap-3 md:grid-cols-2">
            {forSale.map((l) => (
              <li key={l.id} className={`${card} space-y-3 text-sm`}>
                <h3 className="font-semibold">{l.title}</h3>
                <p>
                  {tokens(l.price_credits)} · {LICENSES.find((x) => x.id === l.license)?.label ?? l.license}
                </p>
                {confirming === l.id ? (
                  <div className="space-y-2">
                    <p>Vas a pagar {tokens(l.price_credits)}. La compra no tiene devolución.</p>
                    <div className="flex flex-wrap gap-2">
                      <button type="button" className={primary} disabled={!ready} onClick={() => void buy(l.id, l.price_credits)}>
                        {busy ? "Procesando…" : "Confirmar compra"}
                      </button>
                      <button type="button" className={button} disabled={busy} onClick={() => setConfirming(null)}>
                        Cancelar
                      </button>
                    </div>
                  </div>
                ) : (
                  <button type="button" className={button} disabled={!ready} onClick={() => setConfirming(l.id)}>
                    Comprar
                  </button>
                )}
              </li>
            ))}
          </ul>
        )}
      </section>

      {purchases.length > 0 && (
        <section className="space-y-3">
          <h2 className="text-base font-semibold">Tus compras</h2>
          <ul className="space-y-2">
            {purchases.map((p) => (
              <li key={p.listing_id} className={`${card} flex flex-wrap items-center justify-between gap-3 text-sm`}>
                <span>
                  {p.title} · {tokens(p.price_micro)}
                </span>
                {p.delivered ? (
                  <button type="button" className={button} disabled={busy} onClick={() => void open(p.listing_id, p.title)}>
                    Abrir
                  </button>
                ) : (
                  <button type="button" className={button} disabled={!ready} onClick={() => void buy(p.listing_id, p.price_micro)}>
                    Terminar compra
                  </button>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}

      {opened && <OpenedPackCard pack={opened} />}
    </div>
  );
}

function OpenedPackCard({ pack }: { pack: OpenedPack & { title: string } }) {
  const download = () => {
    const url = URL.createObjectURL(new Blob([pack.jsonl], { type: "application/x-ndjson" }));
    const link = document.createElement("a");
    link.href = url;
    link.download = `paquete-${pack.content_hash.slice(0, 8)}.jsonl`;
    link.click();
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  };
  return (
    <section className={`${card} space-y-3 text-sm`}>
      <h2 className="text-base font-semibold">{pack.title}</h2>
      <Records records={readRecords(pack.jsonl)} />
      <button type="button" className={button} onClick={download}>
        Descargar datos
      </button>
    </section>
  );
}

function Records({ records }: { records: PackRecord[] }) {
  const [all, setAll] = useState(false);
  const shown = all ? records : records.slice(0, 50);
  return (
    <>
      <ol className="max-h-60 overflow-auto space-y-2 list-decimal pl-8">
        {shown.map((record, i) => (
          <li key={i} className="break-words">
            {record.text}
            {record.rest && <span className="block text-xs">{record.rest}</span>}
          </li>
        ))}
      </ol>
      {records.length > shown.length && (
        <button type="button" className={button} onClick={() => setAll(true)}>
          Ver los {records.length} registros
        </button>
      )}
    </>
  );
}

function SellTab({ listings, trade, busy, run }: TabProps) {
  const id = useId();
  const [pack, setPack] = useState<PackPreview | null>(null);
  const [fileError, setFileError] = useState<string | null>(null);
  const [title, setTitle] = useState("");
  const [price, setPrice] = useState("5");
  const [license, setLicense] = useState(LICENSES[0].id);
  const [accepted, setAccepted] = useState(false);
  const [fileKey, setFileKey] = useState(0);
  const mine = (listings ?? []).filter((l) => trade && l.seller_id === trade.seller_id);
  // Same limits as the node: up to 6 decimals and 1.000.000 tokens.
  const priceText = price.trim().replace(",", ".");
  const priceMicro = /^\d+(\.\d{1,6})?$/.test(priceText) ? Math.round(Number(priceText) * MICRO) : 0;
  const validPrice = priceMicro > 0 && priceMicro <= MAX_PRICE_MICRO;

  const picked = useRef(0);

  const pick = async (file: File | undefined) => {
    const turn = ++picked.current;
    setPack(null);
    setAccepted(false);
    setFileError(null);
    if (!file) return;
    try {
      if (file.size > MAX_PACK_BYTES) throw new Error("El paquete supera los 4 MB.");
      const bytes = new Uint8Array(await file.arrayBuffer());
      // Only the last file chosen counts: the permission below is given for it.
      if (turn === picked.current) setPack(readPack(bytes));
    } catch (err) {
      if (turn === picked.current) setFileError(message(err));
    }
  };

  const publish = async (event: React.FormEvent) => {
    event.preventDefault();
    if (!pack || !accepted || !validPrice) return;
    const ok = await run(async () => {
      await malocaApi.publishPack({
        title: title.trim(),
        license,
        price_micro: priceMicro,
        pack_hex: pack.hex,
        consent: accepted,
      });
      return "Paquete cifrado y publicado.";
    });
    if (!ok) return;
    setPack(null);
    setAccepted(false);
    setTitle("");
    setFileKey((k) => k + 1);
  };

  return (
    <div className="space-y-5">
      <form onSubmit={(e) => void publish(e)} className={`${card} space-y-4 text-sm max-w-2xl`}>
        <h2 className="text-base font-semibold">Vender un paquete</h2>
        <div className="space-y-1">
          <label htmlFor={`${id}-file`}>Archivo .swalpack</label>
          <input
            key={fileKey}
            id={`${id}-file`}
            type="file"
            accept=".swalpack"
            className={`${field} py-2`}
            onChange={(e) => void pick(e.target.files?.[0])}
          />
          {fileError && <p role="alert">{fileError}</p>}
        </div>
        {pack && (
          <div className="space-y-2">
            <p>Esto recibirá quien lo compre:</p>
            <Records records={pack.records} />
          </div>
        )}
        <div className="space-y-1">
          <label htmlFor={`${id}-title`}>Título (lo verán todos)</label>
          <input id={`${id}-title`} className={field} required value={title} onChange={(e) => setTitle(e.target.value)} />
        </div>
        <div className="grid gap-4 sm:grid-cols-2">
          <div className="space-y-1">
            <label htmlFor={`${id}-price`}>Precio en tokens de prueba</label>
            <input id={`${id}-price`} className={field} inputMode="decimal" required value={price} onChange={(e) => setPrice(e.target.value)} />
          </div>
          <div className="space-y-1">
            <label htmlFor={`${id}-license`}>Licencia</label>
            <select id={`${id}-license`} className={field} value={license} onChange={(e) => setLicense(e.target.value)}>
              {LICENSES.map((l) => (
                <option key={l.id} value={l.id}>
                  {l.label}
                </option>
              ))}
            </select>
          </div>
        </div>
        {validPrice ? (
          <p>Recibes {tokens(priceMicro * 0.9)}. El 10% restante se queda en la red de prueba.</p>
        ) : (
          <p>El precio va de 0,000001 a 1.000.000, con hasta seis decimales.</p>
        )}
        <label className="flex items-start gap-3 min-h-11">
          <input type="checkbox" className="size-5 shrink-0" checked={accepted} disabled={!pack} onChange={(e) => setAccepted(e.target.checked)} />
          <span>Estos datos son míos o tengo permiso para venderlos.</span>
        </label>
        <button
          type="submit"
          className={primary}
          disabled={busy || !trade?.network_ready || !pack || !accepted || !validPrice || title.trim() === ""}
        >
          {busy ? "Publicando…" : "Cifrar y publicar"}
        </button>
      </form>

      {mine.length > 0 && (
        <section className="space-y-3">
          <h2 className="text-base font-semibold">Tus paquetes</h2>
          <ul className="space-y-2">
            {mine.map((l) => (
              <li key={l.id} className={`${card} flex flex-wrap items-center justify-between gap-3 text-sm`}>
                <span>
                  {l.title} · {tokens(l.price_credits)}
                </span>
                {l.revoked_at_ms ? (
                  <span>Retirado</span>
                ) : (
                  <button
                    type="button"
                    className={button}
                    disabled={busy}
                    onClick={() => {
                      if (!window.confirm("¿Retirar este paquete? Quien ya lo compró lo conserva.")) return;
                      void run(async () => {
                        await malocaApi.withdrawPack(l.id);
                        return "Paquete retirado de la venta.";
                      });
                    }}
                  >
                    Retirar
                  </button>
                )}
              </li>
            ))}
          </ul>
        </section>
      )}
    </div>
  );
}
export default MarketplaceView;
