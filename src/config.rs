use std::net::SocketAddr;
use std::path::PathBuf;

use clap::Parser;

/// Local simulator for the WhatsApp Business Cloud API.
///
/// Point your app's Graph API base URL at zapsim, set its webhook URL here,
/// and chat with your bot from the browser UI.
#[derive(Parser, Debug, Clone)]
#[command(name = "zapsim", version, about, long_about = None)]
pub struct Config {
    /// Address the simulator listens on.
    #[arg(long, env = "ZAPSIM_ADDR", default_value = "127.0.0.1:4004")]
    pub addr: SocketAddr,

    /// Your app's webhook endpoint, where zapsim delivers events.
    /// Can also be changed at runtime from the UI.
    #[arg(long, short = 'w', env = "ZAPSIM_WEBHOOK_URL")]
    pub webhook_url: Option<String>,

    /// App secret used to sign webhooks (`X-Hub-Signature-256`).
    #[arg(long, env = "ZAPSIM_APP_SECRET", default_value = "zapsim-app-secret")]
    pub app_secret: String,

    /// Verify token sent in the webhook subscription handshake.
    #[arg(
        long,
        env = "ZAPSIM_VERIFY_TOKEN",
        default_value = "zapsim-verify-token"
    )]
    pub verify_token: String,

    /// Access token required as `Authorization: Bearer <token>`.
    /// When unset, any non-empty bearer token is accepted.
    #[arg(long, env = "ZAPSIM_ACCESS_TOKEN")]
    pub access_token: Option<String>,

    /// Business phone number ID used in API paths and webhooks.
    #[arg(
        long,
        env = "ZAPSIM_PHONE_NUMBER_ID",
        default_value = "100000000000001"
    )]
    pub phone_number_id: String,

    /// WhatsApp Business Account ID.
    #[arg(long, env = "ZAPSIM_WABA_ID", default_value = "200000000000001")]
    pub waba_id: String,

    /// Display phone number of the simulated business.
    #[arg(long, env = "ZAPSIM_DISPLAY_PHONE", default_value = "+55 11 4004-0000")]
    pub display_phone_number: String,

    /// Verified business name shown in the UI and phone number endpoint.
    #[arg(long, env = "ZAPSIM_BUSINESS_NAME", default_value = "Acme Store")]
    pub business_name: String,

    /// Throughput limit for `/messages`, in messages per second (0 disables it).
    #[arg(long, env = "ZAPSIM_RATE_LIMIT", default_value_t = 80)]
    pub rate_limit: u32,

    /// Delay between delivery status transitions (accepted → sent → delivered), in ms.
    #[arg(long, env = "ZAPSIM_STATUS_DELAY_MS", default_value_t = 700)]
    pub status_delay_ms: u64,

    /// Mark business messages as read automatically instead of when the chat is opened.
    #[arg(long, env = "ZAPSIM_AUTO_READ")]
    pub auto_read: bool,

    /// Length of the customer service window in hours.
    #[arg(long, env = "ZAPSIM_WINDOW_HOURS", default_value_t = 24)]
    pub window_hours: u64,

    /// Simulate Brazilian legacy WhatsApp IDs: mobile numbers lose the 9th digit in `wa_id`.
    #[arg(long, env = "ZAPSIM_BR_LEGACY_WA_ID")]
    pub br_legacy_wa_id: bool,

    /// Run the webhook verification handshake (GET with hub.challenge) on startup.
    #[arg(long, env = "ZAPSIM_VERIFY_ON_START")]
    pub verify_on_start: bool,

    /// Maximum delivery attempts per webhook event.
    #[arg(long, env = "ZAPSIM_WEBHOOK_MAX_ATTEMPTS", default_value_t = 5)]
    pub webhook_max_attempts: u32,

    /// Base delay of the exponential webhook retry backoff, in ms.
    #[arg(long, env = "ZAPSIM_RETRY_BASE_MS", default_value_t = 1000)]
    pub retry_base_ms: u64,

    /// JSON file with extra message templates to preload.
    #[arg(long, env = "ZAPSIM_TEMPLATES")]
    pub templates: Option<PathBuf>,

    /// Public base URL used to build media download URLs (defaults to http://<addr>).
    #[arg(long, env = "ZAPSIM_PUBLIC_URL")]
    pub public_url: Option<String>,
}

impl Config {
    /// Base URL clients should use to reach this simulator.
    pub fn base_url(&self) -> String {
        self.public_url
            .clone()
            .unwrap_or_else(|| format!("http://{}", self.addr))
            .trim_end_matches('/')
            .to_string()
    }

    /// Display phone number as digits only, as it appears in webhook metadata.
    pub fn display_phone_digits(&self) -> String {
        self.display_phone_number
            .chars()
            .filter(char::is_ascii_digit)
            .collect()
    }

    /// Configuration with test-friendly defaults (fast statuses, no rate limit).
    pub fn for_tests() -> Self {
        Self::parse_from([
            "zapsim",
            "--status-delay-ms",
            "5",
            "--retry-base-ms",
            "10",
            "--rate-limit",
            "0",
        ])
    }
}
