//! Transport-neutral request types and secret handling.
//!
//! The HTTP adapter fills these from a real request; the desktop custom
//! protocol adapter fills the same fields from its in-process request. Nothing
//! in here knows about sockets, ports or Tauri.

use std::fmt;

use axum::http::{header, HeaderMap, Method, Uri};
use base64::Engine as _;
use bytes::Bytes;
use rand::RngCore;
use subtle::ConstantTimeEq;

/// A bearer token whose `Debug` output can never leak the secret.
///
/// The value is 18 random bytes encoded as base64url without padding, matching
/// the Node reference (`randomBytes(18).toString("base64url")`).
#[derive(Clone)]
pub struct SecretToken(String);

impl SecretToken {
    /// Fresh per-session token.
    pub fn generate() -> Self {
        let mut raw = [0u8; 18];
        rand::thread_rng().fill_bytes(&mut raw);
        Self(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(raw))
    }

    /// Wrap a token supplied by the user (`--token`).
    pub fn from_string(value: impl Into<String>) -> Self {
        Self(value.into())
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Constant-time comparison with a length pre-check, like the reference.
    pub fn verify(&self, presented: &str) -> bool {
        let expected = self.0.as_bytes();
        let actual = presented.as_bytes();
        if expected.len() != actual.len() {
            return false;
        }
        expected.ct_eq(actual).into()
    }
}

impl fmt::Debug for SecretToken {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("SecretToken(<redacted>)")
    }
}

/// One API request in transport-neutral form.
///
/// `path` is the raw pathname (percent-encoded, exactly what the client sent),
/// `query` holds already-decoded `name=value` pairs in wire order. Routers
/// that need to inspect an identifier decode it explicitly so invalid escapes
/// are reported instead of silently repaired.
pub struct ApiRequest {
    pub method: Method,
    pub path: String,
    pub query: Vec<(String, String)>,
    pub headers: HeaderMap,
    pub body: Bytes,
}

impl ApiRequest {
    pub fn new(method: Method, path: impl Into<String>) -> Self {
        Self {
            method,
            path: path.into(),
            query: Vec::new(),
            headers: HeaderMap::new(),
            body: Bytes::new(),
        }
    }

    /// First value for a query parameter, matching `URLSearchParams#get`.
    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }

    /// Bearer value when the header uses that scheme, otherwise `None`.
    ///
    /// The reference only accepts `Authorization: Bearer <token>`; any other
    /// scheme falls through to the `?token=` parameter.
    pub fn bearer(&self) -> Option<&str> {
        self.header(header::AUTHORIZATION.as_str())
            .and_then(|value| value.strip_prefix("Bearer "))
    }
}

/// Everything `dispatch` needs besides the request and the service.
pub struct ApiContext {
    /// Desktop session generation; carried through for tracing and for the
    /// desktop adapter's own staleness checks.
    pub session_id: u64,
    /// `None` disables authentication (loopback-only setups, `--no-auth`).
    pub token: Option<SecretToken>,
    /// Allow endpoints that act on the host (open macOS Settings).
    pub desktop_actions: bool,
    /// How a browser `Origin` header is judged. This is a policy, not a flag:
    /// the custom-protocol adapter has to state that its transport validated
    /// the origin, and an HTTP listener can only accept origins it can name
    /// before the request arrives.
    pub origin: OriginPolicy,
}

impl ApiContext {
    /// Web-server context with authentication and a concrete origin policy.
    pub fn web(token: Option<SecretToken>, origin: OriginPolicy) -> Self {
        Self {
            session_id: 0,
            token,
            desktop_actions: false,
            origin,
        }
    }
}

/// Browser-origin policy for one transport.
///
/// A request's `Host` header is never used to certify an `Origin`: DNS
/// rebinding (or a plain cross-port page) can set both headers to the same
/// attacker-controlled value, so `Origin == Host` proves nothing. HTTP must
/// therefore compare against the origins this process actually listens on.
pub enum OriginPolicy {
    /// Real HTTP listener: accept only the origins that listener is reachable
    /// under. `Origin: null` is rejected, because sandboxed iframes and `data:`
    /// documents can produce it while remaining cross-site.
    Http(HttpOrigins),
    /// In-process custom-protocol transport (desktop). The adapter validates
    /// scheme and window itself and strips browser headers; it must pass this
    /// variant explicitly, so no transport silently loses the guard.
    TransportChecked,
}

impl OriginPolicy {
    /// `true` when the request may proceed.
    pub fn permits(&self, request: &ApiRequest) -> bool {
        match self {
            OriginPolicy::TransportChecked => true,
            OriginPolicy::Http(origins) => match request.header("origin") {
                // No `Origin` at all: a same-origin navigation, a `curl` call or
                // a non-browser client. Browsers always send it for writes.
                None => true,
                Some(origin) => origins.admits(origin),
            },
        }
    }
}

/// Origins an HTTP listener accepts as same-origin.
///
/// Built once, from the address the listener really bound, before any request
/// is served. Two shapes exist:
///
/// - a named address / loopback: the exact `scheme://authority` set, including
///   the port the OS assigned;
/// - a wildcard bind (`0.0.0.0`, `::`): the loopback aliases plus any
///   IP-literal origin on the real port. IP literals cannot be rebound to a
///   different host, so this admits LAN access without admitting a domain.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpOrigins {
    allowed: Vec<String>,
    wildcard_port: Option<u16>,
}

impl HttpOrigins {
    /// Every loopback spelling, at the port that was actually bound.
    pub fn loopback(port: u16) -> Self {
        Self {
            allowed: ["127.0.0.1", "localhost", "::1"]
                .into_iter()
                .map(|host| authority(host, port))
                .collect(),
            wildcard_port: None,
        }
    }

    /// Wildcard bind: loopback plus any IP-literal origin on `port`.
    pub fn wildcard(port: u16) -> Self {
        let mut origins = Self::loopback(port);
        origins.wildcard_port = Some(port);
        origins
    }

    /// One explicit address (the bound IP literal or host name).
    pub fn address(host: &str, port: u16) -> Self {
        Self {
            allowed: vec![authority(unbracket(host), port)],
            wildcard_port: None,
        }
    }

    /// Policy for the address `serve()` actually bound.
    pub fn for_bind(host: &str, port: u16) -> Self {
        match unbracket(host) {
            "127.0.0.1" | "::1" | "localhost" => Self::loopback(port),
            "0.0.0.0" | "::" => Self::wildcard(port),
            other => Self::address(other, port),
        }
    }

    /// Whether a raw `Origin` header value names this listener.
    pub fn admits(&self, origin: &str) -> bool {
        let Some(origin) = normalize_origin(origin) else {
            return false;
        };
        if self
            .allowed
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&origin.authority))
        {
            return true;
        }
        // A wildcard bind is reachable under host IPs we cannot enumerate, but
        // only IP literals qualify: a domain name here is exactly the DNS
        // rebinding shape and is refused.
        self.wildcard_port == Some(origin.port) && origin.host.parse::<std::net::IpAddr>().is_ok()
    }
}

struct NormalizedOrigin {
    host: String,
    port: u16,
    /// `host:port` with IPv6 brackets and an explicit port.
    authority: String,
}

fn normalize_origin(raw: &str) -> Option<NormalizedOrigin> {
    // `null` (sandboxed iframe, `data:` document) is not a URI and therefore
    // never matches a listening origin.
    let uri = raw.parse::<Uri>().ok()?;
    if !uri
        .scheme_str()
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http"))
    {
        return None;
    }
    let host = unbracket(uri.host()?).to_string();
    // The listener is plain HTTP, so a missing port means 80.
    let port = uri.port_u16().unwrap_or(80);
    Some(NormalizedOrigin {
        authority: authority(&host, port),
        host,
        port,
    })
}

fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

/// `host:port`, bracketing IPv6 literals.
pub fn authority(host: &str, port: u16) -> String {
    let host = unbracket(host);
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

/// Host to put in the URL a browser opens: a wildcard bind is not dialable, so
/// point it at the matching loopback literal. `local_addr` stays untouched.
pub fn browser_host(host: &str) -> &str {
    match unbracket(host) {
        "0.0.0.0" => "127.0.0.1",
        "::" => "::1",
        other => other,
    }
}

/// Malformed percent-encoding (the reference's `URIError`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UriDecodeError;

/// Decode `%XX` escapes. Errors (rather than repairing) on malformed input,
/// mirroring `decodeURIComponent`.
pub fn percent_decode(input: &str) -> Result<String, UriDecodeError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            if index + 2 >= bytes.len() {
                return Err(UriDecodeError);
            }
            let high = hex_value(bytes[index + 1]).ok_or(UriDecodeError)?;
            let low = hex_value(bytes[index + 2]).ok_or(UriDecodeError)?;
            out.push(high * 16 + low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).map_err(|_| UriDecodeError)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Decode a raw query string the way `URLSearchParams` does: `+` is a space,
/// `%XX` is decoded, repeated names keep wire order.
pub fn parse_query(raw: &str) -> Vec<(String, String)> {
    raw.split('&')
        .filter(|part| !part.is_empty())
        .filter_map(|part| {
            let (name, value) = part.split_once('=').unwrap_or((part, ""));
            let name = decode_component(name)?;
            let value = decode_component(value)?;
            Some((name, value))
        })
        .collect()
}

fn decode_component(raw: &str) -> Option<String> {
    percent_decode(&raw.replace('+', " ")).ok()
}

/// `parseInt(value, 10)` semantics for `skip=`: optional sign, digit prefix,
/// anything after the digits ignored, non-numeric input becomes 0.
pub fn parse_skip(raw: &str) -> usize {
    let trimmed = raw.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let mut value: u128 = 0;
    let mut found = false;
    let mut overflowed = false;
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        found = true;
        value = match value
            .checked_mul(10)
            .and_then(|value| value.checked_add(u128::from(byte - b'0')))
        {
            Some(value) => value,
            None => {
                overflowed = true;
                continue;
            }
        };
    }
    if !found || negative {
        return 0;
    }
    if overflowed || value > usize::MAX as u128 {
        return usize::MAX;
    }
    value as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_round_trip_and_compare() {
        let token = SecretToken::from_string("secret-token");
        assert_eq!(token.as_str(), "secret-token");
        assert!(token.verify("secret-token"));
        assert!(!token.verify("secret-toke"));
        assert!(!token.verify(""));
        assert_eq!(format!("{token:?}"), "SecretToken(<redacted>)");
    }

    #[test]
    fn generated_tokens_are_url_safe_and_long_enough() {
        let token = SecretToken::generate();
        assert_eq!(token.as_str().len(), 24);
        assert!(token
            .as_str()
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'));
    }

    #[test]
    fn percent_decoding_matches_decode_uri_component() {
        assert_eq!(percent_decode("a%20b").expect("decode"), "a b");
        assert_eq!(percent_decode("caf%C3%A9").expect("decode"), "café");
        assert_eq!(percent_decode("100%25").expect("decode"), "100%");
        assert_eq!(percent_decode("%2F").expect("decode"), "/");
        assert!(percent_decode("%zz").is_err());
        assert!(percent_decode("%2").is_err());
        assert!(percent_decode("%FF").is_err());
    }

    #[test]
    fn query_parsing_keeps_order_and_decodes_plus() {
        let pairs = parse_query("branch=feat%2Fone&file=a+b.txt&file=second&flag");
        assert_eq!(
            pairs,
            vec![
                ("branch".to_string(), "feat/one".to_string()),
                ("file".to_string(), "a b.txt".to_string()),
                ("file".to_string(), "second".to_string()),
                ("flag".to_string(), String::new()),
            ]
        );
        let request = ApiRequest {
            query: pairs,
            ..ApiRequest::new(Method::GET, "/api")
        };
        assert_eq!(request.query_param("file"), Some("a b.txt"));
        assert_eq!(request.query_param("missing"), None);
    }

    #[test]
    fn skip_uses_parse_int_prefix_semantics() {
        assert_eq!(parse_skip("0"), 0);
        assert_eq!(parse_skip("42"), 42);
        assert_eq!(parse_skip("12abc"), 12);
        assert_eq!(parse_skip(" 7 "), 7);
        assert_eq!(parse_skip("-5"), 0);
        assert_eq!(parse_skip("abc"), 0);
        assert_eq!(parse_skip(""), 0);
        assert_eq!(parse_skip("+3"), 3);
        assert_eq!(parse_skip("999999999999999999999999999"), usize::MAX);
    }

    #[test]
    fn http_origins_accept_only_the_bound_port() {
        let origins = HttpOrigins::loopback(4777);
        assert!(origins.admits("http://127.0.0.1:4777"));
        assert!(origins.admits("http://LOCALHOST:4777"));
        assert!(origins.admits("http://[::1]:4777"));
        assert!(!origins.admits("http://127.0.0.1:9999"));
        assert!(!origins.admits("http://127.0.0.1"));
        assert!(!origins.admits("null"));
        assert!(!origins.admits("file:///tmp/x.html"));
    }

    #[test]
    fn wildcard_origins_reject_domains_and_foreign_ports() {
        let origins = HttpOrigins::wildcard(4777);
        assert!(origins.admits("http://192.0.2.5:4777"));
        assert!(origins.admits("http://[fd00::1]:4777"));
        assert!(!origins.admits("http://evil.example:4777"));
        assert!(!origins.admits("http://192.0.2.5:9999"));
    }

    #[test]
    fn a_missing_port_means_eighty() {
        let origins = HttpOrigins::loopback(80);
        assert!(origins.admits("http://127.0.0.1"));
        assert!(origins.admits("http://127.0.0.1:80"));
        assert!(!HttpOrigins::loopback(4777).admits("http://127.0.0.1"));
    }

    #[test]
    fn for_bind_classifies_wildcard_loopback_and_explicit_addresses() {
        assert_eq!(
            HttpOrigins::for_bind("0.0.0.0", 4777),
            HttpOrigins::wildcard(4777)
        );
        assert_eq!(
            HttpOrigins::for_bind("::", 4777),
            HttpOrigins::wildcard(4777)
        );
        assert_eq!(
            HttpOrigins::for_bind("127.0.0.1", 4777),
            HttpOrigins::loopback(4777)
        );
        assert_eq!(
            HttpOrigins::for_bind("localhost", 4777),
            HttpOrigins::loopback(4777)
        );
        assert_eq!(
            HttpOrigins::for_bind("192.0.2.5", 4777),
            HttpOrigins::address("192.0.2.5", 4777)
        );
    }

    #[test]
    fn browser_host_rewrites_wildcards_only() {
        assert_eq!(browser_host("0.0.0.0"), "127.0.0.1");
        assert_eq!(browser_host("::"), "::1");
        assert_eq!(browser_host("[::]"), "::1");
        assert_eq!(browser_host("192.0.2.5"), "192.0.2.5");
    }

    #[test]
    fn authority_brackets_ipv6_literals() {
        assert_eq!(authority("127.0.0.1", 4777), "127.0.0.1:4777");
        assert_eq!(authority("::1", 4777), "[::1]:4777");
        assert_eq!(authority("[::1]", 4777), "[::1]:4777");
    }

    #[test]
    fn bearer_only_accepts_the_bearer_scheme() {
        let mut request = ApiRequest::new(Method::GET, "/api/health");
        request
            .headers
            .insert(header::AUTHORIZATION, "Bearer abc".parse().expect("value"));
        assert_eq!(request.bearer(), Some("abc"));

        let mut basic = ApiRequest::new(Method::GET, "/api/health");
        basic
            .headers
            .insert(header::AUTHORIZATION, "Basic abc".parse().expect("value"));
        assert_eq!(basic.bearer(), None);
    }
}
