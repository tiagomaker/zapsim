// zapsim dashboard — dependency-free, no build step.
"use strict";

const $ = (sel, root = document) => root.querySelector(sel);
const $$ = (sel, root = document) => [...root.querySelectorAll(sel)];

const S = {
  config: {},
  settings: { chaos: {} },
  contacts: new Map(),
  messages: new Map(), // id -> message
  templates: new Map(),
  logs: [],
  hooks: new Map(),
  windowSecs: 86400,
  clockSkew: 0, // server_ms - local_ms
  active: null, // wa_id
  typing: new Set(),
  unread: new Map(),
};
const MAX_ROWS = 300;
const GRAPH_VERSION = "v23.0"; // shown in Setup; zapsim accepts any version segment

// ------------------------------------------------------------------ helpers
const esc = (v) =>
  String(v ?? "").replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" })[c]);
const nowMs = () => Date.now() + S.clockSkew;
const nowSec = () => Math.floor(nowMs() / 1000);
const pad = (n) => String(n).padStart(2, "0");
const clock = (ms) => {
  const d = new Date(ms);
  return `${pad(d.getHours())}:${pad(d.getMinutes())}`;
};
const clockSec = (ms) => `${clock(ms)}:${pad(new Date(ms).getSeconds())}`;
const dayLabel = (ms) => {
  const d = new Date(ms);
  const today = new Date(nowMs());
  if (d.toDateString() === today.toDateString()) return "Today";
  return d.toLocaleDateString(undefined, { day: "numeric", month: "short", year: "numeric" });
};
const hue = (s) => [...String(s)].reduce((h, c) => (h * 31 + c.charCodeAt(0)) % 360, 7);
// By grapheme, so emoji made of several code points (flags, skin tones, families) stay whole.
const graphemes = typeof Intl.Segmenter === "function" ? new Intl.Segmenter() : null;
const firstChar = (s) => {
  const str = String(s ?? "");
  if (!graphemes) return [...str][0] ?? "";
  return graphemes.segment(str)[Symbol.iterator]().next().value?.segment ?? "";
};
const initials = (name, phone) => {
  const parts = String(name || "").trim().split(/\s+/).filter(Boolean);
  if (parts.length) return (firstChar(parts[0]) + firstChar(parts[1])).toUpperCase();
  return String(phone || "?").slice(-2);
};
const avatar = (el, c) => {
  el.textContent = c ? initials(c.name, c.wa_id) : "?";
  el.style.background = c ? `hsl(${hue(c.wa_id)} 55% 42%)` : "var(--panel-2)";
};
const fmtPhone = (wa) => (wa ? `+${wa}` : "");
const duration = (secs) => {
  if (secs <= 0) return "0m";
  const h = Math.floor(secs / 3600);
  const m = Math.floor((secs % 3600) / 60);
  return h ? `${h}h ${pad(m)}m` : `${m}m`;
};
const windowLeft = (c) => (c?.last_inbound_at ? c.last_inbound_at + S.windowSecs - nowSec() : -1);

function toast(text, bad = false) {
  const t = $("#toast");
  t.textContent = text;
  t.classList.toggle("bad", bad);
  t.classList.add("show");
  clearTimeout(toast.timer);
  toast.timer = setTimeout(() => t.classList.remove("show"), 2600);
}

async function api(method, path, body) {
  const init = { method, headers: {} };
  if (body instanceof FormData) init.body = body;
  else if (body !== undefined) {
    init.headers["content-type"] = "application/json";
    init.body = JSON.stringify(body);
  }
  const res = await fetch(`/_zapsim/api${path}`, init);
  const text = await res.text();
  let data = null;
  try {
    data = text ? JSON.parse(text) : null;
  } catch {
    data = text;
  }
  if (!res.ok) {
    // Control routes answer {"error": "..."}; uploads answer with a Graph error object.
    const err = data?.error;
    const msg = (typeof err === "string" ? err : err?.error_data?.details || err?.message) || data?.message || `${res.status} ${res.statusText}`;
    throw new Error(msg);
  }
  return data;
}
const guard = (fn) => async (...args) => {
  try {
    await fn(...args);
  } catch (e) {
    toast(e.message, true);
  }
};

// JSON pretty printer with light syntax highlighting (escaped first).
function jsonHtml(value) {
  let text;
  if (typeof value === "string") {
    try {
      text = JSON.stringify(JSON.parse(value), null, 2);
    } catch {
      return esc(value);
    }
  } else text = JSON.stringify(value ?? null, null, 2);
  return esc(text).replace(
    /(&quot;(?:\\.|[^&\\]|&(?!quot;))*&quot;)(\s*:)?|\b(true|false|null)\b|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)/g,
    (m, str, colon, bool, num) => {
      if (str) return colon ? `<span class="k">${str}</span>${colon}` : `<span class="s">${str}</span>`;
      if (bool) return `<span class="b">${bool}</span>`;
      return `<span class="n">${num}</span>`;
    },
  );
}

// ------------------------------------------------------------------ state
async function loadState() {
  const snap = await api("GET", "/state");
  S.clockSkew = snap.now_ms - Date.now();
  S.config = snap.config;
  S.settings = snap.settings;
  S.windowSecs = snap.window_secs;
  S.contacts = new Map(snap.contacts.map((c) => [c.wa_id, c]));
  S.messages = new Map(snap.messages.map((m) => [m.id, m]));
  S.templates = new Map(snap.templates.map((t) => [t.id, t]));
  S.logs = snap.logs.slice(-MAX_ROWS);
  S.hooks = new Map(snap.webhooks.slice(-MAX_ROWS).map((h) => [h.id, h]));
  if (S.active && !S.contacts.has(S.active)) S.active = null;
  if (!S.active) S.active = sortedContacts()[0]?.wa_id ?? null;
  renderAll();
}

function sortedContacts() {
  const last = new Map();
  for (const m of S.messages.values()) last.set(m.wa_id, Math.max(last.get(m.wa_id) ?? 0, m.created_ms));
  return [...S.contacts.values()].sort(
    (a, b) => (last.get(b.wa_id) ?? b.created_at * 1000) - (last.get(a.wa_id) ?? a.created_at * 1000),
  );
}
const chatMessages = (wa) =>
  [...S.messages.values()].filter((m) => m.wa_id === wa).sort((a, b) => a.created_ms - b.created_ms);

// ------------------------------------------------------------------ live events
let source;
let retry = 0;
function connect() {
  source?.close();
  source = new EventSource("/_zapsim/events");
  source.onopen = () => {
    $("#conn").classList.add("on");
    $("#conn").title = "Live";
    if (retry > 0) loadState().catch(() => {});
    retry = 0;
  };
  source.onerror = () => {
    $("#conn").classList.remove("on");
    $("#conn").title = "Reconnecting…";
    source.close();
    retry = Math.min(retry + 1, 6);
    setTimeout(connect, 500 * 2 ** retry);
  };
  source.onmessage = (ev) => {
    let msg;
    try {
      msg = JSON.parse(ev.data);
    } catch {
      return;
    }
    handle(msg.type, msg.data);
  };
}

const typingTimers = new Map(); // wa_id -> timeout that ends "typing…"
function handle(type, data) {
  switch (type) {
    case "contact":
      S.contacts.set(data.wa_id, data);
      if (!S.active) S.active = data.wa_id;
      renderContacts();
      if (data.wa_id === S.active) renderHeader();
      break;
    case "message": {
      const isNew = !S.messages.has(data.id);
      S.messages.set(data.id, data);
      if (isNew && data.wa_id !== S.active && data.direction === "out") {
        S.unread.set(data.wa_id, (S.unread.get(data.wa_id) ?? 0) + 1);
      }
      if (data.direction === "out") S.typing.delete(data.wa_id);
      if (!S.active) S.active = data.wa_id;
      renderContacts();
      if (data.wa_id === S.active) {
        renderHeader();
        renderMessages(isNew);
      }
      break;
    }
    case "typing":
      clearTimeout(typingTimers.get(data.wa_id));
      if (data.active) {
        S.typing.add(data.wa_id);
        // Like WhatsApp, drop the indicator after 25 seconds without a reply.
        typingTimers.set(data.wa_id, setTimeout(() => handle("typing", { wa_id: data.wa_id, active: false }), 25_000));
      } else S.typing.delete(data.wa_id);
      if (data.wa_id === S.active) renderHeader();
      break;
    case "api_log":
      S.logs.push(data);
      if (S.logs.length > MAX_ROWS) S.logs.shift();
      renderLogs();
      break;
    case "webhook":
      S.hooks.set(data.id, data);
      if (S.hooks.size > MAX_ROWS) S.hooks.delete(S.hooks.keys().next().value);
      renderHooks();
      if (openDetail?.kind === "hook" && openDetail.id === data.id) showHook(data.id);
      break;
    case "settings":
      S.settings = data;
      renderSettings();
      renderHooks();
      break;
    case "template":
      S.templates.set(data.id, data);
      renderTemplates();
      break;
    case "reset":
      S.unread.clear();
      S.typing.clear();
    // falls through
    case "resync":
      loadState().catch((e) => toast(e.message, true));
      break;
  }
}

// ------------------------------------------------------------------ rendering
function renderAll() {
  $("#biz").textContent = S.config.business_name
    ? `${S.config.business_name} · ${S.config.display_phone_number}`
    : "Cloud API simulator";
  renderContacts();
  renderHeader();
  renderMessages(true);
  renderLogs();
  renderHooks();
  renderSettings();
  renderTemplates();
  renderSetup();
}

function preview(m) {
  if (!m) return "";
  const c = m.content || {};
  const prefix = m.direction === "out" ? "↩ " : "";
  switch (m.type) {
    case "text":
      return prefix + (c.body ?? "");
    case "template":
      return `${prefix}📋 ${c.rendered?.body ?? c.name}`;
    case "interactive":
      return `${prefix}🔘 ${c.body?.text ?? c.button_reply?.title ?? c.list_reply?.title ?? "Interactive"}`;
    case "button":
      return `🔘 ${c.text ?? ""}`;
    case "reaction":
      return `${prefix}${c.emoji || "reaction removed"}`;
    case "location":
      return `${prefix}📍 ${c.name ?? "Location"}`;
    case "contacts":
      return `${prefix}👤 Contact card`;
    default:
      return `${prefix}📎 ${c.caption ?? c.filename ?? m.type}`;
  }
}

function renderContacts() {
  const list = sortedContacts();
  $("#no-contacts").hidden = list.length > 0;
  const last = new Map();
  for (const m of [...S.messages.values()].sort((a, b) => a.created_ms - b.created_ms)) last.set(m.wa_id, m);
  $("#contacts").innerHTML = list
    .map((c) => {
      const lm = last.get(c.wa_id);
      const open = windowLeft(c) > 0;
      const unread = S.unread.get(c.wa_id);
      return `<li data-wa="${esc(c.wa_id)}" class="${c.wa_id === S.active ? "active" : ""}">
        <div class="avatar" style="background:hsl(${hue(c.wa_id)} 55% 42%)">${esc(initials(c.name, c.wa_id))}</div>
        <div class="meta"><strong>${esc(c.name || fmtPhone(c.wa_id))}</strong><span>${esc(preview(lm) || fmtPhone(c.wa_id))}</span></div>
        <div class="side">${lm ? clock(lm.created_ms) : ""}
          ${unread ? `<span class="badge">${unread}</span>` : `<span class="dot ${open ? "open" : ""}" title="${open ? "Service window open" : "Service window closed"}"></span>`}
        </div></li>`;
    })
    .join("");
}

function renderHeader() {
  const c = S.contacts.get(S.active);
  $("#phone").classList.toggle("disabled", !c);
  avatar($("#chat-avatar"), c);
  $("#chat-name").textContent = c ? c.name || fmtPhone(c.wa_id) : "Select a contact";
  const sub = $("#chat-sub");
  const typing = c && S.typing.has(c.wa_id);
  sub.classList.toggle("typing", !!typing);
  sub.textContent = !c ? "" : typing ? "business is typing…" : fmtPhone(c.wa_id);
  renderWindow();
}

function renderWindow() {
  const c = S.contacts.get(S.active);
  const w = $("#window");
  if (!c) {
    w.textContent = "";
    w.className = "window";
    return;
  }
  const left = windowLeft(c);
  w.className = `window ${left > 0 ? "open" : "closed"}`;
  w.textContent = left > 0 ? `Window open · ${duration(left)}` : "Window closed · template only";
  w.title =
    left > 0
      ? "Free-form messages allowed until the 24h customer service window closes"
      : "Outside the customer service window: only template messages are accepted (131047)";
}

const TICK_SENT = '<svg class="ticks" viewBox="0 0 16 11"><path d="M2 6l3 3 6-7"/></svg>';
const TICK_DOUBLE = (cls) => `<svg class="ticks ${cls}" viewBox="0 0 16 11"><path d="M1 6l3 3 6-7M6 8l1 1 6-7"/></svg>`;
const ticks = (status) => {
  switch (status) {
    case "read":
      return TICK_DOUBLE("read");
    case "delivered":
      return TICK_DOUBLE("");
    case "sent":
      return TICK_SENT;
    case "failed":
      return '<span title="failed">⚠️</span>';
    default:
      return '<span title="pending">🕓</span>';
  }
};

const mediaUrl = (obj) => (obj?.id ? `/_zapsim/media/${encodeURIComponent(obj.id)}` : obj?.link || "");

function mediaHtml(type, obj, mime) {
  const url = mediaUrl(obj);
  const kind = mime ? mime.split("/")[0] : type;
  if (url && (type === "image" || type === "sticker" || kind === "image"))
    return `<img src="${esc(url)}" alt="" loading="lazy">`;
  if (url && (type === "video" || kind === "video")) return `<video src="${esc(url)}" controls preload="metadata"></video>`;
  if (url && (type === "audio" || kind === "audio")) return `<audio src="${esc(url)}" controls preload="metadata"></audio>`;
  return `<a class="doc" href="${esc(url)}" target="_blank" rel="noopener">📄 <span>${esc(obj?.filename || type)}</span></a>`;
}

function interactiveHtml(m, it) {
  let html = "";
  const h = it.header;
  if (h?.type === "text") html += `<div class="header">${esc(h.text)}</div>`;
  else if (h && h[h.type]) html += mediaHtml(h.type, h[h.type]);
  if (it.body?.text) html += `<div class="txt">${esc(it.body.text)}</div>`;
  if (it.footer?.text) html += `<div class="footer">${esc(it.footer.text)}</div>`;
  const choices = [];
  if (it.type === "button") {
    for (const b of it.action?.buttons ?? [])
      choices.push(`<button type="button" data-reply="button_reply" data-msg="${esc(m.id)}" data-id="${esc(b.reply?.id)}" data-title="${esc(b.reply?.title)}">${esc(b.reply?.title)}</button>`);
  } else if (it.type === "list") {
    for (const s of it.action?.sections ?? []) {
      if (s.title) choices.push(`<span class="section">${esc(s.title)}</span>`);
      for (const r of s.rows ?? [])
        choices.push(`<button type="button" data-reply="list_reply" data-msg="${esc(m.id)}" data-id="${esc(r.id)}" data-title="${esc(r.title)}" data-desc="${esc(r.description ?? "")}">${esc(r.title)}${r.description ? `<span class="row-desc">${esc(r.description)}</span>` : ""}</button>`);
    }
  } else if (it.type === "cta_url") {
    const p = it.action?.parameters ?? {};
    choices.push(`<button type="button" data-href="${esc(p.url)}">🔗 ${esc(p.display_text)}</button>`);
  } else if (it.button_reply || it.list_reply) {
    const r = it.button_reply || it.list_reply;
    html += `<div>${esc(r.title)}</div>`;
  }
  if (choices.length) html += `<div class="choices">${choices.join("")}</div>`;
  return html;
}

function templateHtml(c) {
  const r = c.rendered || {};
  let html = `<span class="tag">Template · ${esc(c.name)} · ${esc(c.language?.code ?? "")}</span>`;
  if (r.header_media) html += mediaHtml(r.header_media.type ?? "image", r.header_media);
  if (r.header) html += `<div class="header">${esc(r.header)}</div>`;
  html += `<div class="txt">${esc(r.body ?? "")}</div>`;
  if (r.footer) html += `<div class="footer">${esc(r.footer)}</div>`;
  if (r.buttons?.length)
    html += `<div class="choices">${r.buttons
      .map((b) => {
        const label = typeof b === "string" ? b : b.text;
        const quick = typeof b === "object" && (b.type === "QUICK_REPLY" || b.type === "quick_reply");
        return quick
          ? `<button type="button" data-template-btn="${esc(label)}">${esc(label)}</button>`
          : `<button type="button" disabled>${esc(label)}</button>`;
      })
      .join("")}</div>`;
  return html;
}

function bodyHtml(m) {
  const c = m.content || {};
  switch (m.type) {
    case "text":
      return `<div class="txt">${esc(c.body)}</div>`;
    case "template":
      return templateHtml(c);
    case "interactive":
      return interactiveHtml(m, c);
    case "button":
      return `<span class="tag">Quick reply</span>${esc(c.text)}`;
    case "location": {
      const href = `https://www.openstreetmap.org/?mlat=${encodeURIComponent(c.latitude)}&mlon=${encodeURIComponent(c.longitude)}#map=16/${encodeURIComponent(c.latitude)}/${encodeURIComponent(c.longitude)}`;
      return `<a class="map" href="${href}" target="_blank" rel="noopener">📍 <strong>${esc(c.name || "Location")}</strong><br><span class="muted">${esc(c.address || `${c.latitude}, ${c.longitude}`)}</span></a>`;
    }
    case "contacts":
      return (c.contacts ?? [])
        .map((p) => `👤 <strong>${esc(p.name?.formatted_name ?? "Contact")}</strong> ${esc((p.phones ?? []).map((x) => x.phone).join(", "))}`)
        .join("<br>");
    case "image":
    case "video":
    case "audio":
    case "sticker":
    case "document":
      return mediaHtml(m.type, c, c.mime_type) + (c.caption ? `<div class="txt">${esc(c.caption)}</div>` : "");
    default:
      return `<span class="tag">${esc(m.type)}</span><code>${esc(JSON.stringify(c))}</code>`;
  }
}

function renderMessages(scroll) {
  const box = $("#messages");
  if (!S.active) {
    box.innerHTML = '<p class="empty">Pick a contact, or send a message through the Graph API to any number.</p>';
    return;
  }
  const atBottom = box.scrollHeight - box.scrollTop - box.clientHeight < 80;
  const all = chatMessages(S.active);
  const reactions = new Map();
  for (const m of all) if (m.type === "reaction") reactions.set(`${m.direction}:${m.content?.message_id}`, m.content?.emoji);
  const byId = new Map(all.map((m) => [m.id, m]));
  let html = "";
  let lastDay = "";
  for (const m of all) {
    if (m.type === "reaction") continue;
    const day = dayLabel(m.created_ms);
    if (day !== lastDay) {
      html += `<div class="day">${esc(day)}</div>`;
      lastDay = day;
    }
    const emojis = [reactions.get(`in:${m.id}`), reactions.get(`out:${m.id}`)].filter(Boolean);
    const quoted = m.context ? byId.get(m.context) : null; // context is the quoted message id
    const failed = m.status === "failed";
    const errs = (m.errors ?? []).map((e) => `<div class="err">${esc(e.code)} · ${esc(e.title || e.message)}</div>`).join("");
    html += `<div class="msg ${m.direction}${failed ? " failed" : ""}${emojis.length ? " has-reaction" : ""}" data-id="${esc(m.id)}">
      ${m.direction === "out" ? `<button type="button" class="react-btn" data-react="${esc(m.id)}" title="React as the customer">🙂</button>` : ""}
      ${quoted ? `<div class="quote">${esc(preview(quoted))}</div>` : ""}
      ${bodyHtml(m)}${errs}
      <div class="foot">${m.category ? `<span title="pricing category">${esc(m.category)}</span> · ` : ""}${clock(m.created_ms)}${m.direction === "out" ? ` ${ticks(m.status)}` : ""}</div>
      ${emojis.length ? `<span class="reactions">${emojis.map(esc).join(" ")}</span>` : ""}
    </div>`;
  }
  box.innerHTML = html || '<p class="empty">No messages yet. Type below to message the business as this customer.</p>';
  if (scroll || atBottom) box.scrollTop = box.scrollHeight;
}

function statusPill(code) {
  const cls = code >= 500 || code === 0 ? "bad" : code >= 400 ? "warn" : "ok";
  return `<span class="pill ${cls}">${code || "ERR"}</span>`;
}

function renderLogs() {
  const n = S.logs.length;
  $("#count-api").textContent = n ? String(n) : "";
  $("#no-logs").hidden = n > 0;
  $("#logs").innerHTML = S.logs
    .slice()
    .reverse()
    .map((l) => {
      const err = l.response?.error;
      const sub = err ? `${err.code} · ${err.message}` : l.request?.type ? `type: ${l.request.type}${l.request.to ? ` → ${l.request.to}` : ""}` : "";
      return `<li data-log="${esc(l.id)}"><div class="log-line"><span class="pill method">${esc(l.method)}</span>${statusPill(l.status)}
        <span class="path">${esc(l.path)}</span><time>${clockSec(l.at_ms)}</time></div>
        ${sub ? `<div class="log-sub">${esc(sub)}</div>` : ""}</li>`;
    })
    .join("");
}

const HOOK_STATE = {
  delivered: "ok",
  pending: "",
  retrying: "warn",
  failed: "bad",
  dropped: "warn",
  no_url: "",
};
function renderHooks() {
  const list = [...S.hooks.values()].sort((a, b) => b.created_ms - a.created_ms);
  $("#count-hooks").textContent = list.length ? String(list.length) : "";
  $("#no-hooks").hidden = list.length > 0;
  const url = S.settings.webhook_url;
  const target = $("#hook-target");
  target.classList.toggle("missing", !url);
  target.textContent = url ? `→ ${url}` : "No webhook URL configured: deliveries are recorded but not sent. Set one in Setup.";
  $("#hooks").innerHTML = list
    .map((h) => {
      const last = h.attempts?.[h.attempts.length - 1];
      return `<li data-hook="${esc(h.id)}"><div class="log-line"><span class="pill method">${esc(h.kind)}</span>
        <span class="pill ${HOOK_STATE[h.state] ?? ""}">${esc(h.state.replace("_", " "))}</span>
        <span class="path">${esc(h.summary)}</span><time>${clockSec(h.created_ms)}</time></div>
        ${last ? `<div class="log-sub">${h.attempts.length} attempt${h.attempts.length > 1 ? "s" : ""} · last: ${last.status ? `HTTP ${last.status}` : esc(last.error || "—")} in ${last.duration_ms}ms</div>` : ""}</li>`;
    })
    .join("");
}

function renderSettings() {
  const ch = S.settings.chaos || {};
  const form = $("#chaos");
  for (const key of ["webhook_delay_ms", "duplicate_rate", "drop_rate", "fail_rate"]) {
    if (document.activeElement !== form.elements[key]) form.elements[key].value = ch[key] ?? 0;
    paintOutput(key);
  }
  const armed = ch.next_error;
  $("#armed").textContent = !armed
    ? ""
    : armed.count > 1
      ? `Armed: the next ${armed.count} Graph requests fail with ${armed.code}.`
      : `Armed: the next Graph request fails with ${armed.code}.`;
  const url = $("#webhook-url");
  if (document.activeElement !== url) url.value = S.settings.webhook_url ?? "";
  $("#auto-read").checked = !!S.settings.auto_read;
}
function paintOutput(key) {
  const v = Number($("#chaos").elements[key].value);
  $(`output[data-for="${key}"]`).textContent = key === "webhook_delay_ms" ? (v ? `${(v / 1000).toFixed(2)}s` : "off") : v ? `${Math.round(v * 100)}%` : "off";
}

function renderTemplates() {
  const list = [...S.templates.values()].sort((a, b) => a.name.localeCompare(b.name));
  $("#templates").innerHTML =
    list
      .map((t) => {
        const body = (t.components ?? []).find((c) => c.type === "BODY")?.text ?? "";
        const cls = t.status === "APPROVED" ? "ok" : t.status === "REJECTED" ? "bad" : "warn";
        return `<li><div class="log-line"><strong class="path">${esc(t.name)}</strong><span class="pill">${esc(t.language)}</span><span class="pill">${esc(t.category)}</span><span class="pill ${cls}">${esc(t.status)}</span></div>
        <div class="log-sub">${esc(body)}</div></li>`;
      })
      .join("") || '<li class="muted">No templates.</li>';
}

function renderSetup() {
  const c = S.config;
  const graph = `${c.base_url}/${GRAPH_VERSION}`;
  const rows = [
    ["Base URL", graph],
    ["Phone number ID", c.phone_number_id],
    ["WABA ID", c.waba_id],
    ["Access token", c.access_token_required ? "must match --access-token" : "any non-empty Bearer token"],
    ["App secret", c.app_secret],
    ["Verify token", c.verify_token],
    ["Rate limit", c.rate_limit ? `${c.rate_limit} req/s` : "off"],
  ];
  $("#creds").innerHTML = rows.map(([k, v]) => `<dt>${esc(k)}</dt><dd title="Click to copy">${esc(v)}</dd>`).join("");
  // The page never receives the token itself: with --access-token set, the sample shows where it goes.
  const token = c.access_token_required ? "<your --access-token>" : "test";
  $("#curl").textContent = `curl -s ${graph}/${c.phone_number_id}/messages \\
  -H 'Authorization: Bearer ${token}' \\
  -H 'Content-Type: application/json' \\
  -d '{
    "messaging_product": "whatsapp",
    "to": "5511999990001",
    "type": "template",
    "template": { "name": "hello_world", "language": { "code": "en_US" } }
  }'`;
}

// ------------------------------------------------------------------ detail dialog
let openDetail = null;
function dialog(title, html, ref) {
  openDetail = ref;
  $("#detail-title").textContent = title;
  $("#detail-body").innerHTML = html;
  const d = $("#detail");
  if (!d.open) d.showModal();
}
$("#detail").addEventListener("close", () => (openDetail = null));

function showLog(id) {
  const l = S.logs.find((x) => x.id === id);
  if (!l) return;
  dialog(
    `${l.method} ${l.path}`,
    `<h4>Response <span>${statusPill(l.status)} · ${l.duration_ms}ms</span></h4><pre class="code json">${jsonHtml(l.response)}</pre>
     <h4>Request</h4><pre class="code json">${jsonHtml(l.request)}</pre>`,
    { kind: "log", id },
  );
}

function showHook(id) {
  const h = S.hooks.get(id);
  if (!h) return;
  const attempts = (h.attempts ?? [])
    .map((a) => `<li>${clockSec(a.at_ms)} · ${a.status ? `HTTP ${a.status}` : esc(a.error || "error")} · ${a.duration_ms}ms${a.duplicate ? " · duplicate" : ""}${a.error && a.status ? ` · ${esc(a.error)}` : ""}</li>`)
    .join("");
  dialog(
    `${h.kind} webhook · ${h.state.replace("_", " ")}`,
    `<h4>Target <button type="button" class="ghost small" data-replay="${esc(h.id)}">Replay</button></h4>
     <pre class="code">POST ${esc(h.url || "(no webhook URL)")}\nX-Hub-Signature-256: ${esc(h.signature)}</pre>
     <h4>Attempts</h4>${attempts ? `<ul class="attempts">${attempts}</ul>` : '<p class="muted">Not sent yet.</p>'}
     <h4>Payload</h4><pre class="code json">${jsonHtml(h.payload)}</pre>`,
    { kind: "hook", id },
  );
}

// ------------------------------------------------------------------ actions
const inbound = (payload) => api("POST", "/inbound", { from: S.active, ...payload });

function selectContact(wa) {
  S.active = wa;
  S.unread.delete(wa);
  renderContacts();
  renderHeader();
  renderMessages(true);
  $("#text").focus();
}

$("#contacts").addEventListener("click", (e) => {
  const li = e.target.closest("li[data-wa]");
  if (li) selectContact(li.dataset.wa);
});

$("#new-contact").addEventListener(
  "submit",
  guard(async (e) => {
    e.preventDefault();
    const f = e.target;
    const c = await api("POST", "/contacts", { phone: f.phone.value, name: f.name.value || undefined });
    S.contacts.set(c.wa_id, c);
    f.reset();
    selectContact(c.wa_id);
  }),
);

$("#composer").addEventListener(
  "submit",
  guard(async (e) => {
    e.preventDefault();
    const input = $("#text");
    const text = input.value.trim();
    if (!text || !S.active) return;
    input.value = "";
    await inbound({ type: "text", text });
  }),
);

$("#file").addEventListener(
  "change",
  guard(async (e) => {
    const file = e.target.files[0];
    e.target.value = "";
    if (!file || !S.active) return;
    const fd = new FormData();
    fd.append("messaging_product", "whatsapp");
    fd.append("type", file.type || "application/octet-stream");
    fd.append("file", file);
    const media = await api("POST", "/media", fd);
    const kind = /^image\//.test(file.type) ? "image" : /^video\//.test(file.type) ? "video" : /^audio\//.test(file.type) ? "audio" : "document";
    const caption = $("#text").value.trim();
    $("#text").value = "";
    const obj = { id: media.id };
    if (caption && kind !== "audio") obj.caption = caption;
    if (kind === "document") obj.filename = file.name;
    await inbound({ type: kind, [kind]: obj });
  }),
);

$("#btn-location").addEventListener(
  "click",
  guard(async () => {
    if (!S.active) return;
    // A handful of landmarks so demos look alive.
    const spots = [
      { latitude: -23.5614, longitude: -46.6559, name: "Av. Paulista", address: "São Paulo, SP" },
      { latitude: -22.9519, longitude: -43.2105, name: "Cristo Redentor", address: "Rio de Janeiro, RJ" },
      { latitude: -29.1685, longitude: -51.1794, name: "Centro", address: "Caxias do Sul, RS" },
    ];
    await inbound({ type: "location", location: spots[Math.floor(Math.random() * spots.length)] });
  }),
);

$("#messages").addEventListener(
  "click",
  guard(async (e) => {
    const btn = e.target.closest("button");
    if (!btn) return;
    if (btn.dataset.reply) {
      const kind = btn.dataset.reply;
      const reply = { id: btn.dataset.id, title: btn.dataset.title };
      if (kind === "list_reply" && btn.dataset.desc) reply.description = btn.dataset.desc;
      await inbound({ type: "interactive", interactive: { type: kind, [kind]: reply }, context: { id: btn.dataset.msg } });
    } else if (btn.dataset.templateBtn !== undefined) {
      const msg = btn.closest(".msg")?.dataset.id;
      const label = btn.dataset.templateBtn;
      await inbound({ type: "button", button: { payload: label, text: label }, context: msg ? { id: msg } : undefined });
    } else if (btn.dataset.react) {
      const choice = prompt("React with which emoji? (empty removes the reaction)", "👍");
      if (choice === null) return;
      await inbound({ type: "reaction", reaction: { message_id: btn.dataset.react, emoji: choice.trim() } });
    } else if (btn.dataset.href) {
      window.open(btn.dataset.href, "_blank", "noopener");
    }
  }),
);

$("#btn-read").addEventListener(
  "click",
  guard(async () => {
    if (!S.active) return;
    const r = await api("POST", `/contacts/${encodeURIComponent(S.active)}/read`);
    toast(r?.updated ? `Marked ${r.updated} message${r.updated > 1 ? "s" : ""} as read` : "Customer read everything");
  }),
);
$("#btn-expire").addEventListener(
  "click",
  guard(async () => {
    if (!S.active) return;
    await api("POST", `/contacts/${encodeURIComponent(S.active)}/expire-window`);
    toast("Service window closed: free-form sends will now fail with 131047");
  }),
);

// Tabs
$$(".tabs button").forEach((b) =>
  b.addEventListener("click", () => {
    $$(".tabs button").forEach((x) => x.classList.toggle("active", x === b));
    $$(".tab").forEach((t) => t.classList.toggle("active", t.id === `tab-${b.dataset.tab}`));
  }),
);

$("#logs").addEventListener("click", (e) => {
  const li = e.target.closest("li[data-log]");
  if (li) showLog(li.dataset.log);
});
$("#hooks").addEventListener("click", (e) => {
  const li = e.target.closest("li[data-hook]");
  if (li) showHook(li.dataset.hook);
});
$("#detail-body").addEventListener(
  "click",
  guard(async (e) => {
    const btn = e.target.closest("[data-replay]");
    if (!btn) return;
    e.preventDefault();
    const r = await api("POST", `/webhooks/${encodeURIComponent(btn.dataset.replay)}/replay`);
    toast("Webhook replayed");
    if (r?.webhook_id) setTimeout(() => S.hooks.has(r.webhook_id) && showHook(r.webhook_id), 50);
  }),
);

// Chaos
const putSettings = (patch) => api("PUT", "/settings", patch);
let chaosTimer;
$("#chaos").addEventListener("input", (e) => {
  const key = e.target.name;
  if (!["webhook_delay_ms", "duplicate_rate", "drop_rate", "fail_rate"].includes(key)) return;
  paintOutput(key);
  clearTimeout(chaosTimer);
  const value = Number(e.target.value);
  chaosTimer = setTimeout(guard(() => putSettings({ chaos: { [key]: value } })), 150);
});
$("#btn-next-error").addEventListener(
  "click",
  guard(async () => {
    const f = $("#chaos");
    const count = Math.max(1, Number(f.next_count.value) || 1);
    await putSettings({ chaos: { next_error: { code: Number(f.next_code.value), count } } });
    toast("Armed");
  }),
);
$("#btn-chaos-reset").addEventListener(
  "click",
  guard(async () => {
    await putSettings({ chaos: { webhook_delay_ms: 0, duplicate_rate: 0, drop_rate: 0, fail_rate: 0, next_error: null } });
    toast("Chaos off");
  }),
);

// Setup
$("#btn-save-url").addEventListener(
  "click",
  guard(async () => {
    await putSettings({ webhook_url: $("#webhook-url").value.trim() });
    toast("Webhook URL saved");
  }),
);
$("#webhook-url").addEventListener("keydown", (e) => {
  if (e.key === "Enter") $("#btn-save-url").click();
});
$("#btn-verify").addEventListener(
  "click",
  guard(async () => {
    const out = $("#verify-result");
    out.textContent = "Running GET handshake…";
    const r = await api("POST", "/verify");
    out.textContent = `${r.ok ? "✅" : "❌"} ${r.message}`;
  }),
);
$("#auto-read").addEventListener(
  "change",
  guard(async (e) => putSettings({ auto_read: e.target.checked })),
);
const copy = async (text) => {
  try {
    await navigator.clipboard.writeText(text);
    toast("Copied");
  } catch {
    toast("Clipboard unavailable", true);
  }
};
$("#btn-copy-curl").addEventListener("click", () => copy($("#curl").textContent));
$("#creds").addEventListener("click", (e) => {
  if (e.target.tagName === "DD") copy(e.target.textContent);
});
$("#btn-reset").addEventListener(
  "click",
  guard(async () => {
    if (!confirm("Delete every contact, message, log and webhook? Templates go back to the defaults.")) return;
    await api("POST", "/reset");
    S.active = null;
    S.unread.clear();
    toast("All data reset");
  }),
);

// The window countdown and contact dots tick without server events.
setInterval(() => {
  renderWindow();
  renderContacts();
}, 30_000);

loadState()
  .catch((e) => toast(`Could not load state: ${e.message}`, true))
  .finally(connect);
