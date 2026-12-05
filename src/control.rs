//! Control API used by the web UI and by tests (`/_zapsim/...`).
//!
//! These routes are not part of the Cloud API. They let you act as the
//! customer (send inbound messages, read receipts), tweak settings and chaos,
//! replay webhooks and stream state changes over Server-Sent Events.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use futures_util::{Stream, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::wrappers::errors::BroadcastStreamRecvError;

use crate::graph::{self, MAX_UPLOAD};
use crate::store::{AppState, Chaos, Direction, Event, Message};
use crate::util::{self, now, now_ms};
use crate::webhook;

pub fn router() -> Router<AppState> {
    let api = Router::new()
        .route("/state", get(state))
        .route("/contacts", post(create_contact))
        .route("/contacts/{wa_id}/read", post(read_all))
        .route("/contacts/{wa_id}/expire-window", post(expire_window))
        .route("/inbound", post(inbound))
        .route("/media", post(upload_media))
        .route("/messages", get(messages))
        .route("/settings", put(update_settings))
        .route("/reset", post(reset))
        .route("/verify", post(verify))
        .route("/webhooks/{id}/replay", post(replay))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD));

    Router::new()
        .nest("/_zapsim/api", api)
        .route("/_zapsim/events", get(events))
        .route("/_zapsim/media/{id}", get(download_media))
}

/// Plain error for control routes: `{"error": "..."}`.
#[derive(Debug)]
pub struct ControlError(StatusCode, String);

impl ControlError {
    fn bad_request(message: impl Into<String>) -> Self {
        Self(StatusCode::BAD_REQUEST, message.into())
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self(StatusCode::NOT_FOUND, message.into())
    }
}

impl IntoResponse for ControlError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
    }
}

type ControlResult = Result<Json<Value>, ControlError>;

async fn state(State(state): State<AppState>) -> Json<Value> {
    let config = &state.config;
    let mut snapshot = state.store().snapshot();
    snapshot["config"] = json!({
        "base_url": config.base_url(),
        "phone_number_id": config.phone_number_id,
        "waba_id": config.waba_id,
        "display_phone_number": config.display_phone_number,
        "business_name": config.business_name,
        "verify_token": config.verify_token,
        "app_secret": config.app_secret,
        "access_token_required": config.access_token.is_some(),
        "rate_limit": config.rate_limit,
        "window_hours": config.window_hours,
        "version": env!("CARGO_PKG_VERSION"),
    });
    Json(snapshot)
}

#[derive(Debug, Deserialize)]
struct NewContact {
    phone: String,
    name: Option<String>,
}

async fn create_contact(
    State(state): State<AppState>,
    Json(body): Json<NewContact>,
) -> ControlResult {
    let phone = util::normalize_phone(&body.phone).ok_or_else(|| {
        ControlError::bad_request("phone must have 8 to 15 digits, including the country code.")
    })?;
    let (contact, _) = state.store().upsert_contact(&phone, body.name.as_deref());
    state.emit(Event::Contact(contact.clone()));
    Ok(Json(json!(contact)))
}

/// Builds the Cloud API `messages[]` object for an inbound message.
///
/// The request mirrors the webhook shape, with a few conveniences:
/// `text` may be a plain string, and media only needs an `id` (the MIME type
/// and hash are filled in from the uploaded file).
fn inbound_message(state: &AppState, body: &Value) -> Result<(String, Value), ControlError> {
    let kind = body
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("text")
        .to_string();
    let content = match kind.as_str() {
        "text" => match body.get("text") {
            Some(Value::String(s)) => json!({ "body": s }),
            Some(v @ Value::Object(_)) if v["body"].is_string() => json!({ "body": v["body"] }),
            _ => {
                return Err(ControlError::bad_request(
                    "text is required (a string or {\"body\": ...}).",
                ));
            }
        },
        "interactive" => {
            let i = body.get("interactive").cloned().unwrap_or(Value::Null);
            match i["type"].as_str() {
                Some(t @ ("button_reply" | "list_reply"))
                    if i[t]["id"].is_string() && i[t]["title"].is_string() =>
                {
                    i
                }
                _ => {
                    return Err(ControlError::bad_request(
                        "interactive must be {\"type\":\"button_reply\"|\"list_reply\", <type>: {\"id\",\"title\"}}.",
                    ));
                }
            }
        }
        "button" => {
            let b = body.get("button").cloned().unwrap_or(Value::Null);
            if !b["text"].is_string() {
                return Err(ControlError::bad_request(
                    "button must be {\"payload\": ..., \"text\": ...}.",
                ));
            }
            json!({ "payload": b.get("payload").cloned().unwrap_or_else(|| b["text"].clone()), "text": b["text"] })
        }
        "reaction" => {
            let r = body.get("reaction").cloned().unwrap_or(Value::Null);
            if !r["message_id"].is_string() || !r["emoji"].is_string() {
                return Err(ControlError::bad_request(
                    "reaction must be {\"message_id\": ..., \"emoji\": ...}.",
                ));
            }
            r
        }
        "location" => {
            let l = body.get("location").cloned().unwrap_or(Value::Null);
            if !l["latitude"].is_number() || !l["longitude"].is_number() {
                return Err(ControlError::bad_request(
                    "location needs numeric latitude and longitude.",
                ));
            }
            l
        }
        "image" | "audio" | "video" | "document" | "sticker" => {
            let m = body.get(&kind).cloned().unwrap_or(Value::Null);
            let id = m["id"].as_str().ok_or_else(|| {
                ControlError::bad_request(format!("{kind}.id is required (upload it first)."))
            })?;
            let store = state.store();
            let media = store
                .media
                .get(id)
                .ok_or_else(|| ControlError::not_found(format!("Media {id} not found.")))?;
            let mut content =
                json!({ "id": media.id, "mime_type": media.mime_type, "sha256": media.sha256 });
            if let Some(caption) = m["caption"]
                .as_str()
                .filter(|_| kind != "audio" && kind != "sticker")
            {
                content["caption"] = json!(caption);
            }
            if kind == "document" {
                content["filename"] =
                    json!(media.filename.clone().unwrap_or_else(|| "file".into()));
            }
            if kind == "audio" {
                content["voice"] = json!(m["voice"].as_bool().unwrap_or(false));
            }
            content
        }
        other => {
            return Err(ControlError::bad_request(format!(
                "Unsupported inbound type \"{other}\"."
            )));
        }
    };
    Ok((kind, content))
}

/// Simulates a customer sending a message to the business.
async fn inbound(State(state): State<AppState>, Json(body): Json<Value>) -> ControlResult {
    let from = body
        .get("from")
        .and_then(Value::as_str)
        .and_then(util::normalize_phone)
        .ok_or_else(|| {
            ControlError::bad_request("from must be a phone number with country code.")
        })?;
    let (kind, content) = inbound_message(&state, &body)?;
    let context = body
        .get("context")
        .and_then(|c| c["id"].as_str())
        .map(str::to_string);

    let id = util::wamid();
    let timestamp = now();
    let (contact, message) = {
        let mut store = state.store();
        let (_, _) = store.upsert_contact(&from, body.get("name").and_then(Value::as_str));
        let wa_id = util::wa_id_for(&from, state.config.br_legacy_wa_id);
        let contact = store
            .contacts
            .get_mut(&wa_id)
            .expect("contact was just upserted");
        contact.last_inbound_at = Some(timestamp);
        let contact = contact.clone();
        let message = Message {
            id: id.clone(),
            wa_id: contact.wa_id.clone(),
            direction: Direction::In,
            kind: kind.clone(),
            content: content.clone(),
            context: context.clone(),
            status: "received".into(),
            errors: None,
            category: "service".into(),
            biz_opaque_callback_data: None,
            timestamp,
            created_ms: now_ms(),
        };
        store.push_message(message.clone());
        (contact, message)
    };
    state.emit(Event::Contact(contact.clone()));
    state.emit(Event::Message(message));

    let mut payload = json!({
        "from": contact.wa_id,
        "id": id,
        "timestamp": timestamp.to_string(),
        "type": kind,
    });
    payload[kind.as_str()] = content;
    if let Some(ctx) = context {
        payload["context"] = json!({ "from": state.config.display_phone_digits(), "id": ctx });
    }
    let summary = format!("{} sent {kind}", contact.name);
    let webhook_id = webhook::dispatch(
        &state,
        "message",
        summary,
        webhook::inbound_payload(&state, &contact, payload),
    );
    Ok(Json(
        json!({ "message_id": id, "wa_id": contact.wa_id, "webhook_id": webhook_id }),
    ))
}

/// Customer opens the chat: every delivered outbound message becomes `read`.
async fn read_all(State(state): State<AppState>, Path(wa_id): Path<String>) -> ControlResult {
    let ids: Vec<String> = {
        let store = state.store();
        if !store.contacts.contains_key(&wa_id) {
            return Err(ControlError::not_found(format!(
                "Contact {wa_id} not found."
            )));
        }
        store
            .messages
            .iter()
            .filter(|m| {
                m.wa_id == wa_id
                    && m.direction == Direction::Out
                    && matches!(m.status.as_str(), "sent" | "delivered")
            })
            .map(|m| m.id.clone())
            .collect()
    };
    let updated = ids
        .iter()
        .filter(|id| webhook::update_status(&state, id, "read", None))
        .count();
    Ok(Json(json!({ "updated": updated })))
}

/// Closes the 24-hour customer service window for a contact.
async fn expire_window(State(state): State<AppState>, Path(wa_id): Path<String>) -> ControlResult {
    let contact = {
        let mut store = state.store();
        let contact = store
            .contacts
            .get_mut(&wa_id)
            .ok_or_else(|| ControlError::not_found(format!("Contact {wa_id} not found.")))?;
        contact.last_inbound_at = None;
        contact.conversation = None;
        contact.clone()
    };
    state.emit(Event::Contact(contact.clone()));
    Ok(Json(json!(contact)))
}

async fn upload_media(State(state): State<AppState>, multipart: Multipart) -> Response {
    match graph::store_upload(&state, multipart).await {
        Ok(media) => Json(media.info(&state.config.base_url())).into_response(),
        Err(e) => e.into_response(),
    }
}

async fn download_media(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ControlError> {
    let media = state
        .store()
        .media
        .get(&id)
        .cloned()
        .ok_or_else(|| ControlError::not_found(format!("Media {id} not found.")))?;
    let filename = media
        .filename
        .unwrap_or_else(|| media.id.clone())
        .replace('"', "");
    Ok((
        [
            (header::CONTENT_TYPE, media.mime_type),
            (
                header::CONTENT_DISPOSITION,
                format!("inline; filename=\"{filename}\""),
            ),
            (header::CACHE_CONTROL, "private, max-age=3600".to_string()),
        ],
        media.data,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct MessagesQuery {
    wa_id: Option<String>,
}

async fn messages(State(state): State<AppState>, Query(q): Query<MessagesQuery>) -> Json<Value> {
    let store = state.store();
    let list: Vec<&Message> = store
        .messages
        .iter()
        .filter(|m| q.wa_id.as_deref().is_none_or(|w| m.wa_id == w))
        .collect();
    Json(json!({ "data": list }))
}

/// Applies a partial `chaos` object on top of the current knobs, so setting
/// one of them leaves the others as they were.
fn merge_chaos(current: &Chaos, patch: &Value) -> Result<Chaos, ControlError> {
    let Value::Object(patch) = patch else {
        return Err(ControlError::bad_request("chaos must be an object."));
    };
    let mut merged = json!(current);
    for (key, value) in patch {
        merged[key.as_str()] = value.clone();
    }
    serde_json::from_value::<Chaos>(merged)
        .map(Chaos::clamp)
        .map_err(|e| ControlError::bad_request(format!("Invalid chaos settings: {e}")))
}

/// Partial update: `{"webhook_url"?, "auto_read"?, "chaos"?}`. Fields left out
/// (including individual `chaos` knobs) keep their current value.
async fn update_settings(State(state): State<AppState>, Json(body): Json<Value>) -> ControlResult {
    let webhook_url = match body.get("webhook_url") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) if s.trim().is_empty() => Some(None),
        Some(Value::String(s)) => {
            let s = s.trim();
            if !(s.starts_with("http://") || s.starts_with("https://")) {
                return Err(ControlError::bad_request(
                    "webhook_url must start with http:// or https://.",
                ));
            }
            Some(Some(s.to_string()))
        }
        Some(_) => {
            return Err(ControlError::bad_request(
                "webhook_url must be a string or null.",
            ));
        }
    };
    let auto_read = match body.get("auto_read") {
        None => None,
        Some(Value::Bool(b)) => Some(*b),
        Some(_) => return Err(ControlError::bad_request("auto_read must be a boolean.")),
    };

    let settings = {
        let mut store = state.store();
        let chaos = match body.get("chaos") {
            None => None,
            Some(patch) => Some(merge_chaos(&store.settings.chaos, patch)?),
        };
        if let Some(url) = webhook_url {
            store.settings.webhook_url = url;
        }
        if let Some(auto_read) = auto_read {
            store.settings.auto_read = auto_read;
        }
        if let Some(chaos) = chaos {
            store.settings.chaos = chaos;
        }
        let settings = store.settings.clone();
        // Sent before the lock is released: a Graph request that uses up an
        // armed error right after this must not be reported ahead of it.
        state.emit(Event::Settings(settings.clone()));
        settings
    };
    Ok(Json(json!(settings)))
}

async fn reset(State(state): State<AppState>) -> Json<Value> {
    state.store().reset();
    state.emit(Event::Reset);
    Json(json!({ "success": true }))
}

async fn verify(State(state): State<AppState>) -> Json<Value> {
    match webhook::verify(&state).await {
        Ok(message) => Json(json!({ "ok": true, "message": message })),
        Err(message) => Json(json!({ "ok": false, "message": message })),
    }
}

async fn replay(State(state): State<AppState>, Path(id): Path<String>) -> ControlResult {
    let new_id = webhook::replay(&state, &id)
        .ok_or_else(|| ControlError::not_found(format!("Webhook {id} not found.")))?;
    Ok(Json(json!({ "webhook_id": new_id })))
}

/// Server-Sent Events stream of [`Event`]s. A lagging client gets a `resync`
/// event and should reload `/state`.
async fn events(
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<SseEvent, Infallible>>> {
    let stream = BroadcastStream::new(state.subscribe()).map(|item| {
        let event = match item {
            Ok(event) => SseEvent::default()
                .json_data(&event)
                .unwrap_or_else(|_| SseEvent::default().data("{}")),
            Err(BroadcastStreamRecvError::Lagged(_)) => {
                SseEvent::default().data(r#"{"type":"resync"}"#)
            }
        };
        Ok(event)
    });
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}
