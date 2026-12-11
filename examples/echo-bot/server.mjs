// Minimal WhatsApp bot that runs unchanged against zapsim or the real Cloud API.
//
//   node examples/echo-bot/server.mjs
//   zapsim --webhook-url http://localhost:3000/webhook
//
// Zero dependencies (Node 18+). Point GRAPH_URL at https://graph.facebook.com
// and set the real credentials to go live.

import { createServer } from "node:http";
import { createHmac, timingSafeEqual } from "node:crypto";

const PORT = Number(process.env.PORT ?? 3000);
const GRAPH_URL = process.env.GRAPH_URL ?? "http://127.0.0.1:4004";
const GRAPH_VERSION = process.env.GRAPH_VERSION ?? "v23.0";
const PHONE_NUMBER_ID = process.env.PHONE_NUMBER_ID ?? "100000000000001";
const ACCESS_TOKEN = process.env.ACCESS_TOKEN ?? "test-token";
const APP_SECRET = process.env.APP_SECRET ?? "zapsim-app-secret";
const VERIFY_TOKEN = process.env.VERIFY_TOKEN ?? "zapsim-verify-token";

const deliveries = new Map(); // duplicates share the result of the first delivery

async function graph(body) {
  const res = await fetch(`${GRAPH_URL}/${GRAPH_VERSION}/${PHONE_NUMBER_ID}/messages`, {
    method: "POST",
    headers: { authorization: `Bearer ${ACCESS_TOKEN}`, "content-type": "application/json" },
    body: JSON.stringify({ messaging_product: "whatsapp", ...body }),
  });
  const json = await res.json();
  if (!res.ok) throw new Error(`Graph HTTP ${res.status}: ${json.error?.message ?? res.statusText}`);
  return json;
}

const send = (to, type, payload, context) =>
  graph({ recipient_type: "individual", to, type, [type]: payload, ...(context && { context: { message_id: context } }) });

const menu = (to) =>
  send(to, "interactive", {
    type: "button",
    header: { type: "text", text: "Acme Store" },
    body: { text: "How can we help you today?" },
    footer: { text: "Demo bot running on zapsim" },
    action: {
      buttons: [
        { type: "reply", reply: { id: "track", title: "Track my order" } },
        { type: "reply", reply: { id: "catalog", title: "See catalog" } },
        { type: "reply", reply: { id: "human", title: "Talk to a human" } },
      ],
    },
  });

const catalog = (to) =>
  send(to, "interactive", {
    type: "list",
    body: { text: "Pick a category" },
    action: {
      button: "Categories",
      sections: [
        {
          title: "Popular",
          rows: [
            { id: "sneakers", title: "Sneakers", description: "New season drops" },
            { id: "hoodies", title: "Hoodies", description: "From $39" },
          ],
        },
        { title: "Other", rows: [{ id: "gift", title: "Gift cards" }] },
      ],
    },
  });

function onMessage(msg) {
  if (!deliveries.has(msg.id)) {
    const delivery = replyToMessage(msg).then(() => undefined).catch((error) => {
      deliveries.delete(msg.id);
      throw error;
    });
    deliveries.set(msg.id, delivery);
  }
  return deliveries.get(msg.id);
}

async function replyToMessage(msg) {
  const from = msg.from;

  // Blue ticks + "typing…" while we think.
  await graph({ status: "read", message_id: msg.id, typing_indicator: { type: "text" } });
  await new Promise((r) => setTimeout(r, 600));

  const reply = msg.interactive?.button_reply ?? msg.interactive?.list_reply;
  if (reply?.id === "track") return send(from, "text", { body: "Order #4821 left the warehouse 🚚 ETA: tomorrow." });
  if (reply?.id === "catalog") return catalog(from);
  if (reply?.id === "human") return send(from, "text", { body: "Connecting you with an agent… 👩‍💼" });
  if (reply) return send(from, "text", { body: `Great choice: ${reply.title}!` }, msg.id);

  switch (msg.type) {
    case "text": {
      const text = msg.text.body.trim();
      // \b is ASCII-only, so it never matches after "á": check for a following letter instead.
      if (/^(hi|hello|oi|ol[aá]|menu)(?![\p{L}\p{N}_])/iu.test(text)) return menu(from);
      return send(from, "text", { body: `You said: “${text}”. Type *menu* to see options.` }, msg.id);
    }
    case "button":
      return send(from, "text", { body: `Got it: ${msg.button.text}` });
    case "location":
      return send(from, "text", { body: `Nice spot! ${msg.location.name ?? ""} (${msg.location.latitude}, ${msg.location.longitude})` });
    case "image":
    case "document":
    case "video":
    case "audio":
      return send(from, "reaction", { message_id: msg.id, emoji: "👍" });
    case "reaction":
      return; // ignore customer reactions
    default:
      return send(from, "text", { body: `Unsupported message type: ${msg.type}` });
  }
}

function validSignature(raw, header) {
  if (!header?.startsWith("sha256=")) return false;
  const expected = Buffer.from(`sha256=${createHmac("sha256", APP_SECRET).update(raw).digest("hex")}`);
  const got = Buffer.from(header);
  return got.length === expected.length && timingSafeEqual(got, expected);
}

createServer(async (req, res) => {
  const url = new URL(req.url, `http://${req.headers.host}`);
  if (url.pathname !== "/webhook") return res.writeHead(404).end();

  if (req.method === "GET") {
    const ok = url.searchParams.get("hub.mode") === "subscribe" && url.searchParams.get("hub.verify_token") === VERIFY_TOKEN;
    return ok ? res.writeHead(200).end(url.searchParams.get("hub.challenge")) : res.writeHead(403).end();
  }

  const chunks = [];
  for await (const c of req) chunks.push(c);
  const raw = Buffer.concat(chunks);
  if (!validSignature(raw, req.headers["x-hub-signature-256"])) return res.writeHead(401).end("bad signature");

  let body;
  try {
    body = JSON.parse(raw);
  } catch {
    return res.writeHead(400).end("invalid JSON");
  }
  const pending = [];
  for (const entry of body.entry ?? [])
    for (const change of entry.changes ?? []) {
      const value = change.value ?? {};
      for (const msg of value.messages ?? []) pending.push(onMessage(msg));
      for (const st of value.statuses ?? []) console.log(`status ${st.id.slice(-8)} → ${st.status}`);
    }
  try {
    await Promise.all(pending);
    res.writeHead(200).end();
  } catch (error) {
    console.error(error.message);
    res.writeHead(503).end("retry delivery");
  }
}).listen(PORT, () => console.log(`echo-bot listening on http://localhost:${PORT}/webhook`));
