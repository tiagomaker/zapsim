<div align="center">

# zapsim

**A local WhatsApp Cloud API simulator for developers.**
Point your bot at `localhost`, chat with it from a phone-like UI, and watch every signed webhook — no Meta app, no test numbers, no tunnels.

[![CI](https://github.com/tiagomaker/zapsim/actions/workflows/ci.yml/badge.svg)](https://github.com/tiagomaker/zapsim/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/tiagomaker/zapsim?sort=semver)](https://github.com/tiagomaker/zapsim/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
![Rust 1.88+](https://img.shields.io/badge/rust-1.88%2B-orange.svg)

[Português](README.pt-BR.md) · [Quickstart](#quickstart) · [API coverage](#api-coverage) · [Control API](#control-api) · [Chaos testing](#chaos-testing)

<img src="docs/demo.gif" alt="zapsim demo: a customer chats with an echo bot, picks an item from an interactive list, and the signed webhook is inspected" width="900">

</div>

> [!NOTE]
> zapsim is an independent open-source project. It is **not affiliated with, endorsed by, or sponsored by Meta or WhatsApp**. "WhatsApp" is a trademark of its owner and is used here only to describe API compatibility.

## Why

Building on the WhatsApp Cloud API usually means a Meta developer app, a test number limited to five recipients, an ngrok tunnel for webhooks, and real phones to click buttons. Edge cases (rate limits, the 24-hour window, a template that is still pending) are hard to reproduce on demand.

zapsim is a single ~6 MB binary that speaks the same HTTP contract as `graph.facebook.com`:

- your code sends messages with the **same requests** it will send in production — only the base URL changes;
- zapsim delivers **webhooks signed with `X-Hub-Signature-256`**, with realistic `sent → delivered → read` status updates;
- a built-in **web UI** plays the customer: reply, tap buttons, pick list rows, react, send media and locations;
- a **control API** lets your test suite do the same thing headlessly, and inject failures.

## Features

- 📨 **Messages API**: text, image, video, audio, document, sticker, location, contacts, interactive (`button`, `list`, `cta_url`), template and reaction messages, plus mark-as-read with typing indicator.
- ✅ **Strict validation** that mirrors Graph error responses (`code`, `error_subcode`, `fbtrace_id`, `error_data.details`) — catch malformed payloads before production does.
- 🔏 **Signed webhooks** (`HMAC-SHA256` over the raw body, keyed by your app secret), retries with exponential backoff, a delivery log and one-click replay.
- 🕐 **Business rules**: 24-hour customer service window (`131047`), template-only outside the window, per-number rate limiting (`130429`), pricing/conversation objects on statuses.
- 🧩 **Templates**: create via the API (they go `PENDING → APPROVED` and fire `message_template_status_update`), or load your real ones from a JSON export. Parameter counts are validated.
- 🖼️ **Media**: upload, retrieve the URL, download, delete — files are kept in memory and served back to your bot.
- 💥 **Chaos mode**: webhook latency, duplicates, drops, random `131026` failures, or "the next N calls fail with code X".
- 🖥️ **Phone-style UI** with live updates over SSE, webhook inspector (headers, payload, HMAC, response, attempts) and a chaos panel.
- 🇧🇷 **Brazilian quirks**: optional legacy `wa_id` without the 9th digit, to test the classic number-matching bug.
- 🦀 Written in Rust (axum + tokio). Single static binary, Docker image, zero runtime dependencies.

## Quickstart

```bash
# 1. Start zapsim and tell it where your bot listens for webhooks
zapsim --webhook-url http://localhost:3000/webhook

# 2. Open the simulator
open http://127.0.0.1:4004        # or just click the link in the terminal
```

In your bot, replace the Graph base URL:

```diff
- const GRAPH = "https://graph.facebook.com/v23.0";
+ const GRAPH = process.env.GRAPH_URL ?? "https://graph.facebook.com/v23.0"; // http://127.0.0.1:4004/v23.0
```

Then send a message exactly as you would in production:

```bash
curl -s http://127.0.0.1:4004/v23.0/100000000000001/messages \
  -H "Authorization: Bearer anything" \
  -H "Content-Type: application/json" \
  -d '{
    "messaging_product": "whatsapp",
    "to": "5511988881234",
    "type": "text",
    "text": { "body": "Hello from my bot 👋" }
  }'
```

```json
{
  "messaging_product": "whatsapp",
  "contacts": [{ "input": "5511988881234", "wa_id": "5511988881234" }],
  "messages": [{ "id": "wamid.HBgM..." }]
}
```

Wait — that number never messaged you, so in production this fails. zapsim knows that too: free-form messages outside the 24-hour window get error `131047`. Make the customer write first (in the UI, or with `POST /_zapsim/api/inbound`), or send a template.

### Try it with the example bot

[`examples/echo-bot`](examples/echo-bot/server.mjs) is a zero-dependency Node 18+ bot that verifies signatures and answers with menus, lists and reactions:

```bash
zapsim --webhook-url http://127.0.0.1:3000/webhook &
node examples/echo-bot/server.mjs
# open http://127.0.0.1:4004, pick a contact and type "menu"
```

## Install

**Prebuilt binaries** (Linux x86_64/arm64 musl, macOS Intel/Apple Silicon, Windows x86_64) are attached to every [release](https://github.com/tiagomaker/zapsim/releases).

**Docker**

```bash
docker run --rm -p 4004:4004 ghcr.io/tiagomaker/zapsim \
  --webhook-url http://host.docker.internal:3000/webhook
```

The image listens on `0.0.0.0:4004` (`ZAPSIM_ADDR`). On Linux, add `--add-host=host.docker.internal:host-gateway`.

**From source** (Rust 1.88+)

```bash
cargo install --git https://github.com/tiagomaker/zapsim --locked
```

## Configuration

Every flag can also be set through an environment variable.

| Flag | Env | Default | Description |
|---|---|---|---|
| `--addr` | `ZAPSIM_ADDR` | `127.0.0.1:4004` | Address to listen on. |
| `-w, --webhook-url` | `ZAPSIM_WEBHOOK_URL` | — | Where webhooks are POSTed. Can be changed later in the UI. |
| `--app-secret` | `ZAPSIM_APP_SECRET` | `zapsim-app-secret` | Key for `X-Hub-Signature-256`. |
| `--verify-token` | `ZAPSIM_VERIFY_TOKEN` | `zapsim-verify-token` | Sent as `hub.verify_token` in the verification handshake. |
| `--access-token` | `ZAPSIM_ACCESS_TOKEN` | — | Required bearer token. When unset, any non-empty token is accepted. |
| `--phone-number-id` | `ZAPSIM_PHONE_NUMBER_ID` | `100000000000001` | ID of the simulated business number. |
| `--waba-id` | `ZAPSIM_WABA_ID` | `200000000000001` | WhatsApp Business Account ID. |
| `--display-phone-number` | `ZAPSIM_DISPLAY_PHONE` | `+55 11 4004-0000` | Number shown in webhook metadata. |
| `--business-name` | `ZAPSIM_BUSINESS_NAME` | `Acme Store` | Name shown in the UI. |
| `--rate-limit` | `ZAPSIM_RATE_LIMIT` | `80` | Messages per second per number (`0` disables). |
| `--status-delay-ms` | `ZAPSIM_STATUS_DELAY_MS` | `700` | Delay between `sent`, `delivered` and `read`. |
| `--auto-read` | `ZAPSIM_AUTO_READ` | `false` | Customers read messages automatically. |
| `--window-hours` | `ZAPSIM_WINDOW_HOURS` | `24` | Length of the customer service window. |
| `--br-legacy-wa-id` | `ZAPSIM_BR_LEGACY_WA_ID` | `false` | Report Brazilian mobiles without the 9th digit in `wa_id`. |
| `--verify-on-start` | `ZAPSIM_VERIFY_ON_START` | `false` | Run the `hub.challenge` handshake on startup. |
| `--webhook-max-attempts` | `ZAPSIM_WEBHOOK_MAX_ATTEMPTS` | `5` | Delivery attempts before giving up. |
| `--retry-base-ms` | `ZAPSIM_RETRY_BASE_MS` | `1000` | Base for exponential retry backoff. |
| `--templates` | `ZAPSIM_TEMPLATES` | — | JSON file with templates (an array, or the `{"data": [...]}` returned by `GET /message_templates`). |
| `--public-url` | `ZAPSIM_PUBLIC_URL` | — | Base URL used in media links when zapsim sits behind a proxy. |

Run `zapsim --help` for the authoritative list.

## API coverage

Requests accept any Graph version segment (`v19.0` … `v23.0`) and are authenticated with `Authorization: Bearer <token>`.

| Method | Path | Notes |
|---|---|---|
| `POST` | `/{version}/{phone-number-id}/messages` | Send messages and mark as read. |
| `POST` | `/{version}/{phone-number-id}/media` | Multipart upload (`file`, `type`, `messaging_product`). |
| `GET` | `/{version}/{media-id}` | Media URL, MIME type, SHA-256 and size. |
| `DELETE` | `/{version}/{media-id}` | Delete media. |
| `GET` | `/{version}/{phone-number-id}` | Phone number details. |
| `GET` | `/{version}/{waba-id}/phone_numbers` | List phone numbers. |
| `GET` | `/{version}/{waba-id}/message_templates` | List templates (optional `name` filter). |
| `POST` | `/{version}/{waba-id}/message_templates` | Create a template (`PENDING`, approved shortly after). |

**Message types:** `text` (with `preview_url`), `image`, `video`, `audio`, `document`, `sticker` (by `id` or `link`), `location`, `contacts`, `interactive` (`button`, `list`, `cta_url`), `template` (header/body/button parameters), `reaction` (including removal with an empty emoji), and replies via `context.message_id`.

**Webhooks sent to your bot:** inbound `messages` (text, media, location, reactions, button and list replies, template quick replies), `statuses` (`sent`, `delivered`, `read`, `failed` with `errors[]`, `pricing` and `conversation`), and `message_template_status_update`.

**Built-in templates:** `hello_world` (no parameters), `order_update` (`{{1}}` name, `{{2}}` order) and `otp_code` (`{{1}}` code, with a copy-code button).

### Error codes

Any code can also be forced with chaos `next_error`.

| Code | When |
|---|---|
| `100` | Invalid parameter — malformed JSON, missing `messaging_product` or `to`, unsupported message type, unknown media or object IDs, missing or unknown `parameter_name` in a template with named parameters. |
| `190` | Missing or invalid access token. |
| `130429` | Rate limit hit (`--rate-limit`). |
| `131008` | Required parameter is missing. |
| `131009` | Parameter value is not valid (e.g. too many buttons, text too long). |
| `131016` | Service unavailable (via chaos `next_error`). |
| `131026` | Message undeliverable (chaos `fail_rate`). |
| `131047` | Re-engagement message: more than 24 hours since the customer last replied. |
| `131056` | Pair rate limit: too many messages to the same user (via chaos `next_error`). |
| `132000` | Template parameter count mismatch. |
| `132001` | Template does not exist in that language, or is not approved. |
| `133010` | Phone number not registered (via chaos `next_error`). |

## Control API

Everything the UI does is available over HTTP, which makes zapsim easy to drive from integration tests.

| Method | Path | Body / query |
|---|---|---|
| `GET` | `/_zapsim/api/state` | Contacts, messages, webhooks, templates and settings. |
| `POST` | `/_zapsim/api/contacts` | `{"phone": "+55 11 98888-1234", "name": "Rafael"}` |
| `POST` | `/_zapsim/api/inbound` | A customer message (see below). |
| `POST` | `/_zapsim/api/media` | Multipart upload, for inbound media. |
| `GET` | `/_zapsim/api/messages?wa_id=…` | Conversation history. |
| `POST` | `/_zapsim/api/contacts/{wa_id}/read` | Customer reads everything (fires `read` statuses). |
| `POST` | `/_zapsim/api/contacts/{wa_id}/expire-window` | Close the 24-hour window. |
| `PUT` | `/_zapsim/api/settings` | `{"webhook_url": …, "auto_read": …, "chaos": {…}}` |
| `POST` | `/_zapsim/api/verify` | Run the webhook verification handshake now. |
| `POST` | `/_zapsim/api/webhooks/{id}/replay` | Re-deliver a logged webhook. |
| `POST` | `/_zapsim/api/reset` | Clear all state. Templates go back to the ones at startup, `--templates` included. |
| `GET` | `/_zapsim/events` | Server-sent events stream used by the UI. |

Inbound messages mirror the webhook shape, with shortcuts (`text` may be a plain string; media only needs the uploaded `id`):

```bash
API=http://127.0.0.1:4004/_zapsim/api

# a text message
curl -s $API/inbound -H 'content-type: application/json' \
  -d '{"from": "5511988881234", "name": "Rafael", "text": "hi, is the store open?"}'

# tapping a reply button on a previous message
curl -s $API/inbound -H 'content-type: application/json' -d '{
  "from": "5511988881234",
  "type": "interactive",
  "interactive": { "type": "button_reply", "button_reply": { "id": "catalog", "title": "See catalog" } },
  "context": { "id": "wamid.HBgM..." }
}'
```

Supported inbound types: `text`, `interactive` (`button_reply`, `list_reply`), `button`, `reaction`, `location`, `image`, `audio`, `video`, `document`, `sticker`.

### Example: an integration test

```js
// Your bot under test runs with GRAPH_URL=http://127.0.0.1:4004/v23.0
const API = "http://127.0.0.1:4004/_zapsim/api";
const post = (path, body) =>
  fetch(API + path, { method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify(body) });

await post("/reset", {});
await post("/inbound", { from: "5511988881234", text: "menu" });
await new Promise((r) => setTimeout(r, 500));

const { data } = await (await fetch(`${API}/messages?wa_id=5511988881234`)).json();
const reply = data.find((m) => m.direction === "out");
assert.equal(reply.type, "interactive");
```

## Chaos testing

```bash
# 30% of webhooks arrive twice, 10% never arrive, each delivery waits 1.5 s
curl -X PUT http://127.0.0.1:4004/_zapsim/api/settings -H 'content-type: application/json' \
  -d '{"chaos": {"webhook_delay_ms": 1500, "duplicate_rate": 0.3, "drop_rate": 0.1}}'

# the next 3 Graph calls fail with a rate-limit error
curl -X PUT http://127.0.0.1:4004/_zapsim/api/settings -H 'content-type: application/json' \
  -d '{"chaos": {"next_error": {"code": 130429, "count": 3}}}'
```

| Field | Effect |
|---|---|
| `webhook_delay_ms` | Extra latency before each webhook delivery. |
| `duplicate_rate` | Probability (0–1) of delivering a webhook twice — is your handler idempotent? |
| `drop_rate` | Probability (0–1) of silently dropping a webhook. |
| `fail_rate` | Probability (0–1) that an accepted message later fails with `131026`. |
| `next_error` | `{"code", "count"}` — the next `count` Graph requests return that error. |

Updates are merged: knobs you leave out keep their current value, so send `0` (or `"next_error": null`) to turn one off.

## Webhook signatures

Each delivery carries `X-Hub-Signature-256: sha256=<hex>`, computed as `HMAC-SHA256(app_secret, raw_body)` — the same scheme Meta uses. Verify against the **raw bytes**, before parsing JSON:

```js
import { createHmac, timingSafeEqual } from "node:crypto";

function isValid(rawBody, header, appSecret) {
  const expected = "sha256=" + createHmac("sha256", appSecret).update(rawBody).digest("hex");
  return header?.length === expected.length && timingSafeEqual(Buffer.from(header), Buffer.from(expected));
}
```

Non-2xx responses and timeouts are retried with exponential backoff (`--retry-base-ms`, `--webhook-max-attempts`). Every attempt is visible in the inspector.

## Using zapsim in CI

```yaml
# .github/workflows/test.yml
services:
  zapsim:
    image: ghcr.io/tiagomaker/zapsim:latest
    ports: ["4004:4004"]
    env:
      ZAPSIM_WEBHOOK_URL: http://172.17.0.1:3000/webhook
steps:
  - run: npm test
    env:
      GRAPH_URL: http://127.0.0.1:4004/v23.0
```

## Limitations

zapsim simulates the parts of the Cloud API that bots use day to day. It does not implement flows, catalogs/commerce, calling, groups, business profile management or analytics endpoints, and it keeps state in memory (restart = clean slate). Error messages follow the real API closely but are not byte-for-byte identical. Always run a final check against the real API before going live.

## Development

```bash
cargo test                       # unit + integration tests (spins up real HTTP servers)
cargo clippy --all-targets -- -D warnings
cargo run -- --webhook-url http://127.0.0.1:3000/webhook
```

The UI lives in [`assets/`](assets) (plain HTML/CSS/JS, embedded into the binary at build time). See [CONTRIBUTING.md](CONTRIBUTING.md).

## License

[MIT](LICENSE) © Tiago Centa
