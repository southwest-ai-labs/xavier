"use strict";
const $ = (id) => document.getElementById(id);
const CHECK_MS = 500;
const CLOSED = {
  expired: "El acceso venció.",
  cut: "El dueño cortó el acceso.",
  ended: "Este contrato terminó y no se puede renovar.",
};
let media = null; // <video>, <audio> or <img>
let item = null;
let watch = 0; // bumping it stops the running loop
let resumeAt = 0;

const api = (path, options = {}) =>
  fetch(path, { cache: "no-store", signal: AbortSignal.timeout(3000), ...options });

const clock = (s) => `${Math.floor((s || 0) / 60)}:${String(Math.floor((s || 0) % 60)).padStart(2, "0")}`;
const when = (ms) => new Date(ms).toLocaleString("es", { dateStyle: "medium", timeStyle: "short" });

function show(id, message = "") {
  for (const part of ["pair", "list", "viewer"]) $(part).hidden = part !== id;
  $("message").textContent = message;
  $("message").hidden = !message;
}

function drop() {
  watch++;
  if (!media) return;
  resumeAt = media.currentTime || resumeAt;
  if (media.pause) media.pause();
  media.removeAttribute("src");
  if (media.load) media.load();
  media.remove();
  media = null;
  if (document.fullscreenElement) document.exitFullscreen();
}

function close(reason, { ask = false, retry = false } = {}) {
  drop();
  $("stage").hidden = true;
  $("closed").hidden = false;
  $("reason").textContent = reason;
  $("ask").hidden = !ask;
  $("ask").disabled = false;
  $("retry").hidden = !retry;
  $("until").textContent = "";
}

async function list() {
  drop();
  item = null;
  resumeAt = 0;
  show("", "Cargando…");
  $("title").textContent = "Compartido contigo";
  let reply;
  try {
    reply = await api("/media/items");
  } catch {
    return show("", "No hay conexión con Xavier. Revisa el cable y recarga la página.");
  }
  if (reply.status === 403) return show("pair");
  if (!reply.ok) return show("", "Xavier no pudo responder. Recarga la página.");
  const body = await reply.json();
  $("device").textContent = `Este equipo: ${body.device}`;
  $("list").replaceChildren(
    ...body.items.map((entry) => {
      const button = document.createElement("button");
      const name = document.createElement("b");
      const state = document.createElement("span");
      name.textContent = entry.name;
      state.textContent = entry.state === "active" ? `Hasta ${when(entry.expires_ms)}` : CLOSED[entry.state];
      button.append(name, state);
      button.onclick = () => open(entry);
      const row = document.createElement("li");
      row.append(button);
      return row;
    }),
  );
  show("list", body.items.length ? "" : "Todavía no hay nada compartido con este equipo.");
}

/** The current contract, or null when Xavier cannot say. */
async function check() {
  try {
    const reply = await api(`/media/items/${item.id}`);
    return reply.ok ? await reply.json() : null;
  } catch {
    return null;
  }
}

/** True while it can play. Anything unclear stops playback. */
function allowed(now) {
  if (!now) close("Xavier no confirmó el permiso, así que se detuvo.", { retry: true });
  else if (now.state !== "active") {
    close(CLOSED[now.state] ?? "El acceso no está activo.", { ask: now.state !== "ended", retry: now.state !== "ended" });
    if (now.requested) asked();
  } else {
    const until = `Acceso hasta ${when(now.expires_ms)}.`;
    if ($("until").textContent !== until) $("until").textContent = until;
    return true;
  }
  return false;
}

async function open(entry) {
  drop();
  item = entry;
  show("viewer");
  $("title").textContent = entry.name;
  $("title").focus();
  const turn = watch;
  const now = await check();
  if (turn !== watch || !allowed(now)) return;
  play(now);
  while (turn === watch) {
    await new Promise((done) => setTimeout(done, CHECK_MS));
    if (turn !== watch) return;
    const next = await check();
    if (turn === watch) allowed(next);
  }
}

function play(now) {
  $("closed").hidden = true;
  $("stage").hidden = false;
  $("mark").textContent = `Contrato ${now.id.slice(0, 8)} · ${$("device").textContent.replace("Este equipo: ", "")}`;
  const kind = now.mime.split("/")[0];
  media = document.createElement(kind === "image" ? "img" : kind);
  for (const part of ["play", "seek", "time"]) $(part).hidden = kind === "image";
  $("full").hidden = kind === "audio";
  const mine = media;
  if (kind === "image") {
    media.alt = now.name;
    media.draggable = false;
  } else {
    media.playsInline = true;
    media.preload = "metadata";
    media.disablePictureInPicture = true;
    media.disableRemotePlayback = true;
    media.onloadedmetadata = () => {
      if (resumeAt) mine.currentTime = Math.min(resumeAt, mine.duration);
    };
    media.ontimeupdate = () => {
      $("time").textContent = `${clock(mine.currentTime)} / ${clock(mine.duration)}`;
      if (mine.duration) $("seek").value = Math.round((mine.currentTime / mine.duration) * 1000);
      $("seek").setAttribute("aria-valuetext", clock(mine.currentTime));
    };
    media.onplay = media.onpause = () => {
      $("play").textContent = mine.paused ? "Reproducir" : "Pausar";
    };
  }
  media.onerror = async () => {
    if (media !== mine) return;
    const next = await check();
    if (media === mine && allowed(next)) close("Este equipo no puede reproducir este formato.", { retry: true });
  };
  media.src = `/media/items/${now.id}/stream`;
  $("stage").prepend(media);
}

function asked() {
  $("ask").disabled = true;
  $("reason").textContent += " Ya pediste acceso: el dueño lo verá en su Xavier.";
}

$("play").onclick = () => {
  if (media?.paused) media.play().catch(() => {});
  else media?.pause();
};
$("seek").oninput = () => {
  if (media?.duration) media.currentTime = ($("seek").value / 1000) * media.duration;
};
$("full").onclick = () =>
  document.fullscreenElement ? document.exitFullscreen() : $("stage").requestFullscreen?.();
document.onfullscreenchange = () => {
  $("full").textContent = document.fullscreenElement ? "Reducir" : "Ampliar";
};
$("stage").oncontextmenu = (event) => event.preventDefault();
$("back").onclick = list;
$("retry").onclick = () => item && open(item);
$("ask").onclick = async () => {
  const reply = await api(`/media/items/${item.id}/request`, { method: "POST" }).catch(() => null);
  if (reply?.ok) asked();
  else $("reason").textContent = "No se pudo enviar la petición. Inténtalo otra vez.";
};
setInterval(() => {
  $("mark").style.top = `${5 + Math.random() * 65}%`;
  $("mark").style.left = `${3 + Math.random() * 45}%`;
}, 8000);

async function pair(code) {
  const reply = await api("/media/pair", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ code: code.trim() }),
  }).catch(() => null);
  if (reply?.ok) return list();
  show("pair", reply?.status === 429
    ? "Demasiados intentos. Espera un minuto."
    : reply ? "El código no sirve: ya se usó o venció. Pide otro." : "No hay conexión con Xavier.");
}
$("pair").onsubmit = (event) => {
  event.preventDefault();
  pair($("code").value);
};

// The code travels after '#', which browsers never send to a server.
const code = location.hash.slice(1);
if (code) {
  history.replaceState(null, "", location.pathname);
  pair(code);
} else list();
