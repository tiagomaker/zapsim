//! Small helpers: identifiers, clocks, signatures and phone number handling.

use std::time::{SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};

/// Current Unix time in seconds.
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// Current Unix time in milliseconds (used for UI ordering and logs).
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

/// A message ID shaped like the ones the Cloud API returns (`wamid.…`).
pub fn wamid() -> String {
    let bytes: Vec<u8> = (0..30).map(|_| fastrand::u8(..)).collect();
    format!("wamid.{}", URL_SAFE_NO_PAD.encode(bytes))
}

/// A numeric Graph object ID (media, templates, conversations).
pub fn numeric_id() -> String {
    let mut id = String::with_capacity(16);
    id.push(char::from(b'1' + fastrand::u8(0..9)));
    for _ in 0..15 {
        id.push(char::from(b'0' + fastrand::u8(0..10)));
    }
    id
}

/// Short opaque ID for internal records (logs, deliveries).
pub fn short_id() -> String {
    std::iter::repeat_with(fastrand::alphanumeric)
        .take(12)
        .collect()
}

/// Value for the `fbtrace_id` field of Graph errors.
pub fn trace_id() -> String {
    std::iter::repeat_with(fastrand::alphanumeric)
        .take(11)
        .collect()
}

/// `X-Hub-Signature-256` header value: `sha256=<hex HMAC-SHA256(secret, body)>`.
pub fn sign(secret: &str, body: &[u8]) -> String {
    let mut mac =
        Hmac::<Sha256>::new_from_slice(secret.as_bytes()).expect("HMAC accepts keys of any size");
    mac.update(body);
    format!("sha256={}", hex::encode(mac.finalize().into_bytes()))
}

/// Hex-encoded SHA-256 digest (media metadata).
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Normalizes a recipient (`+55 (11) 99999-0000` → `5511999990000`).
/// Returns `None` when the result is not a plausible E.164 number.
pub fn normalize_phone(input: &str) -> Option<String> {
    let digits: String = input.chars().filter(char::is_ascii_digit).collect();
    let allowed = input
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '+' | ' ' | '-' | '(' | ')' | '.'));
    (allowed && (8..=15).contains(&digits.len())).then_some(digits)
}

/// Computes the `wa_id` the Cloud API reports for a normalized phone number.
///
/// With `br_legacy` enabled, Brazilian mobile numbers (`55` + 2-digit area code +
/// `9` + 8 digits) drop the leading 9, mirroring accounts created before the
/// ninth digit was introduced — a classic source of bugs in Brazilian integrations.
pub fn wa_id_for(phone: &str, br_legacy: bool) -> String {
    if br_legacy && phone.len() == 13 && phone.starts_with("55") && phone.as_bytes()[4] == b'9' {
        format!("{}{}", &phone[..4], &phone[5..])
    } else {
        phone.to_string()
    }
}

/// Counts the distinct numbered placeholders (`{{1}}`, `{{2}}`…) in template text.
pub fn count_placeholders(text: &str) -> usize {
    let mut max = 0;
    let mut rest = text;
    while let Some(start) = rest.find("{{") {
        rest = &rest[start + 2..];
        if let Some(end) = rest.find("}}") {
            if let Ok(n) = rest[..end].trim().parse::<usize>() {
                max = max.max(n);
            }
            rest = &rest[end + 2..];
        } else {
            break;
        }
    }
    max
}

/// Lists the distinct named placeholders (`{{first_name}}`) in template text, in order of appearance.
pub fn named_placeholders(text: &str) -> Vec<&str> {
    let mut names = Vec::new();
    for part in text.split("{{").skip(1) {
        let Some((name, _)) = part.split_once("}}") else {
            continue;
        };
        let valid = name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
            && name.contains(|c: char| !c.is_ascii_digit());
        if valid && !names.contains(&name) {
            names.push(name);
        }
    }
    names
}

/// Replaces each `{{name}}` placeholder with its value (the name is `1`, `2`… when positional).
pub fn fill_placeholders(text: &str, values: &[(String, String)]) -> String {
    let mut out = text.to_string();
    for (name, value) in values {
        out = out.replace(&format!("{{{{{name}}}}}"), value);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_matches_known_vector() {
        // echo -n '{"a":1}' | openssl dgst -sha256 -hmac secret
        assert_eq!(
            sign("secret", br#"{"a":1}"#),
            "sha256=aa9e2e3575f5d7098b6caccd790888c36d5fdb63342a73bada2d6a51747a8494"
        );
        assert!(sign("k", b"").starts_with("sha256="));
        assert_eq!(sign("k", b"").len(), 7 + 64);
    }

    #[test]
    fn normalizes_phone_numbers() {
        assert_eq!(
            normalize_phone("+55 (11) 99999-0000").as_deref(),
            Some("5511999990000")
        );
        assert_eq!(
            normalize_phone("15551234567").as_deref(),
            Some("15551234567")
        );
        assert_eq!(normalize_phone("123"), None);
        assert_eq!(normalize_phone("55abc11999990000"), None);
    }

    #[test]
    fn brazilian_legacy_wa_id_drops_ninth_digit() {
        assert_eq!(wa_id_for("5511999990000", true), "551199990000");
        assert_eq!(wa_id_for("5511999990000", false), "5511999990000");
        // Landlines and other countries are untouched.
        assert_eq!(wa_id_for("551140040000", true), "551140040000");
        assert_eq!(wa_id_for("15551234567", true), "15551234567");
    }

    #[test]
    fn template_placeholders() {
        assert_eq!(count_placeholders("Hi {{1}}, order {{2}} ships {{2}}"), 2);
        assert_eq!(count_placeholders("No params"), 0);
        assert_eq!(
            fill_placeholders(
                "Hi {{1}} / {{2}}",
                &[("1".into(), "Ana".into()), ("2".into(), "42".into())]
            ),
            "Hi Ana / 42"
        );
        assert_eq!(
            named_placeholders("Hi {{first_name}}, {{order_2}} {{first_name}} {{1}} {{}} {{x"),
            ["first_name", "order_2"]
        );
    }

    #[test]
    fn ids_have_expected_shapes() {
        assert!(wamid().starts_with("wamid."));
        let id = numeric_id();
        assert_eq!(id.len(), 16);
        assert!(id.chars().all(|c| c.is_ascii_digit()));
    }
}
