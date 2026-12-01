# Changelog

All notable changes to this project are documented here.
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project uses [Semantic Versioning](https://semver.org/).

## [Unreleased]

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

[Unreleased]: https://github.com/tiagomaker/zapsim/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/tiagomaker/zapsim/releases/tag/v0.1.0
