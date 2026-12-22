//! End-to-end tests: a real zapsim server on an ephemeral port, driven over
//! HTTP, with a local receiver capturing the webhooks it sends.

use std::time::Duration;

use axum::{Router, body::Bytes, extract::State, http::HeaderMap, routing::post};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use zapsim::{AppState, Config};

const TOKEN: &str = "test-token";

struct Sim {
    base: String,
    http: reqwest::Client,
    state: AppState,
}

impl Sim {
    async fn start(mut cfg: Config) -> Self {
        cfg.addr = "127.0.0.1:0".parse().unwrap();
        let (listener, state) = zapsim::bind(cfg).await.expect("bind");
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(zapsim::run(listener, state.clone(), std::future::pending()));
        Self {
            base,
            http: reqwest::Client::new(),
            state,
        }
    }

    fn graph(&self, path: &str) -> String {
        format!(
            "{}/v23.0/{}{path}",
            self.base, self.state.config.phone_number_id
        )
    }

    async fn send(&self, body: Value) -> (u16, Value) {
        let res = self
            .http
            .post(self.graph("/messages"))
            .bearer_auth(TOKEN)
            .json(&body)
            .send()
            .await
            .unwrap();
        (res.status().as_u16(), res.json().await.unwrap())
    }

    async fn control(&self, method: reqwest::Method, path: &str, body: Value) -> (u16, Value) {
        let res = self
            .http
            .request(method, format!("{}/_zapsim/api{path}", self.base))
            .json(&body)
            .send()
            .await
            .unwrap();
        (
            res.status().as_u16(),
            res.json().await.unwrap_or(Value::Null),
        )
    }

    async fn inbound(&self, from: &str, text: &str) -> Value {
        let (status, body) = self
            .control(
                reqwest::Method::POST,
                "/inbound",
                json!({ "from": from, "name": "Ana", "type": "text", "text": text }),
            )
            .await;
        assert_eq!(status, 200, "{body}");
        body
    }
}

/// A webhook receiver that forwards `(signature, body)` pairs to a channel.
async fn receiver() -> (String, mpsc::UnboundedReceiver<(String, Value)>) {
    let (tx, rx) = mpsc::unbounded_channel();
    let app = Router::new()
        .route(
            "/hook",
            post(
                |State(tx): State<mpsc::UnboundedSender<(String, Bytes)>>,
                 headers: HeaderMap,
                 body: Bytes| async move {
                    let sig = headers
                        .get("x-hub-signature-256")
                        .and_then(|v| v.to_str().ok())
                        .unwrap_or_default()
                        .to_string();
                    let _ = tx.send((sig, body));
                    "ok"
                },
            ),
        )
        .with_state(tx);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    // Verify signatures on the way through so every test checks them.
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let mut raw = rx;
    tokio::spawn(async move {
        while let Some((sig, body)) = raw.recv().await {
            let expected = zapsim::util::sign("zapsim-app-secret", &body);
            assert_eq!(sig, expected, "webhook signature mismatch");
            let _ = out_tx.send((sig, serde_json::from_slice(&body).unwrap()));
        }
    });
    (url, out_rx)
}

fn with_webhook(url: &str) -> Config {
    let mut cfg = Config::for_tests();
    cfg.webhook_url = Some(url.to_string());
    cfg
}

/// Waits for the next webhook whose `value` contains `key` (`messages` or `statuses`).
async fn next_hook(rx: &mut mpsc::UnboundedReceiver<(String, Value)>, key: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (_, payload) = rx.recv().await.expect("receiver closed");
            let value = payload["entry"][0]["changes"][0]["value"].clone();
            if value.get(key).is_some() {
                return value;
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out waiting for a `{key}` webhook"))
}

fn text_to(to: &str, body: &str) -> Value {
    json!({ "messaging_product": "whatsapp", "to": to, "type": "text", "text": { "body": body } })
}

#[tokio::test]
async fn inbound_message_produces_signed_webhook() {
    let (url, mut hooks) = receiver().await;
    let sim = Sim::start(with_webhook(&url)).await;
    let res = sim.inbound("+55 11 99999-0001", "oi").await;

    let value = next_hook(&mut hooks, "messages").await;
    assert_eq!(value["messaging_product"], "whatsapp");
    assert_eq!(
        value["metadata"]["phone_number_id"],
        sim.state.config.phone_number_id
    );
    assert_eq!(value["contacts"][0]["profile"]["name"], "Ana");
    assert_eq!(value["messages"][0]["id"], res["message_id"]);
    assert_eq!(value["messages"][0]["text"]["body"], "oi");
}

#[tokio::test]
async fn reply_inside_window_walks_the_status_lifecycle() {
    let (url, mut hooks) = receiver().await;
    let mut cfg = with_webhook(&url);
    cfg.auto_read = true;
    let sim = Sim::start(cfg).await;
    sim.inbound("5511999990002", "hello").await;
    next_hook(&mut hooks, "messages").await;

    let (status, body) = sim.send(text_to("5511999990002", "hi there")).await;
    assert_eq!(status, 200, "{body}");
    let id = body["messages"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(body["contacts"][0]["wa_id"], "5511999990002");

    let mut seen = Vec::new();
    while seen.last().map(String::as_str) != Some("read") {
        let value = next_hook(&mut hooks, "statuses").await;
        assert_eq!(value["statuses"][0]["id"], id.as_str());
        seen.push(value["statuses"][0]["status"].as_str().unwrap().to_string());
    }
    assert_eq!(seen, ["sent", "delivered", "read"]);
}

#[tokio::test]
async fn free_form_message_outside_window_fails_with_131047() {
    let (url, mut hooks) = receiver().await;
    let sim = Sim::start(with_webhook(&url)).await;

    let (status, body) = sim.send(text_to("5511999990003", "cold message")).await;
    assert_eq!(
        status, 200,
        "the API accepts it; the failure arrives by webhook: {body}"
    );

    let value = next_hook(&mut hooks, "statuses").await;
    let st = &value["statuses"][0];
    assert_eq!(st["status"], "failed");
    assert_eq!(st["errors"][0]["code"], 131047);
}

#[tokio::test]
async fn template_opens_conversation_without_window() {
    let (url, mut hooks) = receiver().await;
    let sim = Sim::start(with_webhook(&url)).await;
    let (status, body) = sim
        .send(json!({
            "messaging_product": "whatsapp", "to": "5511999990004", "type": "template",
            "template": { "name": "hello_world", "language": { "code": "en_US" } }
        }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["messages"][0]["message_status"], "accepted");
    let value = next_hook(&mut hooks, "statuses").await;
    assert_eq!(value["statuses"][0]["status"], "sent");
}

#[tokio::test]
async fn unknown_template_is_132001() {
    let sim = Sim::start(Config::for_tests()).await;
    let (status, body) = sim
        .send(json!({
            "messaging_product": "whatsapp", "to": "5511999990005", "type": "template",
            "template": { "name": "does_not_exist", "language": { "code": "en_US" } }
        }))
        .await;
    assert_eq!(status, 404);
    assert_eq!(body["error"]["code"], 132001);
    assert!(body["error"]["fbtrace_id"].is_string());
}

#[tokio::test]
async fn wrong_template_parameter_count_is_132000() {
    let sim = Sim::start(Config::for_tests()).await;
    let (status, body) = sim
        .send(json!({
            "messaging_product": "whatsapp", "to": "5511999990005", "type": "template",
            "template": {
                "name": "order_update", "language": { "code": "pt_BR" },
                "components": [{ "type": "body", "parameters": [{ "type": "text", "text": "Ana" }] }]
            }
        }))
        .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], 132000);
}

#[tokio::test]
async fn missing_or_wrong_token_is_190() {
    let mut cfg = Config::for_tests();
    cfg.access_token = Some("s3cret".into());
    let sim = Sim::start(cfg).await;

    let res = sim
        .http
        .post(sim.graph("/messages"))
        .json(&text_to("5511999990006", "x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);

    let res = sim
        .http
        .post(sim.graph("/messages"))
        .bearer_auth("wrong")
        .json(&text_to("5511999990006", "x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 401);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], 190);
    assert_eq!(body["error"]["type"], "OAuthException");

    let res = sim
        .http
        .post(sim.graph("/messages"))
        .bearer_auth("s3cret")
        .json(&text_to("5511999990006", "x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
}

#[tokio::test]
async fn four_reply_buttons_are_rejected() {
    let sim = Sim::start(Config::for_tests()).await;
    let btn = |i: u32| json!({ "type": "reply", "reply": { "id": format!("b{i}"), "title": format!("Option {i}") } });
    let (status, body) = sim
        .send(json!({
            "messaging_product": "whatsapp", "to": "5511999990007", "type": "interactive",
            "interactive": { "type": "button", "body": { "text": "Pick" }, "action": { "buttons": [btn(1), btn(2), btn(3), btn(4)] } }
        }))
        .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], 131009);
}

#[tokio::test]
async fn unknown_phone_number_id_and_path() {
    let sim = Sim::start(Config::for_tests()).await;
    let res = sim
        .http
        .post(format!("{}/v23.0/999/messages", sim.base))
        .bearer_auth(TOKEN)
        .json(&text_to("5511999990008", "x"))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 400);
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["error_subcode"], 33);

    let res = sim
        .http
        .get(format!("{}/v23.0/a/b/c/d", sim.base))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    let body: Value = res.json().await.unwrap();
    assert_eq!(body["error"]["code"], 2500);
}

fn multipart(boundary: &str, mime: &str, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let part = |name: &str, value: &str| {
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
        )
        .into_bytes()
    };
    out.extend(part("messaging_product", "whatsapp"));
    out.extend(part("type", mime));
    out.extend(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"pixel.png\"\r\nContent-Type: {mime}\r\n\r\n"
        )
        .into_bytes(),
    );
    out.extend_from_slice(data);
    out.extend(format!("\r\n--{boundary}--\r\n").into_bytes());
    out
}

#[tokio::test]
async fn media_upload_metadata_and_download_round_trip() {
    let sim = Sim::start(Config::for_tests()).await;
    let data = b"\x89PNG\r\n\x1a\nnot-really-a-png";
    let boundary = "zapsimboundary";
    let res = sim
        .http
        .post(sim.graph("/media"))
        .bearer_auth(TOKEN)
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(multipart(boundary, "image/png", data))
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let id = res.json::<Value>().await.unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string();

    let info: Value = sim
        .http
        .get(format!("{}/v23.0/{id}", sim.base))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(info["mime_type"], "image/png");
    assert_eq!(info["file_size"], data.len());
    assert_eq!(info["sha256"], zapsim::util::sha256_hex(data));

    let res = sim
        .http
        .get(info["url"].as_str().unwrap())
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "image/png");
    assert_eq!(res.bytes().await.unwrap().as_ref(), data);
}

#[tokio::test]
async fn mark_read_updates_inbound_messages() {
    let sim = Sim::start(Config::for_tests()).await;
    let first = sim.inbound("5511999990009", "one").await;
    let second = sim.inbound("5511999990009", "two").await;

    let (status, body) = sim
        .send(json!({ "messaging_product": "whatsapp", "status": "read", "message_id": second["message_id"] }))
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["success"], true);

    let (_, messages) = sim
        .control(
            reqwest::Method::GET,
            "/messages?wa_id=5511999990009",
            Value::Null,
        )
        .await;
    let statuses: Vec<_> = messages["data"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|m| m["id"] == first["message_id"] || m["id"] == second["message_id"])
        .map(|m| m["status"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(statuses, ["read", "read"]);

    let (status, body) =
        sim.send(json!({ "messaging_product": "whatsapp", "status": "read", "message_id": "wamid.nope" })).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], 100);
}

#[tokio::test]
async fn chaos_next_error_applies_count_times() {
    let sim = Sim::start(Config::for_tests()).await;
    sim.inbound("5511999990010", "hi").await;
    let (status, _) = sim
        .control(
            reqwest::Method::PUT,
            "/settings",
            json!({ "chaos": { "next_error": { "code": 130429, "count": 2 } } }),
        )
        .await;
    assert_eq!(status, 200);

    for _ in 0..2 {
        let (status, body) = sim.send(text_to("5511999990010", "x")).await;
        assert_eq!(status, 429);
        assert_eq!(body["error"]["code"], 130429);
    }
    let (status, _) = sim.send(text_to("5511999990010", "x")).await;
    assert_eq!(status, 200);
}

#[tokio::test]
async fn chaos_next_error_applies_to_every_graph_route() {
    let sim = Sim::start(Config::for_tests()).await;
    let mut events = sim.state.subscribe();
    let (status, _) = sim
        .control(
            reqwest::Method::PUT,
            "/settings",
            json!({ "chaos": { "next_error": { "code": 130429, "count": 2 } } }),
        )
        .await;
    assert_eq!(status, 200);

    let templates = format!(
        "{}/v23.0/{}/message_templates",
        sim.base, sim.state.config.waba_id
    );
    for url in [sim.graph(""), templates] {
        let res = sim.http.get(url).bearer_auth(TOKEN).send().await.unwrap();
        assert_eq!(res.status(), 429);
        let body: Value = res.json().await.unwrap();
        assert_eq!(body["error"]["code"], 130429);
    }
    let res = sim
        .http
        .get(sim.graph(""))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);

    // The UI hears about every armed error that is used up.
    let mut remaining = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let zapsim::store::Event::Settings(s) = event {
            remaining.push(s.chaos.next_error.map(|e| e.count));
        }
    }
    assert_eq!(remaining, [Some(2), Some(1), None]);
}

/// Requests that use up the armed errors at the same time report the remaining
/// count in the order they took it, so the last thing the UI hears is "none left".
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn chaos_next_error_events_keep_their_order_under_concurrency() {
    const FANOUT: u32 = 8;
    let sim = Sim::start(Config::for_tests()).await;
    let expected: Vec<Option<u32>> = (1..=FANOUT).rev().map(Some).chain([None]).collect();

    for round in 0..300 {
        let mut events = sim.state.subscribe();
        let (status, _) = sim
            .control(
                reqwest::Method::PUT,
                "/settings",
                json!({ "chaos": { "next_error": { "code": 130429, "count": FANOUT } } }),
            )
            .await;
        assert_eq!(status, 200);

        let requests: Vec<_> = (0..FANOUT)
            .map(|_| {
                let request = sim.http.get(sim.graph("")).bearer_auth(TOKEN);
                tokio::spawn(async move { request.send().await.unwrap().status().as_u16() })
            })
            .collect();
        for request in requests {
            assert_eq!(request.await.unwrap(), 429);
        }

        let mut remaining = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let zapsim::store::Event::Settings(s) = event {
                remaining.push(s.chaos.next_error.map(|e| e.count));
            }
        }
        assert_eq!(remaining, expected, "round {round}");
    }
}

#[tokio::test]
async fn chaos_settings_update_is_partial() {
    let sim = Sim::start(Config::for_tests()).await;
    let put = |body: Value| sim.control(reqwest::Method::PUT, "/settings", body);

    let (status, _) =
        put(json!({ "chaos": { "webhook_delay_ms": 1500, "duplicate_rate": 0.3 } })).await;
    assert_eq!(status, 200);
    let (status, body) =
        put(json!({ "chaos": { "next_error": { "code": 130429, "count": 3 } } })).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["chaos"]["webhook_delay_ms"], 1500);
    assert_eq!(body["chaos"]["duplicate_rate"], 0.3);
    assert_eq!(body["chaos"]["next_error"]["count"], 3);

    let (_, body) = put(json!({ "chaos": { "drop_rate": 0.1 } })).await;
    assert_eq!(body["chaos"]["duplicate_rate"], 0.3);
    assert_eq!(body["chaos"]["drop_rate"], 0.1);
    assert_eq!(body["chaos"]["next_error"]["code"], 130429);

    let (_, body) = put(json!({ "chaos": { "next_error": null } })).await;
    assert!(body["chaos"]["next_error"].is_null());
    assert_eq!(body["chaos"]["webhook_delay_ms"], 1500);

    let (status, _) = put(json!({ "chaos": "off" })).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn template_paging_next_keeps_version_and_filters() {
    let sim = Sim::start(Config::for_tests()).await;
    let first = format!(
        "{}/v19.0/{}/message_templates?language=en_US&limit=1",
        sim.base, sim.state.config.waba_id
    );
    let page = |url: String| {
        let request = sim.http.get(url).bearer_auth(TOKEN);
        async move {
            let res = request.send().await.unwrap();
            assert_eq!(res.status(), 200);
            res.json::<Value>().await.unwrap()
        }
    };

    let one = page(first).await;
    assert_eq!(one["data"][0]["name"], "hello_world");
    let next = one["paging"]["next"].as_str().unwrap().to_string();
    assert!(next.starts_with(&format!("{}/v19.0/", sim.base)), "{next}");

    let two = page(next).await;
    assert_eq!(two["data"].as_array().unwrap().len(), 1);
    assert_eq!(two["data"][0]["name"], "otp_code");
    assert!(two["paging"]["next"].is_null(), "{two}");
}

#[tokio::test]
async fn rate_limit_returns_130429() {
    let mut cfg = Config::for_tests();
    cfg.rate_limit = 2;
    let sim = Sim::start(cfg).await;
    sim.inbound("5511999990011", "hi").await;

    let mut codes = Vec::new();
    for _ in 0..4 {
        codes.push(sim.send(text_to("5511999990011", "x")).await.0);
    }
    assert_eq!(&codes[..2], [200, 200]);
    assert!(codes[2..].contains(&429), "{codes:?}");
}

#[tokio::test]
async fn webhook_verification_handshake() {
    // A receiver that implements the GET handshake correctly.
    let app = Router::new().route(
        "/hook",
        axum::routing::get(
            |axum::extract::Query(q): axum::extract::Query<
                std::collections::HashMap<String, String>,
            >| async move {
                if q.get("hub.mode").map(String::as_str) == Some("subscribe")
                    && q.get("hub.verify_token").map(String::as_str) == Some("zapsim-verify-token")
                {
                    (
                        axum::http::StatusCode::OK,
                        q.get("hub.challenge").cloned().unwrap_or_default(),
                    )
                } else {
                    (axum::http::StatusCode::FORBIDDEN, String::new())
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/hook", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

    let sim = Sim::start(with_webhook(&url)).await;
    let (status, body) = sim
        .control(reqwest::Method::POST, "/verify", Value::Null)
        .await;
    assert_eq!(status, 200);
    assert_eq!(body["ok"], true, "{body}");

    let mut cfg = with_webhook(&url);
    cfg.verify_token = "something-else".into();
    let sim = Sim::start(cfg).await;
    let (_, body) = sim
        .control(reqwest::Method::POST, "/verify", Value::Null)
        .await;
    assert_eq!(body["ok"], false, "{body}");
}

#[tokio::test]
async fn expired_window_blocks_free_form_again() {
    let (url, mut hooks) = receiver().await;
    let sim = Sim::start(with_webhook(&url)).await;
    sim.inbound("5511999990012", "hi").await;
    next_hook(&mut hooks, "messages").await;

    let (status, _) = sim
        .control(
            reqwest::Method::POST,
            "/contacts/5511999990012/expire-window",
            Value::Null,
        )
        .await;
    assert_eq!(status, 200);
    sim.send(text_to("5511999990012", "late reply")).await;
    let value = next_hook(&mut hooks, "statuses").await;
    assert_eq!(value["statuses"][0]["errors"][0]["code"], 131047);
}

#[tokio::test]
async fn graph_verify_get_and_state_snapshot() {
    let sim = Sim::start(Config::for_tests()).await;
    let (status, state) = sim
        .control(reqwest::Method::GET, "/state", Value::Null)
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        state["config"]["phone_number_id"],
        sim.state.config.phone_number_id
    );
    assert!(
        state["templates"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["name"] == "hello_world")
    );

    let phone: Value = sim
        .http
        .get(sim.graph(""))
        .bearer_auth(TOKEN)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(phone["verified_name"], "Acme Store");
}

/// RUSTSEC-2026-0650: this body used to overflow the stack and abort the process.
#[tokio::test]
async fn crafted_json_does_not_take_the_simulator_down() {
    let mut body = "1".to_string();
    for _ in 0..200 {
        let text = format!("{}{body}{}", "[".repeat(120), "]".repeat(120))
            .replace('\\', "\\u005c")
            .replace('"', "\\u0022");
        body = format!(r#"{{"$serde_json::private::RawValue":"{text}"}}"#);
    }

    let sim = Sim::start(Config::for_tests()).await;
    let res = sim
        .http
        .post(format!("{}/_zapsim/api/inbound", sim.base))
        .header("content-type", "application/json")
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 422);
    sim.inbound("+55 54 99999-0000", "still here").await;
}

#[tokio::test]
async fn reset_keeps_the_templates_given_at_startup() {
    let file = std::env::temp_dir().join(format!("zapsim-reset-{}.json", std::process::id()));
    let template = |name: &str| {
        json!({
            "name": name,
            "language": "pt_BR",
            "category": "UTILITY",
            "components": [{ "type": "BODY", "text": "Pedido enviado" }],
        })
    };
    std::fs::write(&file, json!([template("pedido_enviado")]).to_string()).unwrap();
    let mut cfg = Config::for_tests();
    cfg.templates = Some(file.clone());
    let sim = Sim::start(cfg).await;
    std::fs::remove_file(&file).unwrap();

    let names = || {
        let store = sim.state.store();
        let mut names: Vec<String> = store.templates.iter().map(|t| t.name.clone()).collect();
        names.sort();
        names
    };
    let at_startup = names();
    assert!(at_startup.contains(&"pedido_enviado".to_string()));

    let created = sim
        .http
        .post(format!(
            "{}/v23.0/{}/message_templates",
            sim.base, sim.state.config.waba_id
        ))
        .bearer_auth(TOKEN)
        .json(&template("criado_depois"))
        .send()
        .await
        .unwrap();
    assert_eq!(created.status(), 200);
    assert_ne!(names(), at_startup);

    let (status, _) = sim
        .control(reqwest::Method::POST, "/reset", json!({}))
        .await;
    assert_eq!(status, 200);
    assert_eq!(names(), at_startup);
}
