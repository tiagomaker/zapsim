//! Webhook payloads and delivery.
//!
//! Every event is wrapped in the same envelope Meta uses
//! (`object` → `entry[]` → `changes[]` → `value`), signed with
//! `X-Hub-Signature-256` and POSTed to the configured URL with retries and
//! exponential backoff. Chaos settings can delay, duplicate or drop deliveries.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::error::DeliveryFailure;
use crate::store::{AppState, Attempt, Contact, Delivery, Event, Message};
use crate::util::{self, now, now_ms};

/// Wraps a change `value` in the `whatsapp_business_account` envelope.
pub fn envelope(state: &AppState, field: &str, value: Value) -> Value {
    json!({
        "object": "whatsapp_business_account",
        "entry": [{
            "id": state.config.waba_id,
            "changes": [{ "value": value, "field": field }],
        }],
    })
}

/// `value.metadata` shared by message and status notifications.
fn metadata(state: &AppState) -> Value {
    json!({
        "display_phone_number": state.config.display_phone_digits(),
        "phone_number_id": state.config.phone_number_id,
    })
}

/// Notification for a message sent by a customer.
pub fn inbound_payload(state: &AppState, contact: &Contact, message: Value) -> Value {
    envelope(
        state,
        "messages",
        json!({
            "messaging_product": "whatsapp",
            "metadata": metadata(state),
            "contacts": [{ "profile": { "name": contact.name }, "wa_id": contact.wa_id }],
            "messages": [message],
        }),
    )
}

/// Notification for a status change of a message sent by the business.
pub fn status_payload(
    state: &AppState,
    message: &Message,
    conversation: Option<(String, u64)>,
    failure: Option<DeliveryFailure>,
) -> Value {
    let mut status = json!({
        "id": message.id,
        "status": message.status,
        "timestamp": now().to_string(),
        "recipient_id": message.wa_id,
    });
    if let Some((id, expires)) = conversation {
        let billable = message.category != "service";
        status["conversation"] = json!({
            "id": id,
            "expiration_timestamp": expires.to_string(),
            "origin": { "type": message.category },
        });
        status["pricing"] = json!({
            "billable": billable,
            "pricing_model": "PMP",
            "category": message.category,
            "type": if billable { "regular" } else { "free_customer_service" },
        });
    }
    if let Some(data) = &message.biz_opaque_callback_data {
        status["biz_opaque_callback_data"] = json!(data);
    }
    if let Some(failure) = failure {
        status["errors"] = json!([failure.to_json()]);
    }
    envelope(
        state,
        "messages",
        json!({
            "messaging_product": "whatsapp",
            "metadata": metadata(state),
            "statuses": [status],
        }),
    )
}

/// Moves an outbound message to `status` and notifies the webhook.
///
/// Statuses never go backwards: once a message is `read`, a late `delivered`
/// is ignored. Returns `false` when nothing changed.
pub fn update_status(
    state: &AppState,
    id: &str,
    status: &str,
    failure: Option<DeliveryFailure>,
) -> bool {
    let (message, conversation) = {
        let mut store = state.store();
        let Some(msg) = store.message_mut(id) else {
            return false;
        };
        let current = Message::status_rank(&msg.status);
        if current >= Message::status_rank(status) || msg.status == "failed" {
            return false;
        }
        msg.status = status.to_string();
        msg.errors = failure.map(|f| json!([f.to_json()]));
        let message = msg.clone();
        let conversation = match status {
            "sent" | "delivered" => store.conversation_for(&message.wa_id),
            _ => None,
        };
        (message, conversation)
    };
    let payload = status_payload(state, &message, conversation, failure);
    state.emit(Event::Message(message.clone()));
    dispatch(
        state,
        "status",
        format!("{} → {}", short(&message.id), status),
        payload,
    );
    true
}

fn short(id: &str) -> String {
    let tail: String = id
        .chars()
        .rev()
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    format!("…{tail}")
}

/// Records a delivery and sends it in the background. Returns the delivery ID.
pub fn dispatch(state: &AppState, kind: &str, summary: String, payload: Value) -> String {
    let body = serde_json::to_vec(&payload).expect("JSON values always serialize");
    let (url, chaos) = {
        let store = state.store();
        (
            store.settings.webhook_url.clone(),
            store.settings.chaos.clone(),
        )
    };
    let dropped = url.is_some() && chaos.drop_rate > 0.0 && fastrand::f64() < chaos.drop_rate;
    let delivery = Delivery {
        id: util::short_id(),
        kind: kind.to_string(),
        summary,
        created_ms: now_ms(),
        state: match (&url, dropped) {
            (None, _) => "no_url",
            (Some(_), true) => "dropped",
            (Some(_), false) => "pending",
        }
        .to_string(),
        url: url.clone(),
        signature: util::sign(&state.config.app_secret, &body),
        payload,
        attempts: Vec::new(),
    };
    let id = delivery.id.clone();
    state.store().push_webhook(delivery.clone());
    state.emit(Event::Webhook(delivery));

    if let (Some(url), false) = (url, dropped) {
        let state = state.clone();
        let id = id.clone();
        let duplicate = chaos.duplicate_rate > 0.0 && fastrand::f64() < chaos.duplicate_rate;
        tokio::spawn(async move {
            if chaos.webhook_delay_ms > 0 {
                tokio::time::sleep(Duration::from_millis(chaos.webhook_delay_ms)).await;
            }
            deliver(&state, &id, &url, body, duplicate).await;
        });
    }
    id
}

async fn deliver(state: &AppState, id: &str, url: &str, body: Vec<u8>, duplicate: bool) {
    let signature = util::sign(&state.config.app_secret, &body);
    let max_attempts = state.config.webhook_max_attempts.max(1);
    for attempt in 1..=max_attempts {
        let result = post(state, url, &signature, &body, false).await;
        let ok = result.status.is_some_and(|s| (200..300).contains(&s));
        let last = attempt == max_attempts;
        record(
            state,
            id,
            result,
            if ok {
                "delivered"
            } else if last {
                "failed"
            } else {
                "retrying"
            },
        );
        if ok {
            if duplicate {
                let again = post(state, url, &signature, &body, true).await;
                record(state, id, again, "delivered");
            }
            return;
        }
        if !last {
            let backoff = state
                .config
                .retry_base_ms
                .saturating_mul(1 << (attempt - 1).min(16));
            tokio::time::sleep(Duration::from_millis(backoff)).await;
        }
    }
}

async fn post(
    state: &AppState,
    url: &str,
    signature: &str,
    body: &[u8],
    duplicate: bool,
) -> Attempt {
    let started = Instant::now();
    let at_ms = now_ms();
    let response = state
        .http
        .post(url)
        .header("content-type", "application/json")
        .header("x-hub-signature-256", signature)
        .body(body.to_vec())
        .send()
        .await;
    let (status, error) = match response {
        Ok(r) => {
            let status = r.status();
            let error = (!status.is_success()).then(|| {
                status.canonical_reason().map_or_else(
                    || format!("HTTP {}", status.as_u16()),
                    |r| format!("HTTP {} {r}", status.as_u16()),
                )
            });
            (Some(status.as_u16()), error)
        }
        Err(e) => (None, Some(describe(&e))),
    };
    Attempt {
        at_ms,
        status,
        error,
        duration_ms: started.elapsed().as_millis() as u64,
        duplicate,
    }
}

fn describe(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out after 10s".into()
    } else if e.is_connect() {
        "connection refused — is your app running?".into()
    } else {
        e.to_string()
    }
}

fn record(state: &AppState, id: &str, attempt: Attempt, new_state: &str) {
    let snapshot = {
        let mut store = state.store();
        let Some(d) = store.webhook_mut(id) else {
            return;
        };
        d.attempts.push(attempt);
        d.state = new_state.to_string();
        d.clone()
    };
    state.emit(Event::Webhook(snapshot));
}

/// Sends a stored delivery again (same payload, fresh signature and attempts).
pub fn replay(state: &AppState, id: &str) -> Option<String> {
    let (kind, summary, payload) = {
        let store = state.store();
        let d = store.webhooks.iter().find(|d| d.id == id)?;
        (d.kind.clone(), d.summary.clone(), d.payload.clone())
    };
    Some(dispatch(
        state,
        &kind,
        format!("{summary} (replay)"),
        payload,
    ))
}

/// Runs the subscription handshake: `GET <url>?hub.mode=subscribe&hub.challenge=…&hub.verify_token=…`.
/// Succeeds when the app answers 200 with the challenge as the body.
pub async fn verify(state: &AppState) -> Result<String, String> {
    let Some(url) = state.store().settings.webhook_url.clone() else {
        return Err("No webhook URL configured.".into());
    };
    let challenge = fastrand::u64(1_000_000_000..u64::MAX / 2).to_string();
    let started = Instant::now();
    let at_ms = now_ms();
    let response = state
        .http
        .get(&url)
        .query(&[
            ("hub.mode", "subscribe"),
            ("hub.challenge", challenge.as_str()),
            ("hub.verify_token", state.config.verify_token.as_str()),
        ])
        .send()
        .await;

    let (status, outcome) = match response {
        Ok(r) => {
            let status = r.status().as_u16();
            let body = r.text().await.unwrap_or_default();
            let outcome = if status != 200 {
                Err(format!(
                    "Expected HTTP 200, got {status}. Check that your verify token matches."
                ))
            } else if body.trim() != challenge {
                Err(format!(
                    "Expected the body to be the challenge \"{challenge}\", got \"{}\".",
                    body.chars().take(80).collect::<String>()
                ))
            } else {
                Ok("Webhook verified: challenge echoed back correctly.".to_string())
            };
            (Some(status), outcome)
        }
        Err(e) => (None, Err(describe(&e))),
    };

    let delivery = Delivery {
        id: util::short_id(),
        kind: "verify".into(),
        summary: "Verification handshake".into(),
        created_ms: at_ms,
        state: if outcome.is_ok() {
            "delivered"
        } else {
            "failed"
        }
        .into(),
        url: Some(url),
        signature: String::new(),
        payload: json!({
            "hub.mode": "subscribe",
            "hub.challenge": challenge,
            "hub.verify_token": state.config.verify_token,
        }),
        attempts: vec![Attempt {
            at_ms,
            status,
            error: outcome.as_ref().err().cloned(),
            duration_ms: started.elapsed().as_millis() as u64,
            duplicate: false,
        }],
    };
    state.store().push_webhook(delivery.clone());
    state.emit(Event::Webhook(delivery));
    outcome
}
