//! # zapsim
//!
//! A local simulator for the WhatsApp Business Cloud API. Point your bot's
//! Graph API base URL at zapsim and its webhook at your app: zapsim answers
//! like the real API, sends signed webhooks (messages and statuses) and gives
//! you a chat UI to play the customer.
//!
//! The binary is the main entry point; the library is exposed so the server
//! can be embedded in integration tests:
//!
//! ```no_run
//! # async fn run() -> std::io::Result<()> {
//! let config = zapsim::Config::for_tests();
//! zapsim::serve(config).await
//! # }
//! ```

pub mod config;
pub mod control;
pub mod error;
pub mod graph;
pub mod store;
pub mod ui;
pub mod util;
pub mod validate;
pub mod webhook;

use std::path::Path;

use axum::Router;
use serde_json::Value;
use tokio::net::TcpListener;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;

pub use config::Config;
pub use store::{AppState, Shared};

use store::Template;

/// Builds the full router (Graph API + control API + UI).
pub fn router(state: AppState) -> Router {
    Router::new()
        .merge(ui::router())
        .merge(control::router())
        .merge(graph::router(state.clone()))
        .layer(CorsLayer::permissive())
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Reads templates from a JSON file: an array, or `{"data": [...]}` as
/// returned by `GET /{waba-id}/message_templates`.
pub fn load_templates(path: &Path) -> Result<Vec<Template>, String> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let value: Value = serde_json::from_str(&raw)
        .map_err(|e| format!("{} is not valid JSON: {e}", path.display()))?;
    let items = match value {
        Value::Array(items) => items,
        Value::Object(mut obj) => match obj.remove("data") {
            Some(Value::Array(items)) => items,
            _ => {
                return Err(format!(
                    "{}: expected an array or {{\"data\": [...]}}",
                    path.display()
                ));
            }
        },
        _ => {
            return Err(format!(
                "{}: expected an array or {{\"data\": [...]}}",
                path.display()
            ));
        }
    };
    items
        .into_iter()
        .enumerate()
        .map(|(i, item)| {
            serde_json::from_value::<Template>(item)
                .map_err(|e| format!("{}: template #{i}: {e}", path.display()))
        })
        .collect()
}

/// Binds the listener and builds the state. `config.addr` is updated with the
/// actual bound address, so port `0` picks a free port.
pub async fn bind(mut config: Config) -> std::io::Result<(TcpListener, AppState)> {
    let listener = TcpListener::bind(config.addr).await?;
    config.addr = listener.local_addr()?;
    let templates = match &config.templates {
        Some(path) => load_templates(path).map_err(std::io::Error::other)?,
        None => Vec::new(),
    };
    let state = Shared::new(config);
    {
        let mut store = state.store();
        for t in templates {
            store.add_template(t);
        }
    }
    Ok((listener, state))
}

/// Serves an already-bound listener until `shutdown` resolves.
pub async fn run(
    listener: TcpListener,
    state: AppState,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    axum::serve(listener, router(state))
        .with_graceful_shutdown(shutdown)
        .await
}

/// Runs the simulator until Ctrl-C.
pub async fn serve(config: Config) -> std::io::Result<()> {
    let (listener, state) = bind(config).await?;
    let c = &state.config;
    let base = c.base_url();
    tracing::info!(
        "zapsim {} listening on http://{}",
        env!("CARGO_PKG_VERSION"),
        c.addr
    );
    tracing::info!("  UI           {base}/");
    tracing::info!("  Graph API    {base}/v23.0/{}/messages", c.phone_number_id);
    let webhook_url = state.store().settings.webhook_url.clone();
    match webhook_url {
        Some(url) => tracing::info!("  Webhook      {url}"),
        None => tracing::warn!("  Webhook      not set (use --webhook-url or the UI)"),
    }
    if c.verify_on_start {
        let state = state.clone();
        tokio::spawn(async move {
            match webhook::verify(&state).await {
                Ok(msg) => tracing::info!("{msg}"),
                Err(msg) => tracing::warn!("webhook verification failed: {msg}"),
            }
        });
    }
    run(listener, state, async {
        let _ = tokio::signal::ctrl_c().await;
        tracing::info!("shutting down");
    })
    .await
}
