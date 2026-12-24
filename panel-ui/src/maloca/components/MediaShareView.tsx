import { RefreshCw } from "lucide-react";
import React, { useCallback, useEffect, useId, useRef, useState } from "react";
import { MalocaHttpError, malocaApi, type MediaContract, type MediaOverview } from "../api";

const HOURS = [
  { value: 1, label: "1 hora" },
  { value: 24, label: "1 día" },
  { value: 24 * 7, label: "7 días" },
  { value: 24 * 30, label: "30 días" },
];
const STATES: Record<MediaContract["state"], string> = {
  active: "Activo",
  expired: "Vencido",
  cut: "Cortado",
  ended: "Terminado",
};
const button =
  "min-h-11 px-4 rounded-lg border border-[var(--border-subtle)] text-sm font-semibold text-[var(--foreground)] disabled:opacity-50 disabled:cursor-not-allowed focus-visible:outline-2 focus-visible:outline-[var(--accent)]";
const primary = `${button} bg-[var(--accent)] text-[var(--accent-foreground)]!`;
const field =
  "w-full min-h-11 rounded-lg border border-[var(--border-subtle)] bg-[var(--surface)] px-3 text-sm text-[var(--foreground)]";
const row = "flex flex-wrap items-center justify-between gap-3 py-3 border-t border-[var(--border-subtle)]";

const megabytes = (bytes: number) =>
  `${(bytes / 1e6).toLocaleString("es", { maximumFractionDigits: 1 })} MB`;
const when = (ms: number) => new Date(ms).toLocaleString("es", { dateStyle: "medium", timeStyle: "short" });

function message(err: unknown): string {
  if (!(err instanceof MalocaHttpError)) return "No hay conexión con Xavier. Inténtalo de nuevo.";
  if (/cut could not be saved/.test(err.message)) {
    return "El acceso quedó cortado, pero no se pudo guardar en disco. No cierres Xavier: libera espacio y vuelve a cortar.";
  }
  if (/upload is incomplete/.test(err.message)) return "El archivo no llegó completo. Súbelo otra vez.";
  if (/name must have/.test(err.message)) return "Escribe un nombre de 1 a 120 caracteres.";
  if (/size must be/.test(err.message)) return "El archivo debe pesar entre 1 byte y 2 GB.";
  if (err.status === 401 || err.status === 403) return "Tu cuenta no tiene permiso para hacer esto.";
  // Reasons to refuse a file already come in plain Spanish.
  return err.status === 422 ? err.message : "Xavier no pudo hacerlo. Inténtalo de nuevo.";
}

export function MediaShareView() {
  const [data, setData] = useState<MediaOverview | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [done, setDone] = useState<string | null>(null);
  const [progress, setProgress] = useState<number | null>(null);
  const [hours, setHours] = useState(24);
  const [fileId, setFileId] = useState("");
  const [deviceId, setDeviceId] = useState("");
  const [deviceName, setDeviceName] = useState("");
  const [link, setLink] = useState<string | null>(null);
  const ids = useId();

  // Answers can arrive out of order; only the newest request counts.
  const latest = useRef(0);
  const refresh = useCallback(async () => {
    const turn = ++latest.current;
    try {
      const next = await malocaApi.getMedia();
      if (turn === latest.current) setData(next);
    } catch (err) {
      if (turn === latest.current) setError(message(err));
    }
  }, []);

  // Requests from a device arrive on their own.
  useEffect(() => {
    void refresh();
    const timer = setInterval(() => void refresh(), 5000);
    return () => clearInterval(timer);
  }, [refresh]);

  const run = async (action: () => Promise<string>) => {
    setBusy(true);
    setError(null);
    setDone(null);
    try {
      setDone(await action());
    } catch (err) {
      setError(message(err));
    }
    await refresh();
    setBusy(false);
  };

  const upload = (event: React.ChangeEvent<HTMLInputElement>) => {
    const file = event.target.files?.[0];
    event.target.value = "";
    if (!file) return;
    // Not `run`: a long upload must never block "Cortar acceso".
    void (async () => {
      setProgress(0);
      setError(null);
      setDone(null);
      try {
        await malocaApi.uploadMedia(file, setProgress);
        setDone("Archivo cifrado y sin ubicación ni datos del equipo. Todavía no lo ve nadie.");
      } catch (err) {
        setError(message(err));
      }
      setProgress(null);
      await refresh();
    })();
  };

  if (!data) {
    return (
      <p role={error ? "alert" : "status"} className="text-sm">
        {error ?? "Cargando…"}
      </p>
    );
  }
  const ready = data.files.filter((f) => f.ready);
  const device = (id: string) => data.devices.find((d) => d.id === id)?.name ?? "Equipo retirado";
  // A choice that disappears is never replaced by another one.
  const chosenFile = ready.some((f) => f.id === fileId) ? fileId : "";
  const chosenDevice = data.devices.some((d) => d.id === deviceId) ? deviceId : "";

  return (
    <div className="space-y-8 text-[var(--foreground)]">
      <header className="flex items-start justify-between gap-4">
        <div>
          <h2 className="text-xl font-bold">Compartir fotos y videos</h2>
          <p className="text-sm mt-1 max-w-prose">
            Solo se abren en Xavier y puedes cortar el acceso cuando quieras. Aun así, alguien puede grabar la pantalla:
            lo que no deba filtrarse, no lo compartas.
          </p>
        </div>
        <button type="button" className={button} onClick={() => void refresh()} aria-label="Actualizar">
          <RefreshCw size={16} aria-hidden="true" />
        </button>
      </header>

      <div aria-live="polite">
        {error && <p role="alert" className="text-sm font-semibold">{error}</p>}
        {done && <p className="text-sm">{done}</p>}
      </div>

      <section aria-labelledby={`${ids}-shared`}>
        <h3 id={`${ids}-shared`} className="font-semibold mb-2">Lo que compartes</h3>
        {data.contracts.length === 0 && <p className="text-sm">Todavía no compartes nada.</p>}
        <ul>
          {data.contracts.map((c) => (
            <li key={c.id} className={row}>
              <div className="min-w-0">
                <p className="font-medium break-words">{c.name}</p>
                <p className="text-sm">
                  {device(c.device_id)} · {STATES[c.state]}
                  {c.state === "active" && ` hasta ${when(c.expires_ms)}`}
                </p>
                {c.requested && c.state !== "active" && (
                  <p className="text-sm font-semibold">Pide volver a verlo</p>
                )}
              </div>
              <div className="flex flex-wrap gap-2">
                {c.state === "active" && (
                  <button
                    type="button"
                    className={primary}
                    disabled={busy}
                    aria-label={`Cortar acceso a ${c.name} en ${device(c.device_id)}`}
                    onClick={() => void run(async () => {
                      await malocaApi.actOnMediaContract(c.id, "cut");
                      return "Acceso cortado.";
                    })}
                  >
                    Cortar acceso
                  </button>
                )}
                {(c.state === "expired" || c.state === "cut") && (
                  <button
                    type="button"
                    className={primary}
                    disabled={busy}
                    aria-label={`Volver a permitir ${c.name} en ${device(c.device_id)}`}
                    onClick={() => void run(async () => {
                      await malocaApi.actOnMediaContract(c.id, "renew", hours);
                      return "Acceso abierto otra vez.";
                    })}
                  >
                    Permitir {HOURS.find((h) => h.value === hours)?.label}
                  </button>
                )}
                {c.state !== "ended" && (
                  <button
                    type="button"
                    className={button}
                    disabled={busy}
                    aria-label={`Terminar para siempre ${c.name} en ${device(c.device_id)}`}
                    onClick={() => {
                      if (!window.confirm("Terminar cierra este contrato para siempre. ¿Continuar?")) return;
                      void run(async () => {
                        await malocaApi.actOnMediaContract(c.id, "end");
                        return "Contrato terminado.";
                      });
                    }}
                  >
                    Terminar
                  </button>
                )}
              </div>
            </li>
          ))}
        </ul>
      </section>

      <section aria-labelledby={`${ids}-new`}>
        <h3 id={`${ids}-new`} className="font-semibold mb-2">Compartir con un equipo</h3>
        <form
          className="grid gap-3 sm:grid-cols-4 sm:items-end"
          onSubmit={(event) => {
            event.preventDefault();
            void run(async () => {
              await malocaApi.shareMedia(chosenFile, chosenDevice, hours);
              return "Compartido. Ya aparece en ese equipo.";
            });
          }}
        >
          <label className="text-sm">
            Archivo
            <select className={field} value={chosenFile} onChange={(e) => setFileId(e.target.value)}>
              <option value="">Elige un archivo</option>
              {ready.map((f) => <option key={f.id} value={f.id}>{f.name}</option>)}
            </select>
          </label>
          <label className="text-sm">
            Equipo
            <select className={field} value={chosenDevice} onChange={(e) => setDeviceId(e.target.value)}>
              <option value="">Elige un equipo</option>
              {data.devices.map((d) => <option key={d.id} value={d.id}>{d.name}</option>)}
            </select>
          </label>
          <label className="text-sm">
            Durante
            <select className={field} value={hours} onChange={(e) => setHours(Number(e.target.value))}>
              {HOURS.map((h) => <option key={h.value} value={h.value}>{h.label}</option>)}
            </select>
          </label>
          <button type="submit" className={primary} disabled={busy || !chosenFile || !chosenDevice}>
            Compartir
          </button>
        </form>
        {(ready.length === 0 || data.devices.length === 0) && (
          <p className="text-sm mt-2">Primero agrega un archivo y enlaza un equipo.</p>
        )}
      </section>

      <section aria-labelledby={`${ids}-files`}>
        <h3 id={`${ids}-files`} className="font-semibold mb-2">Tus archivos</h3>
        <label className="text-sm block mb-2">
          Agregar foto o video (JPG, PNG o MP4)
          <input
            type="file"
            accept="image/jpeg,image/png,video/mp4,audio/mp4"
            className={`${field} py-2`}
            disabled={progress !== null}
            onChange={upload}
          />
        </label>
        {progress !== null && (
          <label className="text-sm block">
            Cifrando… {Math.round(progress * 100)} %
            <progress className="w-full block" value={progress} max={1} />
          </label>
        )}
        <ul>
          {data.files.map((f) => (
            <li key={f.id} className={row}>
              <div className="min-w-0">
                <p className="font-medium break-words">{f.name}</p>
                <p className="text-sm">{megabytes(f.size)}{!f.ready && " · Subida sin terminar"}</p>
              </div>
              <button
                type="button"
                className={button}
                disabled={busy}
                aria-label={`Borrar ${f.name}`}
                onClick={() => {
                  if (!window.confirm(`¿Borrar "${f.name}"? Se corta el acceso en todos los equipos.`)) return;
                  void run(async () => {
                    await malocaApi.deleteMediaFile(f.id);
                    return "Archivo borrado.";
                  });
                }}
              >
                Borrar
              </button>
            </li>
          ))}
        </ul>
      </section>

      <section aria-labelledby={`${ids}-devices`}>
        <h3 id={`${ids}-devices`} className="font-semibold mb-2">Equipos enlazados</h3>
        <form
          className="flex flex-wrap items-end gap-3 mb-2"
          onSubmit={(event) => {
            event.preventDefault();
            void run(async () => {
              const { code } = await malocaApi.createMediaCode(deviceName);
              setLink(`${malocaApi.mediaViewerUrl()}#${code}`);
              setDeviceName("");
              return "Abre el enlace en ese equipo. Sirve una vez y vence en una hora.";
            });
          }}
        >
          <label className="text-sm flex-1 min-w-48">
            Nombre del equipo
            <input
              className={field}
              value={deviceName}
              maxLength={120}
              placeholder="Samsung"
              onChange={(e) => setDeviceName(e.target.value)}
              required
            />
          </label>
          <button type="submit" className={button} disabled={busy}>Crear enlace</button>
        </form>
        {link && (
          <label className="text-sm block mb-2">
            Enlace del equipo nuevo
            <input className={field} readOnly value={link} onFocus={(e) => e.target.select()} />
            <span className="block mt-1">
              Funciona en este PC, o en un teléfono conectado por USB con el puerto de Xavier reenviado.
            </span>
          </label>
        )}
        <ul>
          {data.devices.map((d) => (
            <li key={d.id} className={row}>
              <p className="font-medium break-words min-w-0">{d.name}</p>
              <button
                type="button"
                className={button}
                disabled={busy}
                aria-label={`Retirar ${d.name}`}
                onClick={() => {
                  if (!window.confirm(`¿Retirar "${d.name}"? Pierde el acceso a todo.`)) return;
                  void run(async () => {
                    await malocaApi.removeMediaDevice(d.id);
                    return "Equipo retirado.";
                  });
                }}
              >
                Retirar
              </button>
            </li>
          ))}
        </ul>
      </section>
    </div>
  );
}
