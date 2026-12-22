//! Shared application state: contacts, messages, media, templates, logs and settings.
//!
//! All mutable state lives behind a single `std::sync::Mutex`. Critical sections
//! are short and never span an `.await`, which keeps the model simple and fast.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, Once};
use std::time::{Duration, Instant};

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;

use crate::config::Config;
use crate::util::{self, now, now_ms};

const MAX_LOGS: usize = 500;
const MAX_WEBHOOKS: usize = 500;
const MAX_MESSAGES: usize = 5_000;

/// Cheaply cloneable handle to the simulator state.
pub type AppState = Arc<Shared>;

pub struct Shared {
    pub config: Config,
    pub http: reqwest::Client,
    events: broadcast::Sender<Event>,
    store: Mutex<Store>,
}

impl Shared {
    pub fn new(config: Config) -> AppState {
        install_crypto_provider();
        let http = reqwest::Client::builder()
            .user_agent(concat!("zapsim/", env!("CARGO_PKG_VERSION")))
            .timeout(Duration::from_secs(10))
            .build()
            .expect("failed to build HTTP client");
        let (events, _) = broadcast::channel(1024);
        let store = Store::new(&config);
        Arc::new(Self {
            config,
            http,
            events,
            store: Mutex::new(store),
        })
    }

    /// Locks the store. Never hold the guard across an `.await`.
    pub fn store(&self) -> MutexGuard<'_, Store> {
        self.store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn emit(&self, event: Event) {
        // No subscribers is fine: the UI may simply not be open.
        let _ = self.events.send(event);
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }
}

/// Installs the `ring` rustls provider once per process (reqwest is built
/// without a default provider to keep cross-compilation simple).
pub fn install_crypto_provider() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        #[allow(deprecated, reason = "Keep ring for cross-compilation")]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

/// Real-time events pushed to the UI over SSE.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum Event {
    Contact(Contact),
    Message(Message),
    Webhook(Delivery),
    ApiLog(ApiLog),
    Settings(Settings),
    Template(Template),
    Typing { wa_id: String, active: bool },
    Reset,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Contact {
    /// ID used by the Cloud API (`wa_id`), may differ from the phone number.
    pub wa_id: String,
    /// Normalized phone number (digits only).
    pub phone: String,
    pub name: String,
    /// Last time the customer messaged the business (opens the service window).
    pub last_inbound_at: Option<u64>,
    pub created_at: u64,
    #[serde(skip)]
    pub conversation: Option<(String, u64)>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Direction {
    /// Customer → business (delivered to your webhook).
    In,
    /// Business → customer (sent through the Graph API).
    Out,
}

#[derive(Debug, Clone, Serialize)]
pub struct Message {
    pub id: String,
    pub wa_id: String,
    pub direction: Direction,
    #[serde(rename = "type")]
    pub kind: String,
    /// Type-specific object, as it appears in the API (`{"body": "..."}` for text…).
    pub content: Value,
    /// ID of the message this one replies to.
    pub context: Option<String>,
    /// `accepted` → `sent` → `delivered` → `read`, or `failed` (outbound);
    /// `received` → `read` (inbound).
    pub status: String,
    pub errors: Option<Value>,
    /// Pricing category (`service`, `utility`, `marketing`, `authentication`).
    pub category: String,
    pub biz_opaque_callback_data: Option<String>,
    pub timestamp: u64,
    pub created_ms: u64,
}

impl Message {
    pub fn status_rank(status: &str) -> u8 {
        match status {
            "accepted" => 0,
            "sent" => 1,
            "delivered" => 2,
            "read" => 3,
            "failed" => 4,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Media {
    pub id: String,
    pub mime_type: String,
    pub sha256: String,
    pub filename: Option<String>,
    pub data: Bytes,
}

impl Media {
    pub fn info(&self, base_url: &str) -> Value {
        json!({
            "messaging_product": "whatsapp",
            "url": format!("{base_url}/_zapsim/media/{}", self.id),
            "mime_type": self.mime_type,
            "sha256": self.sha256,
            "file_size": self.data.len(),
            "id": self.id,
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Template {
    #[serde(default)]
    pub id: String,
    pub name: String,
    pub language: String,
    #[serde(default = "default_category")]
    pub category: String,
    #[serde(default = "default_template_status")]
    pub status: String,
    pub components: Vec<Value>,
}

fn default_category() -> String {
    "UTILITY".into()
}

fn default_template_status() -> String {
    "APPROVED".into()
}

impl Template {
    /// Component of the given type (`HEADER`, `BODY`, `FOOTER`, `BUTTONS`).
    pub fn component(&self, kind: &str) -> Option<&Value> {
        self.components.iter().find(|c| {
            c["type"]
                .as_str()
                .is_some_and(|t| t.eq_ignore_ascii_case(kind))
        })
    }

    pub fn to_graph(&self) -> Value {
        json!({
            "name": self.name,
            "components": self.components,
            "language": self.language,
            "status": self.status,
            "category": self.category,
            "id": self.id,
        })
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ApiLog {
    pub id: String,
    pub at_ms: u64,
    pub method: String,
    pub path: String,
    pub status: u16,
    pub duration_ms: u64,
    pub request: Value,
    pub response: Value,
}

#[derive(Debug, Clone, Serialize)]
pub struct Attempt {
    pub at_ms: u64,
    pub status: Option<u16>,
    pub error: Option<String>,
    pub duration_ms: u64,
    pub duplicate: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct Delivery {
    pub id: String,
    /// `message`, `status`, `template_status`, `verify`.
    pub kind: String,
    /// Short human summary for the inspector.
    pub summary: String,
    pub created_ms: u64,
    /// `pending`, `delivered`, `retrying`, `failed`, `dropped`, `no_url`.
    pub state: String,
    pub url: Option<String>,
    pub signature: String,
    pub payload: Value,
    pub attempts: Vec<Attempt>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NextError {
    pub code: u32,
    pub count: u32,
}

/// Fault injection knobs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Chaos {
    /// Extra latency before each webhook delivery, in ms.
    pub webhook_delay_ms: u64,
    /// Probability (0–1) of delivering a webhook twice.
    pub duplicate_rate: f64,
    /// Probability (0–1) of silently dropping a webhook.
    pub drop_rate: f64,
    /// Probability (0–1) that an outbound message fails with 131026.
    pub fail_rate: f64,
    /// Return this error for the next `count` Graph requests.
    pub next_error: Option<NextError>,
}

impl Chaos {
    pub fn clamp(mut self) -> Self {
        self.duplicate_rate = self.duplicate_rate.clamp(0.0, 1.0);
        self.drop_rate = self.drop_rate.clamp(0.0, 1.0);
        self.fail_rate = self.fail_rate.clamp(0.0, 1.0);
        self.webhook_delay_ms = self.webhook_delay_ms.min(60_000);
        if self.next_error.as_ref().is_some_and(|e| e.count == 0) {
            self.next_error = None;
        }
        self
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub webhook_url: Option<String>,
    pub auto_read: bool,
    pub chaos: Chaos,
}

/// Token bucket enforcing the `/messages` throughput limit.
#[derive(Debug)]
pub struct RateLimiter {
    rate: f64,
    tokens: f64,
    last: Instant,
}

impl RateLimiter {
    pub fn new(per_second: u32) -> Self {
        Self {
            rate: f64::from(per_second),
            tokens: f64::from(per_second),
            last: Instant::now(),
        }
    }

    /// Returns `true` when the request may proceed.
    pub fn try_acquire(&mut self) -> bool {
        if self.rate <= 0.0 {
            return true;
        }
        let elapsed = self.last.elapsed().as_secs_f64();
        self.last = Instant::now();
        self.tokens = (self.tokens + elapsed * self.rate).min(self.rate);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

pub struct Store {
    pub settings: Settings,
    pub contacts: HashMap<String, Contact>,
    pub messages: VecDeque<Message>,
    pub media: HashMap<String, Media>,
    pub templates: Vec<Template>,
    pub logs: VecDeque<ApiLog>,
    pub webhooks: VecDeque<Delivery>,
    pub limiter: RateLimiter,
    /// What a reset goes back to: the defaults plus the ones loaded at startup.
    startup_templates: Vec<Template>,
    window_secs: u64,
    br_legacy: bool,
}

impl Store {
    pub fn new(config: &Config) -> Self {
        let templates = default_templates();
        Self {
            settings: Settings {
                webhook_url: config.webhook_url.clone().filter(|u| !u.trim().is_empty()),
                auto_read: config.auto_read,
                chaos: Chaos::default(),
            },
            contacts: HashMap::new(),
            messages: VecDeque::new(),
            media: HashMap::new(),
            startup_templates: templates.clone(),
            templates,
            logs: VecDeque::new(),
            webhooks: VecDeque::new(),
            limiter: RateLimiter::new(config.rate_limit),
            window_secs: config.window_hours * 3600,
            br_legacy: config.br_legacy_wa_id,
        }
    }

    /// Clears conversations, logs and media; restores the templates of the startup.
    pub fn reset(&mut self) {
        self.contacts.clear();
        self.messages.clear();
        self.media.clear();
        self.logs.clear();
        self.webhooks.clear();
        self.templates = self.startup_templates.clone();
        self.settings.chaos = Chaos::default();
    }

    /// Finds a contact by phone number or `wa_id`, creating it if needed.
    /// Returns the contact and whether it was created.
    pub fn upsert_contact(&mut self, phone: &str, name: Option<&str>) -> (Contact, bool) {
        let wa_id = util::wa_id_for(phone, self.br_legacy);
        if let Some(c) = self.contacts.get_mut(&wa_id) {
            if let Some(n) = name.filter(|n| !n.trim().is_empty()) {
                c.name = n.trim().to_string();
            }
            return (c.clone(), false);
        }
        let contact = Contact {
            wa_id: wa_id.clone(),
            phone: phone.to_string(),
            name: name
                .filter(|n| !n.trim().is_empty())
                .map(|n| n.trim().to_string())
                .unwrap_or_else(|| format!("+{phone}")),
            last_inbound_at: None,
            created_at: now(),
            conversation: None,
        };
        self.contacts.insert(wa_id, contact.clone());
        (contact, true)
    }

    pub fn window_open(&self, contact: &Contact) -> bool {
        contact
            .last_inbound_at
            .is_some_and(|t| now().saturating_sub(t) < self.window_secs)
    }

    /// Conversation ID for status webhooks, valid for 24h per contact.
    pub fn conversation_for(&mut self, wa_id: &str) -> Option<(String, u64)> {
        let contact = self.contacts.get_mut(wa_id)?;
        let t = now();
        match &contact.conversation {
            Some((_, expires)) if *expires > t => {}
            _ => {
                contact.conversation = Some((
                    util::sha256_hex(util::short_id().as_bytes())[..32].to_string(),
                    t + 86_400,
                ))
            }
        }
        contact.conversation.clone()
    }

    pub fn push_message(&mut self, message: Message) {
        if self.messages.len() >= MAX_MESSAGES {
            self.messages.pop_front();
        }
        self.messages.push_back(message);
    }

    pub fn message_mut(&mut self, id: &str) -> Option<&mut Message> {
        self.messages.iter_mut().rev().find(|m| m.id == id)
    }

    pub fn push_log(&mut self, log: ApiLog) {
        if self.logs.len() >= MAX_LOGS {
            self.logs.pop_front();
        }
        self.logs.push_back(log);
    }

    pub fn push_webhook(&mut self, delivery: Delivery) {
        if self.webhooks.len() >= MAX_WEBHOOKS {
            self.webhooks.pop_front();
        }
        self.webhooks.push_back(delivery);
    }

    pub fn webhook_mut(&mut self, id: &str) -> Option<&mut Delivery> {
        self.webhooks.iter_mut().rev().find(|d| d.id == id)
    }

    /// Consumes one armed chaos error, if any.
    pub fn take_next_error(&mut self) -> Option<u32> {
        let next = self.settings.chaos.next_error.as_mut()?;
        let code = next.code;
        next.count = next.count.saturating_sub(1);
        if next.count == 0 {
            self.settings.chaos.next_error = None;
        }
        Some(code)
    }

    pub fn find_template(&self, name: &str, language: &str) -> Option<&Template> {
        self.templates
            .iter()
            .find(|t| t.name == name && t.language == language)
    }

    pub fn add_template(&mut self, mut template: Template) -> Template {
        if template.id.is_empty() {
            template.id = util::numeric_id();
        }
        self.templates
            .retain(|t| !(t.name == template.name && t.language == template.language));
        self.templates.push(template.clone());
        template
    }

    /// Adds the templates given at startup, which a reset keeps.
    pub fn load_templates(&mut self, templates: Vec<Template>) {
        for template in templates {
            self.add_template(template);
        }
        self.startup_templates = self.templates.clone();
    }

    /// Full snapshot for the UI.
    pub fn snapshot(&self) -> Value {
        let mut contacts: Vec<&Contact> = self.contacts.values().collect();
        contacts.sort_by_key(|c| std::cmp::Reverse(c.created_at));
        let media: Vec<Value> = self
            .media
            .values()
            .map(|m| json!({ "id": m.id, "mime_type": m.mime_type, "file_size": m.data.len(), "filename": m.filename }))
            .collect();
        json!({
            "settings": self.settings,
            "contacts": contacts,
            "messages": self.messages,
            "templates": self.templates,
            "logs": self.logs,
            "webhooks": self.webhooks,
            "media": media,
            "window_secs": self.window_secs,
            "now": now(),
            "now_ms": now_ms(),
        })
    }
}

/// Templates available out of the box (always `APPROVED`).
pub fn default_templates() -> Vec<Template> {
    let raw = json!([
        {
            "id": "900000000000001",
            "name": "hello_world",
            "language": "en_US",
            "category": "UTILITY",
            "status": "APPROVED",
            "components": [
                { "type": "HEADER", "format": "TEXT", "text": "Hello from zapsim" },
                { "type": "BODY", "text": "Welcome! This message was sent through your local Cloud API simulator." },
                { "type": "FOOTER", "text": "Sent with zapsim" }
            ]
        },
        {
            "id": "900000000000002",
            "name": "order_update",
            "language": "pt_BR",
            "category": "UTILITY",
            "status": "APPROVED",
            "components": [
                { "type": "BODY", "text": "Olá {{1}}, seu pedido {{2}} saiu para entrega." },
                { "type": "FOOTER", "text": "Responda para falar com a loja" },
                { "type": "BUTTONS", "buttons": [
                    { "type": "QUICK_REPLY", "text": "Acompanhar" },
                    { "type": "QUICK_REPLY", "text": "Falar com atendente" }
                ] }
            ]
        },
        {
            "id": "900000000000003",
            "name": "otp_code",
            "language": "en_US",
            "category": "AUTHENTICATION",
            "status": "APPROVED",
            "components": [
                { "type": "BODY", "text": "{{1}} is your verification code. For your security, do not share it." },
                { "type": "BUTTONS", "buttons": [
                    { "type": "URL", "text": "Copy code", "url": "https://example.com/otp/{{1}}" }
                ] }
            ]
        }
    ]);
    serde_json::from_value(raw).expect("default templates are valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_limiter_allows_burst_then_blocks() {
        let mut rl = RateLimiter::new(3);
        assert!(rl.try_acquire());
        assert!(rl.try_acquire());
        assert!(rl.try_acquire());
        assert!(!rl.try_acquire());
        assert!(RateLimiter::new(0).try_acquire());
    }

    #[test]
    fn window_opens_on_inbound_and_expires() {
        let mut store = Store::new(&Config::for_tests());
        let (mut c, created) = store.upsert_contact("5511999990001", Some("Ana"));
        assert!(created);
        assert!(!store.window_open(&c));
        c.last_inbound_at = Some(now());
        assert!(store.window_open(&c));
        c.last_inbound_at = Some(now() - 25 * 3600);
        assert!(!store.window_open(&c));
    }

    #[test]
    fn next_error_is_consumed() {
        let mut store = Store::new(&Config::for_tests());
        store.settings.chaos.next_error = Some(NextError {
            code: 131000,
            count: 2,
        });
        assert_eq!(store.take_next_error(), Some(131000));
        assert_eq!(store.take_next_error(), Some(131000));
        assert_eq!(store.take_next_error(), None);
    }

    #[test]
    fn default_templates_parse() {
        let t = default_templates();
        assert_eq!(t.len(), 3);
        assert!(t[1].component("body").is_some());
    }
}
