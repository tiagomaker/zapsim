//! Graph API error responses.
//!
//! Every error zapsim returns from a Graph route uses the same envelope as the
//! real Cloud API, so client code that inspects `error.code` keeps working.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::util::trace_id;

/// Link included in asynchronous (webhook) error objects.
pub const ERROR_DOCS: &str =
    "https://developers.facebook.com/docs/whatsapp/cloud-api/support/error-codes/";

/// A synchronous error returned by a Graph route.
#[derive(Debug, Clone)]
pub struct GraphError {
    pub status: StatusCode,
    pub code: u32,
    pub subcode: Option<u32>,
    pub kind: &'static str,
    pub message: String,
    pub details: Option<String>,
}

impl GraphError {
    fn new(status: StatusCode, code: u32, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            subcode: None,
            kind: "OAuthException",
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: impl Into<String>) -> Self {
        self.details = Some(details.into());
        self
    }

    /// 190 — missing or invalid access token.
    pub fn invalid_token() -> Self {
        Self::new(
            StatusCode::UNAUTHORIZED,
            190,
            "Invalid OAuth access token - Cannot parse access token",
        )
    }

    /// 100 — generic invalid parameter.
    pub fn invalid_parameter(details: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, 100, "(#100) Invalid parameter").with_details(details)
    }

    /// 100 / subcode 33 — the object in the path does not exist.
    pub fn unknown_object(id: &str) -> Self {
        let mut e = Self::new(
            StatusCode::BAD_REQUEST,
            100,
            format!(
                "Unsupported request - method type: get. Object with ID '{id}' does not exist, \
                 cannot be loaded due to missing permissions, or does not support this operation."
            ),
        );
        e.subcode = Some(33);
        e.kind = "GraphMethodException";
        e
    }

    /// 2500 — the path does not match any Graph endpoint.
    pub fn unknown_path(path: &str) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            2500,
            format!("Unknown path components: {path}"),
        )
    }

    /// 131008 — a required parameter is missing.
    pub fn missing(param: &str) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            131008,
            "(#131008) Required parameter is missing",
        )
        .with_details(format!("The parameter {param} is required."))
    }

    /// 131009 — a parameter has an invalid value.
    pub fn invalid_value(details: impl Into<String>) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            131009,
            "(#131009) Parameter value is not valid",
        )
        .with_details(details)
    }

    /// 132001 — template name/language pair does not exist.
    pub fn template_not_found(name: &str, language: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            132001,
            "(#132001) Template name does not exist in the translation",
        )
        .with_details(format!(
            "template name ({name}) does not exist in {language}"
        ))
    }

    /// 132000 — template parameter count mismatch.
    pub fn template_params(component: &str, got: usize, expected: usize) -> Self {
        Self::new(
            StatusCode::BAD_REQUEST,
            132000,
            "(#132000) Number of parameters does not match the expected number of params",
        )
        .with_details(format!(
            "{component}: number of localizable_params ({got}) does not match the expected number of params ({expected})"
        ))
    }

    /// 130429 — throughput limit reached.
    pub fn rate_limited() -> Self {
        Self::new(
            StatusCode::TOO_MANY_REQUESTS,
            130429,
            "(#130429) Rate limit hit",
        )
        .with_details("Cloud API message throughput has been reached.")
    }

    /// Builds the error for an arbitrary code, used by chaos `next_error`.
    pub fn from_code(code: u32) -> Self {
        match code {
            190 => Self::invalid_token(),
            100 => Self::invalid_parameter("Simulated by zapsim chaos settings."),
            130429 => Self::rate_limited(),
            131008 => Self::missing("(simulated)"),
            131009 => Self::invalid_value("Simulated by zapsim chaos settings."),
            132000 => Self::template_params("body", 0, 1),
            132001 => Self::template_not_found("(simulated)", "en_US"),
            131000 | 1 | 2 => Self::new(StatusCode::INTERNAL_SERVER_ERROR, code, format!("(#{code}) Something went wrong"))
                .with_details("Simulated by zapsim chaos settings."),
            131016 => Self::new(StatusCode::SERVICE_UNAVAILABLE, code, "(#131016) Service unavailable")
                .with_details("Simulated by zapsim chaos settings."),
            131056 => Self::new(
                StatusCode::BAD_REQUEST,
                code,
                "(#131056) (Business Account, Consumer Account) pair rate limit hit",
            )
            .with_details("Too many messages sent from this phone number to the same phone number in a short period."),
            133010 => Self::new(StatusCode::BAD_REQUEST, code, "(#133010) Account not registered")
                .with_details("The phone number is not registered on the WhatsApp Business Platform."),
            _ => Self::new(StatusCode::BAD_REQUEST, code, format!("(#{code}) Simulated error"))
                .with_details("Simulated by zapsim chaos settings."),
        }
    }

    pub fn to_json(&self) -> Value {
        let mut error = json!({
            "message": self.message,
            "type": self.kind,
            "code": self.code,
            "fbtrace_id": trace_id(),
        });
        if let Some(sub) = self.subcode {
            error["error_subcode"] = json!(sub);
        }
        if let Some(details) = &self.details {
            error["error_data"] = json!({ "messaging_product": "whatsapp", "details": details });
        }
        json!({ "error": error })
    }
}

impl IntoResponse for GraphError {
    fn into_response(self) -> Response {
        (self.status, Json(self.to_json())).into_response()
    }
}

/// An asynchronous failure, delivered in a `failed` status webhook.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryFailure {
    /// 131047 — outside the customer service window.
    WindowClosed,
    /// 131026 — message undeliverable (chaos `fail_rate`).
    Undeliverable,
}

impl DeliveryFailure {
    pub fn to_json(self) -> Value {
        let (code, title, details) = match self {
            Self::WindowClosed => (
                131047,
                "Re-engagement message",
                "Message failed to send because more than 24 hours have passed since the customer last replied to this number.",
            ),
            Self::Undeliverable => (
                131026,
                "Message undeliverable",
                "Unable to deliver message. The recipient may not be on WhatsApp or may be using an old app version.",
            ),
        };
        json!({
            "code": code,
            "title": title,
            "message": title,
            "error_data": { "details": details },
            "href": ERROR_DOCS,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_matches_cloud_api_shape() {
        let v = GraphError::missing("text['body']").to_json();
        assert_eq!(v["error"]["code"], 131008);
        assert_eq!(v["error"]["type"], "OAuthException");
        assert_eq!(v["error"]["error_data"]["messaging_product"], "whatsapp");
        assert!(v["error"]["fbtrace_id"].as_str().unwrap().len() == 11);
    }

    #[test]
    fn unknown_object_has_subcode_33() {
        let v = GraphError::unknown_object("123").to_json();
        assert_eq!(v["error"]["code"], 100);
        assert_eq!(v["error"]["error_subcode"], 33);
    }

    #[test]
    fn statuses() {
        assert_eq!(GraphError::invalid_token().status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            GraphError::rate_limited().status,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(
            GraphError::template_not_found("x", "en_US").status,
            StatusCode::NOT_FOUND
        );
        assert_eq!(GraphError::from_code(999_999).code, 999_999);
    }
}
