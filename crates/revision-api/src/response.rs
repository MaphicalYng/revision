//! Response values and the security header set shared by every transport.
//!
//! An [`ApiResponse`] is transport-neutral: the HTTP adapter turns it into an
//! `axum` response, the desktop adapter into a custom-protocol response. Both
//! apply [`security_headers`] so the policies cannot diverge.

use axum::http::StatusCode;
use serde::Serialize;
use serde_json::{json, Value};

/// Content-Security-Policy used by the reference implementation.
///
/// `'unsafe-inline'` is required because the page inlines its own styles and
/// scripts (including highlight.js); this is not a hardened-CSP claim.
pub const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; \
connect-src 'self'; \
img-src 'self' data:; \
object-src 'none'; \
base-uri 'none'; \
style-src 'unsafe-inline'; \
script-src 'unsafe-inline'";

/// Headers every response carries, including errors.
pub fn security_headers() -> Vec<(&'static str, &'static str)> {
    vec![
        ("x-content-type-options", "nosniff"),
        ("x-frame-options", "DENY"),
        ("referrer-policy", "no-referrer"),
        ("content-security-policy", CONTENT_SECURITY_POLICY),
        ("cache-control", "no-store"),
    ]
}

/// One response produced by `dispatch`.
pub struct ApiResponse {
    pub status: StatusCode,
    /// Route pattern (never the full path) used for the access log.
    pub route: &'static str,
    /// Content-Type plus any route-specific headers; security headers are
    /// applied by the adapter on top of these.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl ApiResponse {
    pub fn new(
        route: &'static str,
        status: StatusCode,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Self {
        let mut headers = Vec::new();
        if let Some(content_type) = content_type {
            headers.push(("content-type".to_string(), content_type.to_string()));
        }
        Self {
            status,
            route,
            headers,
            body,
        }
    }

    /// JSON body for any serialisable value.
    pub fn json(route: &'static str, status: StatusCode, value: impl Serialize) -> Self {
        // Every value here is a plain, owned DTO; serialisation cannot fail in
        // practice. A panic is preferable to silently returning `{}`.
        let body = serde_json::to_vec(&value).expect("API responses serialise");
        Self::new(route, status, Some("application/json; charset=utf-8"), body)
    }

    /// `{"error": message}` with the reference's content type.
    pub fn error(route: &'static str, status: StatusCode, message: impl Into<String>) -> Self {
        Self::json(route, status, json!({ "error": message.into() }))
    }

    /// Statically embedded HTML.
    pub fn html(route: &'static str, body: &'static str) -> Self {
        Self::new(
            route,
            StatusCode::OK,
            Some("text/html; charset=utf-8"),
            body.as_bytes().to_vec(),
        )
    }

    /// Static asset (CSS/JS/favicon) loaded from the embedded page.
    pub fn asset(route: &'static str, content_type: &str, body: Vec<u8>) -> Self {
        Self::new(route, StatusCode::OK, Some(content_type), body)
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Convenience for tests and adapters that need the parsed JSON body.
    pub fn json_body(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn security_headers_cover_the_documented_set() {
        let headers = security_headers();
        let names: Vec<&str> = headers.iter().map(|(name, _)| *name).collect();
        assert!(names.contains(&"x-content-type-options"));
        assert!(names.contains(&"x-frame-options"));
        assert!(names.contains(&"referrer-policy"));
        assert!(names.contains(&"content-security-policy"));
        assert!(names.contains(&"cache-control"));
        assert_eq!(
            headers
                .iter()
                .find(|(name, _)| *name == "cache-control")
                .map(|(_, value)| *value),
            Some("no-store")
        );
    }

    #[test]
    fn errors_serialise_to_the_single_error_field() {
        let response = ApiResponse::error("test", StatusCode::NOT_FOUND, "unknown repo: x");
        assert_eq!(response.status, StatusCode::NOT_FOUND);
        assert_eq!(response.json_body()["error"], "unknown repo: x");
        assert_eq!(response.headers[0].0, "content-type");
    }

    #[test]
    fn json_response_uses_utf8_content_type() {
        let response = ApiResponse::json("test", StatusCode::OK, json!({"ok": true}));
        assert_eq!(
            response.headers[0],
            (
                "content-type".to_string(),
                "application/json; charset=utf-8".to_string()
            )
        );
    }
}
