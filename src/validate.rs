//! Validation of outbound `/messages` payloads.
//!
//! The rules mirror the limits documented for the Cloud API so that a payload
//! accepted by zapsim is very likely to be accepted in production, and a payload
//! rejected by production is rejected here with the same error code.

use std::collections::HashSet;

use serde_json::{Value, json};

use crate::error::GraphError;
use crate::store::Store;
use crate::util::{self, count_placeholders, fill_placeholders, named_placeholders};

const MEDIA_TYPES: [&str; 5] = ["image", "video", "audio", "document", "sticker"];
const CAPTION_TYPES: [&str; 3] = ["image", "video", "document"];

/// A validated outbound message, ready to be stored and delivered.
#[derive(Debug, Clone)]
pub struct Outbound {
    /// Normalized recipient phone number (digits only).
    pub to: String,
    /// Recipient exactly as the client sent it (echoed back in `contacts[].input`).
    pub input: String,
    pub kind: String,
    /// Type-specific object (for templates, enriched with the rendered text).
    pub content: Value,
    pub context: Option<String>,
    pub biz_opaque: Option<String>,
    /// Pricing category: `service` unless a template is sent.
    pub category: String,
}

fn str_field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn require_str<'a>(v: &'a Value, key: &str, path: &str) -> Result<&'a str, GraphError> {
    match v.get(key) {
        None | Some(Value::Null) => Err(GraphError::missing(path)),
        Some(Value::String(s)) => Ok(s),
        Some(_) => Err(GraphError::invalid_value(format!(
            "{path} must be a string."
        ))),
    }
}

fn check_len(value: &str, max: usize, path: &str) -> Result<(), GraphError> {
    let len = value.chars().count();
    if len > max {
        return Err(GraphError::invalid_value(format!(
            "{path} is too long: {len} characters (maximum {max})."
        )));
    }
    Ok(())
}

fn check_range(value: &str, min: usize, max: usize, path: &str) -> Result<(), GraphError> {
    if value.chars().count() < min {
        return Err(GraphError::invalid_value(format!(
            "{path} must not be empty."
        )));
    }
    check_len(value, max, path)
}

fn is_http_url(s: &str) -> bool {
    let s = s.trim();
    (s.starts_with("https://") || s.starts_with("http://")) && s.len() > "https://".len()
}

/// Validates a `POST /{phone-number-id}/messages` body (excluding read receipts).
pub fn outbound(body: &Value, store: &Store) -> Result<Outbound, GraphError> {
    match str_field(body, "messaging_product") {
        Some("whatsapp") => {}
        Some(other) => {
            return Err(GraphError::invalid_parameter(format!(
                "messaging_product must be \"whatsapp\", got \"{other}\"."
            )));
        }
        None => {
            return Err(GraphError::invalid_parameter(
                "The parameter messaging_product is required.",
            ));
        }
    }

    if let Some(rt) = str_field(body, "recipient_type")
        && rt != "individual"
    {
        return Err(GraphError::invalid_parameter(format!(
            "recipient_type \"{rt}\" is not supported by zapsim (use \"individual\")."
        )));
    }

    let input = match body.get("to") {
        Some(Value::String(s)) if !s.trim().is_empty() => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => {
            return Err(GraphError::invalid_parameter(
                "The parameter to is required.",
            ));
        }
    };
    let to = util::normalize_phone(&input).ok_or_else(|| {
        GraphError::invalid_parameter(format!("Invalid recipient phone number: {input}"))
    })?;

    let kind = str_field(body, "type").unwrap_or("text").to_string();
    // Looked at only once the type is known: an unsupported type is error 100
    // whether or not an object with its name came along.
    let payload = match body.get(&kind).filter(|v| !v.is_null()) {
        Some(p) if p.is_object() || (kind == "contacts" && p.is_array()) => Ok(p),
        Some(_) => Err(GraphError::invalid_value(format!(
            "{kind} must be an object."
        ))),
        None => Err(GraphError::missing(&kind)),
    };

    let mut category = "service".to_string();
    let content = match kind.as_str() {
        "text" => text(payload?)?,
        k if MEDIA_TYPES.contains(&k) => media(k, payload?, store)?,
        "location" => location(payload?)?,
        "contacts" => contacts(payload?)?,
        "reaction" => reaction(payload?)?,
        "interactive" => interactive(payload?)?,
        "template" => {
            let (content, cat) = template(payload?, store)?;
            category = cat;
            content
        }
        other => {
            return Err(GraphError::invalid_parameter(format!(
                "Unsupported message type \"{other}\"."
            )));
        }
    };

    let context = match body.get("context") {
        None | Some(Value::Null) => None,
        Some(c) => Some(
            str_field(c, "message_id")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| GraphError::missing("context['message_id']"))?
                .to_string(),
        ),
    };

    let biz_opaque = match body.get("biz_opaque_callback_data") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            check_len(s, 512, "biz_opaque_callback_data")?;
            Some(s.clone())
        }
        Some(_) => {
            return Err(GraphError::invalid_value(
                "biz_opaque_callback_data must be a string.",
            ));
        }
    };

    Ok(Outbound {
        to,
        input,
        kind,
        content,
        context,
        biz_opaque,
        category,
    })
}

fn text(p: &Value) -> Result<Value, GraphError> {
    let body = require_str(p, "body", "text['body']")?;
    if body.trim().is_empty() {
        return Err(GraphError::invalid_value("text['body'] must not be empty."));
    }
    check_len(body, 4096, "text['body']")?;
    Ok(
        json!({ "body": body, "preview_url": p.get("preview_url").and_then(Value::as_bool).unwrap_or(false) }),
    )
}

fn media(kind: &str, p: &Value, store: &Store) -> Result<Value, GraphError> {
    let id = str_field(p, "id").filter(|s| !s.is_empty());
    let link = str_field(p, "link").filter(|s| !s.is_empty());
    let mut out = json!({});
    match (id, link) {
        (Some(_), Some(_)) => {
            return Err(GraphError::invalid_parameter(format!(
                "{kind}: provide either id or link, not both."
            )));
        }
        (None, None) => {
            return Err(GraphError::missing(&format!(
                "{kind}['id'] or {kind}['link']"
            )));
        }
        (Some(id), None) => {
            let media = store.media.get(id).ok_or_else(|| {
                GraphError::invalid_parameter(format!(
                    "{kind}['id']: media {id} was not found. Upload it first."
                ))
            })?;
            out["id"] = json!(id);
            out["mime_type"] = json!(media.mime_type);
            out["sha256"] = json!(media.sha256);
            if let Some(f) = &media.filename {
                out["filename"] = json!(f);
            }
        }
        (None, Some(link)) => {
            if !is_http_url(link) {
                return Err(GraphError::invalid_value(format!(
                    "{kind}['link'] must be an http(s) URL."
                )));
            }
            out["link"] = json!(link);
        }
    }
    if let Some(caption) = str_field(p, "caption") {
        if !CAPTION_TYPES.contains(&kind) {
            return Err(GraphError::invalid_parameter(format!(
                "{kind} messages do not support a caption."
            )));
        }
        check_len(caption, 1024, &format!("{kind}['caption']"))?;
        out["caption"] = json!(caption);
    }
    if kind == "document"
        && let Some(f) = str_field(p, "filename")
    {
        out["filename"] = json!(f);
    }
    Ok(out)
}

fn location(p: &Value) -> Result<Value, GraphError> {
    let coord = |key: &str, limit: f64| -> Result<f64, GraphError> {
        let path = format!("location['{key}']");
        let v = p.get(key).ok_or_else(|| GraphError::missing(&path))?;
        let n = v
            .as_f64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            .ok_or_else(|| GraphError::invalid_value(format!("{path} must be a number.")))?;
        if !(-limit..=limit).contains(&n) {
            return Err(GraphError::invalid_value(format!(
                "{path} must be between -{limit} and {limit}."
            )));
        }
        Ok(n)
    };
    let mut out =
        json!({ "latitude": coord("latitude", 90.0)?, "longitude": coord("longitude", 180.0)? });
    for key in ["name", "address"] {
        if let Some(s) = str_field(p, key) {
            out[key] = json!(s);
        }
    }
    Ok(out)
}

fn contacts(p: &Value) -> Result<Value, GraphError> {
    let list = p
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or_else(|| GraphError::invalid_value("contacts must be a non-empty array."))?;
    for (i, c) in list.iter().enumerate() {
        let name = c
            .get("name")
            .and_then(|n| str_field(n, "formatted_name"))
            .filter(|s| !s.trim().is_empty());
        if name.is_none() {
            return Err(GraphError::missing(&format!(
                "contacts[{i}]['name']['formatted_name']"
            )));
        }
    }
    Ok(json!({ "contacts": list }))
}

fn reaction(p: &Value) -> Result<Value, GraphError> {
    let message_id = require_str(p, "message_id", "reaction['message_id']")?;
    if message_id.is_empty() {
        return Err(GraphError::invalid_value(
            "reaction['message_id'] must not be empty.",
        ));
    }
    // An empty emoji removes a previous reaction.
    let emoji = str_field(p, "emoji").unwrap_or_default();
    if emoji.chars().count() > 10 {
        return Err(GraphError::invalid_value(
            "reaction['emoji'] must be a single emoji.",
        ));
    }
    Ok(json!({ "message_id": message_id, "emoji": emoji }))
}

fn interactive(p: &Value) -> Result<Value, GraphError> {
    let kind = require_str(p, "type", "interactive['type']")?;

    let body = p.get("body").and_then(|b| str_field(b, "text"));
    // List messages allow a longer body than reply buttons and CTA URL buttons.
    let body_max = if kind == "list" { 4096 } else { 1024 };
    match (kind, body) {
        (_, Some(t)) => check_range(t, 1, body_max, "interactive['body']['text']")?,
        ("button" | "list" | "cta_url", None) => {
            return Err(GraphError::missing("interactive['body']['text']"));
        }
        _ => {}
    }
    if let Some(f) = p.get("footer").and_then(|f| str_field(f, "text")) {
        check_len(f, 60, "interactive['footer']['text']")?;
    }
    if let Some(h) = p.get("header").filter(|h| !h.is_null()) {
        let htype = require_str(h, "type", "interactive['header']['type']")?;
        match htype {
            "text" => check_range(
                require_str(h, "text", "interactive['header']['text']")?,
                1,
                60,
                "interactive['header']['text']",
            )?,
            "image" | "video" | "document" if kind != "list" => {
                let m = h.get(htype).ok_or_else(|| {
                    GraphError::missing(&format!("interactive['header']['{htype}']"))
                })?;
                if str_field(m, "id").is_none() && str_field(m, "link").is_none() {
                    return Err(GraphError::missing(&format!(
                        "interactive['header']['{htype}']['link']"
                    )));
                }
            }
            other => {
                return Err(GraphError::invalid_value(format!(
                    "interactive['header']['type'] \"{other}\" is not allowed for {kind} messages."
                )));
            }
        }
    }

    let action = p
        .get("action")
        .ok_or_else(|| GraphError::missing("interactive['action']"))?;
    match kind {
        "button" => buttons(action)?,
        "list" => list(action)?,
        "cta_url" => cta_url(action)?,
        other => {
            return Err(GraphError::invalid_value(format!(
                "interactive['type'] \"{other}\" is not supported (button, list, cta_url)."
            )));
        }
    }
    Ok(p.clone())
}

fn buttons(action: &Value) -> Result<(), GraphError> {
    let list = action
        .get("buttons")
        .and_then(Value::as_array)
        .ok_or_else(|| GraphError::missing("interactive['action']['buttons']"))?;
    if list.is_empty() || list.len() > 3 {
        return Err(GraphError::invalid_value(format!(
            "interactive['action']['buttons'] must have 1 to 3 buttons, got {}.",
            list.len()
        )));
    }
    let mut ids = HashSet::new();
    let mut titles = HashSet::new();
    for (i, b) in list.iter().enumerate() {
        let path = format!("interactive['action']['buttons'][{i}]");
        if str_field(b, "type") != Some("reply") {
            return Err(GraphError::invalid_value(format!(
                "{path}['type'] must be \"reply\"."
            )));
        }
        let reply = b
            .get("reply")
            .ok_or_else(|| GraphError::missing(&format!("{path}['reply']")))?;
        let id = require_str(reply, "id", &format!("{path}['reply']['id']"))?;
        let title = require_str(reply, "title", &format!("{path}['reply']['title']"))?;
        check_range(id, 1, 256, &format!("{path}['reply']['id']"))?;
        check_range(title, 1, 20, &format!("{path}['reply']['title']"))?;
        if !ids.insert(id) {
            return Err(GraphError::invalid_value(format!(
                "Duplicate button id \"{id}\"."
            )));
        }
        if !titles.insert(title) {
            return Err(GraphError::invalid_value(format!(
                "Duplicate button title \"{title}\"."
            )));
        }
    }
    Ok(())
}

fn list(action: &Value) -> Result<(), GraphError> {
    let button = require_str(action, "button", "interactive['action']['button']")?;
    check_range(button, 1, 20, "interactive['action']['button']")?;
    let sections = action
        .get("sections")
        .and_then(Value::as_array)
        .ok_or_else(|| GraphError::missing("interactive['action']['sections']"))?;
    if sections.is_empty() || sections.len() > 10 {
        return Err(GraphError::invalid_value(
            "interactive['action']['sections'] must have 1 to 10 sections.",
        ));
    }
    let mut ids = HashSet::new();
    let mut total = 0;
    for (s, section) in sections.iter().enumerate() {
        let path = format!("interactive['action']['sections'][{s}]");
        match str_field(section, "title") {
            Some(t) => check_len(t, 24, &format!("{path}['title']"))?,
            None if sections.len() > 1 => {
                return Err(GraphError::missing(&format!("{path}['title']")));
            }
            None => {}
        }
        let rows = section
            .get("rows")
            .and_then(Value::as_array)
            .filter(|r| !r.is_empty())
            .ok_or_else(|| GraphError::missing(&format!("{path}['rows']")))?;
        total += rows.len();
        for (r, row) in rows.iter().enumerate() {
            let rp = format!("{path}['rows'][{r}]");
            let id = require_str(row, "id", &format!("{rp}['id']"))?;
            check_range(id, 1, 200, &format!("{rp}['id']"))?;
            check_range(
                require_str(row, "title", &format!("{rp}['title']"))?,
                1,
                24,
                &format!("{rp}['title']"),
            )?;
            if let Some(d) = str_field(row, "description") {
                check_len(d, 72, &format!("{rp}['description']"))?;
            }
            if !ids.insert(id) {
                return Err(GraphError::invalid_value(format!(
                    "Duplicate row id \"{id}\"."
                )));
            }
        }
    }
    if total > 10 {
        return Err(GraphError::invalid_value(format!(
            "A list message can have at most 10 rows in total, got {total}."
        )));
    }
    Ok(())
}

fn cta_url(action: &Value) -> Result<(), GraphError> {
    if str_field(action, "name") != Some("cta_url") {
        return Err(GraphError::invalid_value(
            "interactive['action']['name'] must be \"cta_url\".",
        ));
    }
    let params = action
        .get("parameters")
        .ok_or_else(|| GraphError::missing("interactive['action']['parameters']"))?;
    let text = require_str(
        params,
        "display_text",
        "interactive['action']['parameters']['display_text']",
    )?;
    check_range(
        text,
        1,
        20,
        "interactive['action']['parameters']['display_text']",
    )?;
    let url = require_str(params, "url", "interactive['action']['parameters']['url']")?;
    if !is_http_url(url) {
        return Err(GraphError::invalid_value(
            "interactive['action']['parameters']['url'] must be an http(s) URL.",
        ));
    }
    Ok(())
}

/// Renders a template parameter as the customer would see it.
fn render_param(p: &Value) -> Option<String> {
    match str_field(p, "type")? {
        "text" => str_field(p, "text").map(str::to_string),
        "currency" => p
            .get("currency")
            .and_then(|c| str_field(c, "fallback_value"))
            .map(str::to_string),
        "date_time" => p
            .get("date_time")
            .and_then(|c| str_field(c, "fallback_value"))
            .map(str::to_string),
        _ => None,
    }
}

fn template(p: &Value, store: &Store) -> Result<(Value, String), GraphError> {
    let name = require_str(p, "name", "template['name']")?;
    let language = p
        .get("language")
        .and_then(|l| str_field(l, "code"))
        .ok_or_else(|| GraphError::missing("template['language']['code']"))?;
    let tpl = store
        .find_template(name, language)
        .filter(|t| t.status == "APPROVED")
        .ok_or_else(|| GraphError::template_not_found(name, language))?;

    let empty = Vec::new();
    let sent = p
        .get("components")
        .and_then(Value::as_array)
        .unwrap_or(&empty);
    let params_for = |kind: &str| -> Vec<&Value> {
        sent.iter()
            .find(|c| str_field(c, "type").is_some_and(|t| t.eq_ignore_ascii_case(kind)))
            .and_then(|c| c.get("parameters"))
            .and_then(Value::as_array)
            .map(|a| a.iter().collect())
            .unwrap_or_default()
    };

    let mut rendered = json!({});
    for kind in ["header", "body"] {
        let Some(component) = tpl.component(kind) else {
            continue;
        };
        let params = params_for(kind);
        let text = str_field(component, "text").unwrap_or_default();
        let is_text = kind == "body"
            || str_field(component, "format").is_none_or(|f| f.eq_ignore_ascii_case("text"));
        if is_text {
            let named = named_placeholders(text);
            let expected = if named.is_empty() {
                count_placeholders(text)
            } else {
                named.len()
            };
            if params.len() != expected {
                return Err(GraphError::template_params(kind, params.len(), expected));
            }
            // Named parameters are matched by `parameter_name`, in any order.
            for name in &named {
                if !params
                    .iter()
                    .any(|p| str_field(p, "parameter_name") == Some(name))
                {
                    return Err(GraphError::invalid_parameter(format!(
                        "template {kind} needs a parameter with parameter_name '{name}'."
                    )));
                }
            }
            let values = params
                .iter()
                .enumerate()
                .map(|(i, p)| {
                    let value = render_param(p).ok_or_else(|| {
                        GraphError::invalid_value(format!(
                            "template {kind} parameter {} is not a supported type.",
                            i + 1
                        ))
                    })?;
                    let name = match str_field(p, "parameter_name") {
                        Some(name) if !named.is_empty() => name.to_string(),
                        _ => (i + 1).to_string(),
                    };
                    Ok((name, value))
                })
                .collect::<Result<Vec<_>, _>>()?;
            if !text.is_empty() {
                rendered[kind] = json!(fill_placeholders(text, &values));
            }
        } else {
            // Media header (IMAGE/VIDEO/DOCUMENT): expects one media parameter.
            let format = str_field(component, "format")
                .unwrap_or_default()
                .to_ascii_lowercase();
            let media = params.first().and_then(|p| p.get(&format));
            match media {
                Some(m) => {
                    rendered["header_media"] =
                        json!({ "type": format, "link": m.get("link"), "id": m.get("id") })
                }
                None => return Err(GraphError::template_params("header", params.len(), 1)),
            }
        }
    }
    if let Some(footer) = tpl.component("footer").and_then(|c| str_field(c, "text")) {
        rendered["footer"] = json!(footer);
    }
    if let Some(buttons) = tpl.component("buttons").and_then(|c| c.get("buttons")) {
        rendered["buttons"] = buttons.clone();
    }

    let content = json!({
        "name": name,
        "language": { "code": language },
        "components": sent,
        "rendered": rendered,
    });
    Ok((content, tpl.category.to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;

    fn store() -> Store {
        Store::new(&Config::for_tests())
    }

    fn code(r: Result<Outbound, GraphError>) -> u32 {
        r.expect_err("expected an error").code
    }

    #[test]
    fn accepts_plain_text() {
        let body = json!({ "messaging_product": "whatsapp", "to": "+55 11 99999-0001", "type": "text", "text": { "body": "hi" } });
        let out = outbound(&body, &store()).unwrap();
        assert_eq!(out.to, "5511999990001");
        assert_eq!(out.category, "service");
    }

    #[test]
    fn text_limits() {
        let s = store();
        let missing = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "text", "text": {} });
        assert_eq!(code(outbound(&missing, &s)), 131008);
        let long = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "text": { "body": "a".repeat(4097) } });
        assert_eq!(code(outbound(&long, &s)), 131009);
        let no_product = json!({ "to": "5511999990001", "text": { "body": "x" } });
        assert_eq!(code(outbound(&no_product, &s)), 100);
    }

    #[test]
    fn rejects_four_buttons() {
        let btn = |i: u32| json!({ "type": "reply", "reply": { "id": format!("b{i}"), "title": format!("Option {i}") } });
        let body = json!({
            "messaging_product": "whatsapp", "to": "5511999990001", "type": "interactive",
            "interactive": { "type": "button", "body": { "text": "Pick" }, "action": { "buttons": [btn(1), btn(2), btn(3), btn(4)] } }
        });
        assert_eq!(code(outbound(&body, &store())), 131009);
    }

    #[test]
    fn list_row_limit_is_global() {
        let rows: Vec<Value> = (0..6)
            .map(|i| json!({ "id": format!("r{i}"), "title": "Row" }))
            .collect();
        let body = json!({
            "messaging_product": "whatsapp", "to": "5511999990001", "type": "interactive",
            "interactive": { "type": "list", "body": { "text": "Menu" }, "action": {
                "button": "Open",
                "sections": [ { "title": "A", "rows": rows }, { "title": "B", "rows": rows.iter().map(|r| {
                    let mut r = r.clone(); r["id"] = json!(format!("{}b", r["id"].as_str().unwrap())); r
                }).collect::<Vec<_>>() } ]
            } }
        });
        assert_eq!(code(outbound(&body, &store())), 131009);
    }

    #[test]
    fn list_body_may_be_longer_than_button_body() {
        let s = store();
        let list = |len: usize| {
            json!({
                "messaging_product": "whatsapp", "to": "5511999990001", "type": "interactive",
                "interactive": { "type": "list", "body": { "text": "a".repeat(len) }, "action": {
                    "button": "Open", "sections": [ { "rows": [ { "id": "r1", "title": "Row" } ] } ]
                } }
            })
        };
        assert!(outbound(&list(4096), &s).is_ok());
        assert_eq!(code(outbound(&list(4097), &s)), 131009);

        let buttons = |len: usize| {
            json!({
                "messaging_product": "whatsapp", "to": "5511999990001", "type": "interactive",
                "interactive": { "type": "button", "body": { "text": "a".repeat(len) }, "action": {
                    "buttons": [ { "type": "reply", "reply": { "id": "b1", "title": "Option" } } ]
                } }
            })
        };
        assert!(outbound(&buttons(1024), &s).is_ok());
        assert_eq!(code(outbound(&buttons(1025), &s)), 131009);
    }

    #[test]
    fn unknown_media_id_is_code_100() {
        let body = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "image", "image": { "id": "999" } });
        assert_eq!(code(outbound(&body, &store())), 100);
    }

    #[test]
    fn unsupported_type_is_code_100_with_or_without_its_object() {
        let s = store();
        let bare =
            json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "poll" });
        assert_eq!(code(outbound(&bare, &s)), 100);
        let with_object = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "poll", "poll": { "name": "x" } });
        assert_eq!(code(outbound(&with_object, &s)), 100);
        // A supported type without its object is still a missing parameter.
        let no_image =
            json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "image" });
        assert_eq!(code(outbound(&no_image, &s)), 131008);
    }

    #[test]
    fn caption_not_allowed_on_audio() {
        let body = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "audio",
            "audio": { "link": "https://example.com/a.ogg", "caption": "nope" } });
        assert_eq!(code(outbound(&body, &store())), 100);
    }

    #[test]
    fn template_rendering_and_errors() {
        let s = store();
        let ok = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "template",
            "template": { "name": "order_update", "language": { "code": "pt_BR" }, "components": [
                { "type": "body", "parameters": [ { "type": "text", "text": "Ana" }, { "type": "text", "text": "#42" } ] }
            ] } });
        let out = outbound(&ok, &s).unwrap();
        assert_eq!(out.category, "utility");
        assert_eq!(
            out.content["rendered"]["body"],
            "Olá Ana, seu pedido #42 saiu para entrega."
        );

        let wrong_count = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "template",
            "template": { "name": "order_update", "language": { "code": "pt_BR" } } });
        assert_eq!(code(outbound(&wrong_count, &s)), 132000);

        let missing = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "template",
            "template": { "name": "order_update", "language": { "code": "en_US" } } });
        assert_eq!(code(outbound(&missing, &s)), 132001);
    }

    #[test]
    fn named_template_parameters() {
        let mut s = store();
        s.add_template(
            serde_json::from_value(json!({ "name": "shipping", "language": "en_US", "components": [
                { "type": "BODY", "text": "Hi {{first_name}}, order {{order_id}} has shipped. Thanks, {{first_name}}!" }
            ] }))
            .unwrap(),
        );
        let send = |parameters: Value| {
            let p = json!({ "messaging_product": "whatsapp", "to": "5511999990001", "type": "template",
                "template": { "name": "shipping", "language": { "code": "en_US" }, "components": [
                    { "type": "body", "parameters": parameters }
                ] } });
            outbound(&p, &s)
        };
        let order = json!({ "type": "text", "parameter_name": "order_id", "text": "#42" });
        let name = json!({ "type": "text", "parameter_name": "first_name", "text": "Ana" });
        let unnamed = json!({ "type": "text", "text": "Ana" });

        // Matched by name, so the order does not matter.
        let out = send(json!([order, name])).unwrap();
        assert_eq!(
            out.content["rendered"]["body"],
            "Hi Ana, order #42 has shipped. Thanks, Ana!"
        );
        assert_eq!(code(send(json!([]))), 132000);
        assert_eq!(code(send(json!([name]))), 132000);
        assert_eq!(code(send(json!([order, unnamed]))), 100);
        assert_eq!(code(send(json!([order, order]))), 100);
    }
}
