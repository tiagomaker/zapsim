# Contributing to zapsim

Thanks for your interest! Bug reports, fidelity fixes ("the real API returns X here") and new message types are all welcome.

## Getting started

```bash
git clone https://github.com/tiagomaker/zapsim
cd zapsim
cargo test
cargo run -- --webhook-url http://127.0.0.1:3000/webhook
```

You need Rust 1.88 or newer. The UI is plain HTML/CSS/JS in `assets/` and is embedded with `include_str!`, so rebuild after editing it.

## Project layout

| Path | What lives there |
|---|---|
| `src/graph.rs` | Graph-compatible routes (`/{version}/...`). |
| `src/validate.rs` | Request validation and normalization per message type. |
| `src/error.rs` | Graph-style error objects and codes. |
| `src/webhook.rs` | Webhook payloads, signing, delivery and retries. |
| `src/store.rs` | In-memory state: contacts, messages, media, templates, settings. |
| `src/control.rs` | `/_zapsim/api` control API and the SSE stream. |
| `assets/` | Web UI. |
| `tests/api.rs` | End-to-end tests against a real server and webhook receiver. |

## Before opening a pull request

```bash
cargo fmt --all
cargo clippy --all-targets -- -D warnings
cargo test
```

- Add a test for behavior changes — `tests/api.rs` has helpers to start a server and capture webhooks.
- When changing API fidelity, link to the relevant Meta documentation or describe the real response you observed.
- Keep pull requests focused; update `CHANGELOG.md` under *Unreleased*.

## Reporting bugs

Please include the zapsim version (`zapsim --version`), the request you sent and the response you got, and what the real Cloud API returns if you know it. Never paste real access tokens or app secrets.
