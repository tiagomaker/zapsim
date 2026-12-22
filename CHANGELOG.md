# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.1.1] - 2026-12-22

### Fixed

- `PUT /_zapsim/api/settings` merges the `chaos` knobs it receives instead of resetting the ones left out, so moving one slider or arming `next_error` in the UI no longer switches the others off.
- Chaos `next_error` applies to every Graph route, as documented, not only `/messages`, and the "Armed" note in the UI clears once the errors are used up, also when the requests that use them arrive at the same time.
- Interactive list messages accept a body of up to 4096 characters (it was capped at 1024, the limit for reply buttons).
- Sending media with an unknown `id` returns error `100`, as documented, instead of `131009`.
- Templates with named parameters (`{{first_name}}`, sent with `parameter_name`) can be sent: a correct request got error `132000`, and one with no parameters was accepted and showed `{{first_name}}` to the customer.
- A message with an unsupported `type` returns error `100`, as documented, also when no object with that name comes with it (it was `131008`).
- `paging.next` in the template list keeps the requested Graph version and filters; it used to point at `v21.0` and drop `name`, `status` and `language`.
- UI: replies show the quoted message; control API errors show their text instead of "400 Bad Request"; Setup shows the Graph base URL (`/v23.0`, not the zapsim version) and the real access token rule, and its sample `curl` shows where the token goes when `--access-token` is set; the reaction button no longer overflows the chat; "typing…" ends after 25 seconds; avatars keep emoji initials whole, flags and skin tones included; unread badges are cleared on reset.
- The startup log shows the Graph URL with `v23.0`, like the README and the UI (it said `v21.0`).
- Echo bot: "olá" opens the menu like "ola" does.
- Echo bot: a reply that failed with a Graph error still marked the message as answered, and the webhook had already been acknowledged, so the message was never answered. The bot now replies before acknowledging, and answers `503` when the reply fails, so the delivery is retried. Repeated deliveries of a message still being answered wait for that reply.
- `POST /_zapsim/api/reset` and the reset button in the UI removed the templates loaded with `--templates`, so sending one failed with error `132001` until a restart. A reset now goes back to the templates of the startup.

### Security

- Updated `serde_json` to 1.0.157. A crafted JSON body of about 100 KB sent to the control API, which needs no token, or to `/messages` overflowed the stack and stopped the simulator ([RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650.html)).

## [0.1.0] - 2026-12-01

### Added

- Graph-compatible endpoints: send messages, mark as read (with typing indicator), media upload/retrieve/delete, phone numbers, and message template list/create.
- Validation for text, media, sticker, location, contacts, interactive (`button`, `list`, `cta_url`), template and reaction messages, with Graph-style error responses.
- Webhooks signed with `X-Hub-Signature-256`, status updates (`sent`, `delivered`, `read`, `failed`) with `pricing` and `conversation`, retries with exponential backoff, delivery log and replay.
- 24-hour customer service window, per-number rate limiting and template approval lifecycle.
- Web UI with live updates over server-sent events, webhook inspector and chaos panel.
- Control API for headless tests: contacts, inbound messages, media, read receipts, window expiry, settings, verification handshake and reset.
- Chaos settings: webhook delay, duplicates, drops, random delivery failures and forced error codes.
- Optional Brazilian legacy `wa_id` (without the 9th digit).
- Example echo bot in Node.js with signature verification.

[Unreleased]: https://github.com/tiagomaker/zapsim/compare/v0.1.1...HEAD
[0.1.1]: https://github.com/tiagomaker/zapsim/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/tiagomaker/zapsim/releases/tag/v0.1.0
