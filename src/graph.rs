//! Graph API routes: the subset of the WhatsApp Cloud API that zapsim emulates.
//!
//! | Method | Path                                   |
//! |--------|----------------------------------------|
//! | POST   | `/{version}/{phone-number-id}/messages` |
//! | POST   | `/{version}/{phone-number-id}/media`    |
//! | GET    | `/{version}/{object-id}`                |
//! | DELETE | `/{version}/{media-id}`                 |
//! | GET    | `/{version}/{waba-id}/message_templates` |
//! | POST   | `/{version}/{waba-id}/message_templates` |
//! | GET    | `/{version}/{waba-id}/phone_numbers`    |

use std::time::{Duration, Instant};

use axum::Json;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::{DeliveryFailure, GraphError};
use crate::store::{ApiLog, AppState, Direction, Event, Media, Message, Template};
use crate::util::{self, now, now_ms};
use crate::validate;
use crate::webhook;

/// Largest request body accepted anywhere (documents may be up to 100 MB).
pub const MAX_UPLOAD: usize = 100 * 1024 * 1024;

type GraphResult = Result<Response, GraphError>;

pub fn router(state: AppState) -> Router<AppState> {
    Router::new()
        .route("/{version}/{id}", get(get_object).delete(delete_object))
        .route("/{version}/{id}/messages", post(send_message))
        .route("/{version}/{id}/media", post(upload_media))
        .route(
            "/{version}/{id}/message_templates",
            get(list_templates).post(create_template),
        )
        .route("/{version}/{id}/phone_numbers", get(list_phone_numbers))
        .route_layer(middleware::from_fn_with_state(state.clone(), chaos))
        .fallback(unknown_path)
        .layer(DefaultBodyLimit::max(MAX_UPLOAD))
        .layer(middleware::from_fn_with_state(state.clone(), auth))
        .layer(middleware::from_fn_with_state(state, log_requests))
}

async fn unknown_path(request: Request) -> GraphError {
    GraphError::unknown_path(request.uri().path())
}

// ---------------------------------------------------------------------------
// Middleware
// ---------------------------------------------------------------------------

/// Requires a bearer token (header or `access_token` query parameter).
/// When `--access-token` is set the token must match it exactly.
async fn auth(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let token = bearer(request.headers()).or_else(|| {
        request.uri().query().and_then(|q| {
            q.split('&')
                .find_map(|kv| kv.strip_prefix("access_token="))
                .map(str::to_string)
        })
    });
    let ok = match (&token, &state.config.access_token) {
        (Some(t), Some(expected)) => t == expected,
        (Some(t), None) => !t.trim().is_empty(),
        (None, _) => false,
    };
    if ok {
        next.run(request).await
    } else {
        GraphError::invalid_token().into_response()
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    scheme
        .eq_ignore_ascii_case("bearer")
        .then(|| token.trim().to_string())
}

/// Chaos `next_error`: while armed, every authenticated Graph request fails
/// with that code.
async fn chaos(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let armed = {
        let mut store = state.store();
        let code = store.take_next_error();
        if code.is_some() {
            // Keeps the remaining count shown in the UI in sync. Sent before the
            // lock is released, so requests arriving together report in the
            // order they used the errors up.
            state.emit(Event::Settings(store.settings.clone()));
        }
        code
    };
    match armed {
        Some(code) => GraphError::from_code(code).into_response(),
        None => next.run(request).await,
    }
}

/// Records every Graph request and response for the inspector.
async fn log_requests(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let started = Instant::now();
    let method = request.method().to_string();
    let path = request.uri().path_and_query().map_or_else(
        || request.uri().path().to_string(),
        |p| p.as_str().to_string(),
    );
    let is_multipart = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|ct| ct.starts_with("multipart/"));

    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, MAX_UPLOAD).await {
        Ok(b) => b,
        Err(_) => {
            return GraphError::invalid_parameter("Request body is too large (maximum 100 MB).")
                .into_response();
        }
    };
    let request_log = if is_multipart {
        Value::String(format!("<multipart/form-data, {} bytes>", bytes.len()))
    } else {
        body_value(&bytes)
    };
    let response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;

    let (parts, body) = response.into_parts();
    let bytes = axum::body::to_bytes(body, MAX_UPLOAD)
        .await
        .unwrap_or_default();
    let log = ApiLog {
        id: util::short_id(),
        at_ms: now_ms(),
        method,
        path,
        status: parts.status.as_u16(),
        duration_ms: started.elapsed().as_millis() as u64,
        request: request_log,
        response: body_value(&bytes),
    };
    state.store().push_log(log.clone());
    state.emit(Event::ApiLog(log));
    Response::from_parts(parts, Body::from(bytes))
}

fn body_value(bytes: &Bytes) -> Value {
    if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(bytes).into_owned()))
    }
}

// ---------------------------------------------------------------------------
// Messages
// ---------------------------------------------------------------------------

fn check_phone_number_id(state: &AppState, id: &str) -> Result<(), GraphError> {
    if id == state.config.phone_number_id {
        Ok(())
    } else {
        Err(GraphError::unknown_object(id))
    }
}

fn check_waba_id(state: &AppState, id: &str) -> Result<(), GraphError> {
    if id == state.config.waba_id {
        Ok(())
    } else {
        Err(GraphError::unknown_object(id))
    }
}

fn parse_json(body: &Bytes) -> Result<Value, GraphError> {
    let value: Value = serde_json::from_slice(body).map_err(|e| {
        GraphError::invalid_parameter(format!("Request body is not valid JSON: {e}"))
    })?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(GraphError::invalid_parameter(
            "Request body must be a JSON object.",
        ))
    }
}

async fn send_message(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
    body: Bytes,
) -> GraphResult {
    let body = parse_json(&body)?;
    check_phone_number_id(&state, &id)?;
    if !state.store().limiter.try_acquire() {
        return Err(GraphError::rate_limited());
    }

    if body.get("status").and_then(Value::as_str) == Some("read") {
        return mark_read(&state, &body);
    }

    let out = {
        let store = state.store();
        validate::outbound(&body, &store)?
    };

    let message_id = util::wamid();
    let is_template = out.kind == "template";
    let (contact, failure) = {
        let mut store = state.store();
        let (contact, created) = store.upsert_contact(&out.to, None);
        if created {
            state.emit(Event::Contact(contact.clone()));
        }
        let failure = if !is_template && !store.window_open(&contact) {
            Some(DeliveryFailure::WindowClosed)
        } else if store.settings.chaos.fail_rate > 0.0
            && fastrand::f64() < store.settings.chaos.fail_rate
        {
            Some(DeliveryFailure::Undeliverable)
        } else {
            None
        };
        let message = Message {
            id: message_id.clone(),
            wa_id: contact.wa_id.clone(),
            direction: Direction::Out,
            kind: out.kind.clone(),
            content: out.content.clone(),
            context: out.context.clone(),
            status: "accepted".into(),
            errors: None,
            category: out.category.clone(),
            biz_opaque_callback_data: out.biz_opaque.clone(),
            timestamp: now(),
            created_ms: now_ms(),
        };
        store.push_message(message.clone());
        state.emit(Event::Message(message));
        (contact, failure)
    };
    // A new message from the business ends any typing indicator.
    state.emit(Event::Typing {
        wa_id: contact.wa_id.clone(),
        active: false,
    });

    spawn_lifecycle(state.clone(), message_id.clone(), failure);

    let mut message = json!({ "id": message_id });
    if is_template {
        message["message_status"] = json!("accepted");
    }
    Ok(Json(json!({
        "messaging_product": "whatsapp",
        "contacts": [{ "input": out.input, "wa_id": contact.wa_id }],
        "messages": [message],
    }))
    .into_response())
}

/// Simulates the delivery lifecycle: `sent` → `delivered` → (`read`), or `failed`.
fn spawn_lifecycle(state: AppState, id: String, failure: Option<DeliveryFailure>) {
    let delay = Duration::from_millis(state.config.status_delay_ms);
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        if let Some(failure) = failure {
            webhook::update_status(&state, &id, "failed", Some(failure));
            return;
        }
        webhook::update_status(&state, &id, "sent", None);
        tokio::time::sleep(delay).await;
        webhook::update_status(&state, &id, "delivered", None);
        if state.store().settings.auto_read {
            tokio::time::sleep(delay * 2).await;
            webhook::update_status(&state, &id, "read", None);
        }
    });
}

/// `{"status":"read","message_id":"…"}` marks an inbound message (and every
/// earlier one from the same customer) as read; `typing_indicator` shows
/// "typing…" in the customer's chat.
fn mark_read(state: &AppState, body: &Value) -> GraphResult {
    let Some(target) = body.get("message_id").and_then(Value::as_str) else {
        return Err(GraphError::missing("message_id"));
    };
    let (wa_id, updated) = {
        let mut store = state.store();
        let Some(pos) = store
            .messages
            .iter()
            .position(|m| m.id == target && m.direction == Direction::In)
        else {
            return Err(GraphError::invalid_parameter(format!(
                "Message {target} was not found or was not sent by a customer."
            )));
        };
        let wa_id = store.messages[pos].wa_id.clone();
        let mut updated = Vec::new();
        for m in store.messages.iter_mut().take(pos + 1) {
            if m.wa_id == wa_id && m.direction == Direction::In && m.status != "read" {
                m.status = "read".into();
                updated.push(m.clone());
            }
        }
        (wa_id, updated)
    };
    for m in updated {
        state.emit(Event::Message(m));
    }
    if let Some(indicator) = body.get("typing_indicator") {
        match indicator.get("type").and_then(Value::as_str) {
            Some("text") => state.emit(Event::Typing {
                wa_id,
                active: true,
            }),
            _ => {
                return Err(GraphError::invalid_value(
                    "typing_indicator.type must be \"text\".",
                ));
            }
        }
    }
    Ok(Json(json!({ "success": true })).into_response())
}

// ---------------------------------------------------------------------------
// Media
// ---------------------------------------------------------------------------

/// Size limits per media family, from the Cloud API documentation.
fn max_size(mime: &str) -> usize {
    match mime {
        "image/webp" => 500 * 1024,
        m if m.starts_with("image/") => 5 * 1024 * 1024,
        m if m.starts_with("video/") || m.starts_with("audio/") => 16 * 1024 * 1024,
        _ => MAX_UPLOAD,
    }
}

/// Reads a `file` (+ optional `type`) multipart upload and stores it.
pub async fn store_upload(state: &AppState, mut multipart: Multipart) -> Result<Media, GraphError> {
    let mut file: Option<(Bytes, Option<String>, Option<String>)> = None;
    let mut declared_type: Option<String> = None;
    let mut product: Option<String> = None;
    while let Some(field) = multipart
        .next_field()
        .await
        .map_err(|e| GraphError::invalid_parameter(format!("Malformed multipart body: {e}")))?
    {
        match field.name().unwrap_or_default() {
            "file" => {
                let filename = field.file_name().map(str::to_string);
                let content_type = field.content_type().map(str::to_string);
                let data = field.bytes().await.map_err(|e| {
                    GraphError::invalid_parameter(format!("Could not read file: {e}"))
                })?;
                file = Some((data, filename, content_type));
            }
            "type" => declared_type = field.text().await.ok(),
            "messaging_product" => product = field.text().await.ok(),
            _ => {}
        }
    }
    if product.as_deref().is_some_and(|p| p != "whatsapp") {
        return Err(GraphError::invalid_parameter(
            "messaging_product must be \"whatsapp\".",
        ));
    }
    let Some((data, filename, content_type)) = file else {
        return Err(GraphError::missing("file"));
    };
    let mime_type = declared_type
        .filter(|t| t.contains('/'))
        .or(content_type)
        .unwrap_or_else(|| "application/octet-stream".into());
    if data.is_empty() {
        return Err(GraphError::invalid_value("The uploaded file is empty."));
    }
    let limit = max_size(&mime_type);
    if data.len() > limit {
        return Err(GraphError::invalid_value(format!(
            "File is {} bytes; the limit for {mime_type} is {limit} bytes.",
            data.len()
        )));
    }
    let media = Media {
        id: util::numeric_id(),
        sha256: util::sha256_hex(&data),
        mime_type,
        filename,
        data,
    };
    state.store().media.insert(media.id.clone(), media.clone());
    Ok(media)
}

async fn upload_media(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
    multipart: Multipart,
) -> GraphResult {
    check_phone_number_id(&state, &id)?;
    let media = store_upload(&state, multipart).await?;
    Ok(Json(json!({ "id": media.id })).into_response())
}

fn phone_number_info(state: &AppState) -> Value {
    json!({
        "verified_name": state.config.business_name,
        "code_verification_status": "VERIFIED",
        "display_phone_number": state.config.display_phone_number,
        "quality_rating": "GREEN",
        "platform_type": "CLOUD_API",
        "throughput": { "level": "STANDARD" },
        "id": state.config.phone_number_id,
    })
}

async fn get_object(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
) -> GraphResult {
    let config = &state.config;
    if id == config.phone_number_id {
        return Ok(Json(phone_number_info(&state)).into_response());
    }
    if id == config.waba_id {
        return Ok(Json(json!({
            "id": config.waba_id,
            "name": config.business_name,
            "timezone_id": "1",
            "message_template_namespace": util::sha256_hex(config.waba_id.as_bytes())[..36].to_string(),
        }))
        .into_response());
    }
    let store = state.store();
    if let Some(media) = store.media.get(&id) {
        return Ok(Json(media.info(&config.base_url())).into_response());
    }
    if let Some(t) = store.templates.iter().find(|t| t.id == id) {
        return Ok(Json(t.to_graph()).into_response());
    }
    Err(GraphError::unknown_object(&id))
}

async fn delete_object(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
) -> GraphResult {
    if state.store().media.remove(&id).is_some() {
        Ok(Json(json!({ "success": true })).into_response())
    } else {
        Err(GraphError::unknown_object(&id))
    }
}

// ---------------------------------------------------------------------------
// Templates and phone numbers
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
struct TemplateQuery {
    name: Option<String>,
    status: Option<String>,
    language: Option<String>,
    limit: Option<usize>,
    after: Option<String>,
}

fn cursor(index: usize) -> String {
    STANDARD.encode(index.to_string())
}

fn parse_cursor(cursor: &str) -> Option<usize> {
    String::from_utf8(STANDARD.decode(cursor).ok()?)
        .ok()?
        .parse()
        .ok()
}

async fn list_templates(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
    Query(query): Query<TemplateQuery>,
    uri: Uri,
) -> GraphResult {
    check_waba_id(&state, &id)?;
    let store = state.store();
    let matching: Vec<&Template> = store
        .templates
        .iter()
        .filter(|t| query.name.as_deref().is_none_or(|n| t.name.contains(n)))
        .filter(|t| {
            query
                .status
                .as_deref()
                .is_none_or(|s| t.status.eq_ignore_ascii_case(s))
        })
        .filter(|t| query.language.as_deref().is_none_or(|l| t.language == l))
        .collect();
    let start = query
        .after
        .as_deref()
        .and_then(parse_cursor)
        .unwrap_or(0)
        .min(matching.len());
    let limit = query.limit.unwrap_or(25).clamp(1, 100);
    let page: Vec<Value> = matching
        .iter()
        .skip(start)
        .take(limit)
        .map(|t| t.to_graph())
        .collect();
    let end = start + page.len();
    let mut paging = json!({ "cursors": { "before": cursor(start), "after": cursor(end) } });
    if end < matching.len() {
        // Same request (version, filters, limit) with the cursor moved forward.
        let mut next = format!("{}{}?", state.config.base_url(), uri.path());
        for pair in uri.query().unwrap_or_default().split('&') {
            if !pair.is_empty() && !pair.starts_with("after=") {
                next.push_str(pair);
                next.push('&');
            }
        }
        next.push_str(&format!("after={}", cursor(end)));
        paging["next"] = json!(next);
    }
    Ok(Json(json!({ "data": page, "paging": paging })).into_response())
}

async fn create_template(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
    body: Bytes,
) -> GraphResult {
    check_waba_id(&state, &id)?;
    let body = parse_json(&body)?;
    let name = body
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| GraphError::missing("name"))?;
    if name.is_empty()
        || name.len() > 512
        || !name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(GraphError::invalid_parameter(
            "name may only contain lowercase letters, digits and underscores (max 512 characters).",
        ));
    }
    let language = body
        .get("language")
        .and_then(Value::as_str)
        .ok_or_else(|| GraphError::missing("language"))?;
    let category = body
        .get("category")
        .and_then(Value::as_str)
        .ok_or_else(|| GraphError::missing("category"))?
        .to_ascii_uppercase();
    if !matches!(
        category.as_str(),
        "MARKETING" | "UTILITY" | "AUTHENTICATION"
    ) {
        return Err(GraphError::invalid_parameter(
            "category must be MARKETING, UTILITY or AUTHENTICATION.",
        ));
    }
    let components = body
        .get("components")
        .and_then(Value::as_array)
        .cloned()
        .ok_or_else(|| GraphError::missing("components"))?;
    if !components.iter().any(|c| {
        c["type"]
            .as_str()
            .is_some_and(|t| t.eq_ignore_ascii_case("BODY"))
    }) {
        return Err(GraphError::invalid_parameter(
            "components must include a BODY component.",
        ));
    }

    let template = {
        let mut store = state.store();
        if store.find_template(name, language).is_some() {
            let mut e = GraphError::invalid_parameter(format!(
                "Content in this language already exists: {name} ({language})."
            ));
            e.subcode = Some(2_388_023);
            return Err(e);
        }
        store.add_template(Template {
            id: String::new(),
            name: name.to_string(),
            language: language.to_string(),
            category: category.clone(),
            status: "PENDING".into(),
            components,
        })
    };
    state.emit(Event::Template(template.clone()));

    // Review is instant in the simulator, but still asynchronous.
    let approve_state = state.clone();
    let template_id = template.id.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(
            approve_state.config.status_delay_ms * 4,
        ))
        .await;
        approve_template(&approve_state, &template_id);
    });

    Ok((
        StatusCode::OK,
        Json(json!({ "id": template.id, "status": "PENDING", "category": category })),
    )
        .into_response())
}

fn approve_template(state: &AppState, id: &str) {
    let template = {
        let mut store = state.store();
        let Some(t) = store.templates.iter_mut().find(|t| t.id == id) else {
            return;
        };
        t.status = "APPROVED".into();
        t.clone()
    };
    state.emit(Event::Template(template.clone()));
    let payload = webhook::envelope(
        state,
        "message_template_status_update",
        json!({
            "event": "APPROVED",
            "message_template_id": template.id.parse::<u64>().unwrap_or_default(),
            "message_template_name": template.name,
            "message_template_language": template.language,
            "reason": "NONE",
        }),
    );
    webhook::dispatch(
        state,
        "template",
        format!("Template {} approved", template.name),
        payload,
    );
}

async fn list_phone_numbers(
    State(state): State<AppState>,
    Path((_version, id)): Path<(String, String)>,
) -> GraphResult {
    check_waba_id(&state, &id)?;
    Ok(Json(json!({
        "data": [phone_number_info(&state)],
        "paging": { "cursors": { "before": cursor(0), "after": cursor(1) } },
    }))
    .into_response())
}
