//! The single routing table.
//!
//! `dispatch` is the only place that knows method/path pairs. It applies the
//! security model in a fixed order — browser-origin guard, token check, then
//! routing — and maps every `CoreError` through the core's own status and
//! message so HTTP and desktop transports report identical failures.

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use revision_core::localnet::{
    probe_local_network, remote_host, remote_port, NetworkProbe, ProbeOptions, SystemProbe,
};
use revision_core::{Core, CoreError};
use serde_json::{json, Value};

use crate::request::{percent_decode, ApiContext, ApiRequest};
use crate::response::ApiResponse;
use crate::static_page;
use crate::MAX_BODY_BYTES;

const UNAUTHORIZED_MESSAGE: &str =
    "unauthorized: pass the token via ?token= or Authorization: Bearer";
const FORBIDDEN_ORIGIN_MESSAGE: &str = "forbidden origin";

/// Host actions the API may trigger. The web server never has one; the desktop
/// shell supplies an implementation that opens the fixed Settings pane.
#[async_trait::async_trait]
pub trait HostActions: Send + Sync {
    async fn open_local_network_settings(&self) -> Result<(), CoreError>;
}

/// Injected collaborators for `dispatch`.
pub struct ApiDeps {
    pub probe: Arc<dyn NetworkProbe>,
    pub host_actions: Option<Arc<dyn HostActions>>,
}

impl ApiDeps {
    /// Web defaults: real system probe, no host actions.
    pub fn web() -> Self {
        Self {
            probe: Arc::new(SystemProbe),
            host_actions: None,
        }
    }
}

impl std::fmt::Debug for ApiDeps {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ApiDeps")
            .field("host_actions", &self.host_actions.is_some())
            .finish_non_exhaustive()
    }
}

/// Route one request. Never panics on client input.
pub async fn dispatch(
    core: &Core,
    request: ApiRequest,
    context: &ApiContext,
    deps: &ApiDeps,
) -> ApiResponse {
    // The static shell is public: the browser has to load the document before
    // any API call can carry the token. Only the fixed asset list is served.
    if request.method == Method::GET {
        if let Some(response) = static_asset(&request.path) {
            return response;
        }
    }

    if !request.path.starts_with("/api/") {
        return not_found();
    }

    if !context.origin.permits(&request) {
        return ApiResponse::error("forbidden", StatusCode::FORBIDDEN, FORBIDDEN_ORIGIN_MESSAGE);
    }

    if !authorized(&request, context) {
        return ApiResponse::error(
            "unauthorized",
            StatusCode::UNAUTHORIZED,
            UNAUTHORIZED_MESSAGE,
        )
        .with_header("www-authenticate", "Bearer");
    }

    api_route(core, request, context, deps).await
}

async fn api_route(
    core: &Core,
    request: ApiRequest,
    context: &ApiContext,
    deps: &ApiDeps,
) -> ApiResponse {
    let method = request.method.as_str();
    let path = request.path.as_str();

    if method == "GET" {
        match path {
            "/api/health" => {
                return ApiResponse::json("GET /api/health", StatusCode::OK, json!({ "ok": true }))
            }
            "/api/repos" => {
                // `GET /api/repos` must never be stale, so it rescans every time.
                return match core.list_repos().await {
                    Ok(repos) => ApiResponse::json(
                        "GET /api/repos",
                        StatusCode::OK,
                        json!({ "repos": repos }),
                    ),
                    Err(error) => core_error(error, "GET /api/repos"),
                };
            }
            "/api/localnet" => return local_network(core, &request, context, deps).await,
            _ => {}
        }
    }

    if method == "POST" && path == "/api/localnet/open-settings" {
        return open_settings(context, deps).await;
    }

    if let Some(rest) = request.path.strip_prefix("/api/repo/") {
        // Clone the tail so the borrow of `request.path` ends before `request`
        // moves into the router.
        let rest = rest.to_string();
        return repo_route(core, request, &rest).await;
    }
    not_found()
}

async fn repo_route(core: &Core, request: ApiRequest, rest: &str) -> ApiResponse {
    let Some((raw_id, tail)) = rest.split_once('/') else {
        return not_found();
    };
    let route = route_label(&request.method, tail);
    let Ok(id) = percent_decode(raw_id) else {
        return uri_malformed(route);
    };
    let handle = match core.repo(&id).await {
        Ok(handle) => handle,
        Err(error) => return core_error(error, route),
    };
    let method = request.method.as_str();

    if method == "GET" {
        if let Some(commit) = tail.strip_prefix("commit/") {
            return commit_route(core, &request, &handle, commit, route).await;
        }
    }

    match (method, tail) {
        ("GET", "branches") => match core.branches(&handle).await {
            Ok(branches) => {
                ApiResponse::json(route, StatusCode::OK, json!({ "branches": branches }))
            }
            Err(error) => core_error(error, route),
        },
        ("POST", "checkout") => {
            let branch = request.query_param("branch").unwrap_or("");
            match core.checkout(&handle, branch).await {
                Ok(result) => ApiResponse::json(
                    route,
                    StatusCode::OK,
                    json!({ "ok": true, "branch": result.branch, "created": result.created }),
                ),
                Err(error) => core_error(error, route),
            }
        }
        ("POST", "pull") => {
            let branch = request.query_param("branch").unwrap_or("");
            match core.pull(&handle, branch).await {
                Ok(()) => ApiResponse::json(
                    route,
                    StatusCode::OK,
                    json!({ "ok": true, "branch": branch }),
                ),
                Err(error) => core_error(error, route),
            }
        }
        ("GET", "log") => {
            let branch = match request.query_param("branch") {
                Some(branch) if !branch.is_empty() => branch,
                _ => "HEAD",
            };
            let query = request.query_param("q").unwrap_or("");
            let skip = request
                .query_param("skip")
                .map(crate::request::parse_skip)
                .unwrap_or(0);
            match core.log(&handle, branch, skip, query).await {
                Ok(page) => ApiResponse::json(route, StatusCode::OK, page),
                Err(error) => core_error(error, route),
            }
        }
        ("GET", "work") => match core.work_status(&handle).await {
            Ok(status) => ApiResponse::json(route, StatusCode::OK, status),
            Err(error) => core_error(error, route),
        },
        ("POST", "work/untracked") => {
            let file = request.query_param("file").unwrap_or("");
            match core.add_untracked(&handle, file).await {
                Ok(()) => json_ok_file(route, file),
                Err(error) => core_error(error, route),
            }
        }
        ("DELETE", "work/untracked") => {
            let file = request.query_param("file").unwrap_or("");
            match core.remove_untracked(&handle, file).await {
                Ok(()) => json_ok_file(route, file),
                Err(error) => core_error(error, route),
            }
        }
        ("DELETE", "work/added") => {
            let file = request.query_param("file").unwrap_or("");
            match core.unstage_added(&handle, file).await {
                Ok(()) => json_ok_file(route, file),
                Err(error) => core_error(error, route),
            }
        }
        ("POST", "work/commit") => commit_tracked(core, &handle, &request, route).await,
        ("GET", "work/diff") => {
            let file = request.query_param("file").unwrap_or("");
            match core.work_diff(&handle, file).await {
                Ok(diff) => ApiResponse::json(route, StatusCode::OK, diff),
                Err(error) => core_error(error, route),
            }
        }
        ("GET", "work/file") => {
            let file = request.query_param("file").unwrap_or("");
            match core.work_file(&handle, file).await {
                Ok(text) => ApiResponse::json(route, StatusCode::OK, text),
                Err(error) => core_error(error, route),
            }
        }
        _ => not_found(),
    }
}

async fn commit_route(
    core: &Core,
    request: &ApiRequest,
    handle: &revision_core::RepoHandle,
    rest: &str,
    route: &'static str,
) -> ApiResponse {
    let (raw_sha, kind) = match rest.split_once('/') {
        Some((sha, "diff")) => (sha, Some("diff")),
        Some((sha, "file")) => (sha, Some("file")),
        Some(_) => return not_found(),
        None => (rest, None),
    };
    // The reference route only matches a hex run; anything else is "not found"
    // rather than a validation error.
    if raw_sha.is_empty() || !raw_sha.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return not_found();
    }
    let Ok(sha) = percent_decode(raw_sha) else {
        return uri_malformed(route);
    };
    let file = request.query_param("file").unwrap_or("");

    match kind {
        None => match core.commit_detail(handle, &sha).await {
            Ok(detail) => ApiResponse::json(route, StatusCode::OK, detail),
            Err(error) => core_error(error, route),
        },
        Some("diff") => match core.commit_diff(handle, &sha, file).await {
            Ok(diff) => ApiResponse::json(route, StatusCode::OK, diff),
            Err(error) => core_error(error, route),
        },
        Some(_) => match core.commit_file(handle, &sha, file).await {
            Ok(text) => ApiResponse::json(route, StatusCode::OK, text),
            Err(error) => core_error(error, route),
        },
    }
}

async fn commit_tracked(
    core: &Core,
    handle: &revision_core::RepoHandle,
    request: &ApiRequest,
    route: &'static str,
) -> ApiResponse {
    if request.body.len() > MAX_BODY_BYTES {
        return ApiResponse::error(route, StatusCode::PAYLOAD_TOO_LARGE, "JSON body too large");
    }
    let value: Value = match serde_json::from_slice(&request.body) {
        Ok(value) => value,
        Err(_) => {
            return ApiResponse::error(route, StatusCode::BAD_REQUEST, "invalid JSON body");
        }
    };
    let Some(object) = value.as_object() else {
        return ApiResponse::error(route, StatusCode::BAD_REQUEST, "invalid JSON body");
    };
    let Some(message) = object.get("message").and_then(Value::as_str) else {
        return ApiResponse::error(route, StatusCode::BAD_REQUEST, "invalid commit message");
    };
    // Length, trimming and the "no tracked changes" guard all live in core so
    // the same rules apply to every transport.
    match core.commit_tracked(handle, message).await {
        Ok(()) => ApiResponse::json(route, StatusCode::OK, json!({ "ok": true })),
        Err(error) => core_error(error, route),
    }
}

async fn local_network(
    core: &Core,
    request: &ApiRequest,
    context: &ApiContext,
    deps: &ApiDeps,
) -> ApiResponse {
    let route = "GET /api/localnet";
    let mut targets = Vec::new();
    if let Some(id) = request
        .query_param("repo")
        .filter(|value| !value.is_empty())
    {
        let handle = match core.repo(id).await {
            Ok(handle) => handle,
            Err(error) => return core_error(error, route),
        };
        if let Some(remote) = core.remote_url(&handle).await {
            if let Some(host) = remote_host(&remote) {
                targets.push((host, remote_port(&remote)));
            }
        }
    }
    let probe = probe_local_network(
        deps.probe.as_ref(),
        ProbeOptions {
            targets,
            fallback_hosts: None,
            timeout: None,
        },
    )
    .await;
    let mut body = serde_json::to_value(&probe).unwrap_or_else(|_| json!({}));
    if let Value::Object(map) = &mut body {
        map.insert(
            "canOpenSettings".to_string(),
            json!(context.desktop_actions),
        );
    }
    ApiResponse::json(route, StatusCode::OK, body)
}

async fn open_settings(context: &ApiContext, deps: &ApiDeps) -> ApiResponse {
    let route = "POST /api/localnet/open-settings";
    let actions = match deps.host_actions.as_ref() {
        Some(actions) if context.desktop_actions => actions,
        _ => {
            return ApiResponse::error(route, StatusCode::NOT_FOUND, "not available in web mode");
        }
    };
    match actions.open_local_network_settings().await {
        Ok(()) => ApiResponse::json(route, StatusCode::OK, json!({ "ok": true })),
        Err(error) => core_error(error, route),
    }
}

fn json_ok_file(route: &'static str, file: &str) -> ApiResponse {
    ApiResponse::json(route, StatusCode::OK, json!({ "ok": true, "file": file }))
}

fn not_found() -> ApiResponse {
    ApiResponse::error("not found", StatusCode::NOT_FOUND, "not found")
}

fn uri_malformed(route: &'static str) -> ApiResponse {
    // `decodeURIComponent` throws a URIError, which the reference maps to 500.
    ApiResponse::error(route, StatusCode::INTERNAL_SERVER_ERROR, "URI malformed")
}

fn core_error(error: CoreError, route: &'static str) -> ApiResponse {
    let status = StatusCode::from_u16(error.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    ApiResponse::error(route, status, error.api_message())
}

/// Fixed, public static asset list.
///
/// These are the only paths that bypass authentication: the shell has no data
/// in it, and the page needs to load before the token can be attached to API
/// calls. Every other static path is a 404.
fn static_asset(path: &str) -> Option<ApiResponse> {
    match path {
        "/" | "/index.html" => Some(ApiResponse::html("/", static_page::index_html())),
        "/app.js" => Some(ApiResponse::asset(
            "/app.js",
            "application/javascript; charset=utf-8",
            static_page::app_js().as_bytes().to_vec(),
        )),
        "/style.css" => Some(ApiResponse::asset(
            "/style.css",
            "text/css; charset=utf-8",
            static_page::style_css().as_bytes().to_vec(),
        )),
        "/favicon.svg" => Some(ApiResponse::asset(
            "/favicon.svg",
            "image/svg+xml",
            static_page::favicon_svg().to_vec(),
        )),
        "/favicon.png" | "/favicon.ico" => Some(ApiResponse::asset(
            path_route(path),
            "image/png",
            static_page::favicon_png().to_vec(),
        )),
        _ => None,
    }
}

fn path_route(path: &str) -> &'static str {
    if path == "/favicon.ico" {
        "/favicon.ico"
    } else {
        "/favicon.png"
    }
}

/// Route pattern for the log — never the concrete path or query.
fn route_label(method: &Method, tail: &str) -> &'static str {
    match (method.as_str(), tail) {
        ("GET", "branches") => "GET /api/repo/:id/branches",
        ("POST", "checkout") => "POST /api/repo/:id/checkout",
        ("POST", "pull") => "POST /api/repo/:id/pull",
        ("GET", "log") => "GET /api/repo/:id/log",
        ("GET", "work") => "GET /api/repo/:id/work",
        ("POST", "work/untracked") => "POST /api/repo/:id/work/untracked",
        ("DELETE", "work/untracked") => "DELETE /api/repo/:id/work/untracked",
        ("DELETE", "work/added") => "DELETE /api/repo/:id/work/added",
        ("POST", "work/commit") => "POST /api/repo/:id/work/commit",
        ("GET", "work/diff") => "GET /api/repo/:id/work/diff",
        ("GET", "work/file") => "GET /api/repo/:id/work/file",
        ("GET", tail) if tail.starts_with("commit/") && tail.ends_with("/diff") => {
            "GET /api/repo/:id/commit/:sha/diff"
        }
        ("GET", tail) if tail.starts_with("commit/") && tail.ends_with("/file") => {
            "GET /api/repo/:id/commit/:sha/file"
        }
        ("GET", tail) if tail.starts_with("commit/") => "GET /api/repo/:id/commit/:sha",
        _ => "not found",
    }
}

fn authorized(request: &ApiRequest, context: &ApiContext) -> bool {
    let Some(token) = context.token.as_ref() else {
        return true;
    };
    let presented = match request.bearer() {
        Some(value) => value,
        None => request.query_param("token").unwrap_or(""),
    };
    token.verify(presented)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::{HttpOrigins, OriginPolicy};
    use axum::http::HeaderValue;

    fn request(method: Method, path: &str) -> ApiRequest {
        ApiRequest::new(method, path)
    }

    #[test]
    fn static_asset_list_is_exactly_the_public_shell() {
        for path in ["/", "/index.html", "/app.js", "/style.css", "/favicon.svg"] {
            assert!(static_asset(path).is_some(), "{path} should be public");
        }
        assert!(static_asset("/favicon.png").is_some());
        assert!(static_asset("/favicon.ico").is_some());
        for path in [
            "/welcome",
            "/index.htm",
            "/package.json",
            "/api",
            "/app.jsx",
        ] {
            assert!(static_asset(path).is_none(), "{path} should not be served");
        }
    }

    #[test]
    fn static_assets_carry_real_embedded_content() {
        let page = static_asset("/").expect("page");
        assert_eq!(page.status, StatusCode::OK);
        assert!(page.body.len() > 100_000);
        assert_eq!(page.headers[0].0, "content-type");

        let js = static_asset("/app.js").expect("app.js");
        assert!(!js.body.is_empty());
        let css = static_asset("/style.css").expect("style.css");
        assert!(!css.body.is_empty());
        let icon = static_asset("/favicon.ico").expect("favicon");
        assert_eq!(&icon.body[..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn route_labels_never_contain_concrete_ids() {
        assert_eq!(
            route_label(&Method::GET, "commit/abc123/diff"),
            "GET /api/repo/:id/commit/:sha/diff"
        );
        assert_eq!(
            route_label(&Method::GET, "commit/abc123"),
            "GET /api/repo/:id/commit/:sha"
        );
        assert_eq!(
            route_label(&Method::GET, "work/diff"),
            "GET /api/repo/:id/work/diff"
        );
        assert_eq!(
            route_label(&Method::POST, "work/commit"),
            "POST /api/repo/:id/work/commit"
        );
        assert_eq!(route_label(&Method::PATCH, "work"), "not found");
        // Labels are patterns: no concrete id, sha or query appears.
        let label = route_label(&Method::GET, "branches");
        assert_eq!(label, "GET /api/repo/:id/branches");
    }

    fn http_request(
        method: Method,
        path: &str,
        origin: Option<&str>,
        host: Option<&str>,
    ) -> ApiRequest {
        let mut request = request(method, path);
        if let Some(origin) = origin {
            request
                .headers
                .insert("origin", HeaderValue::from_str(origin).expect("origin"));
        }
        if let Some(host) = host {
            request
                .headers
                .insert("host", HeaderValue::from_str(host).expect("host"));
        }
        request
    }

    #[test]
    fn http_origin_guard_names_the_listener_and_refuses_rebinding() {
        let policy = OriginPolicy::Http(HttpOrigins::loopback(4777));
        let permits = |request: &ApiRequest| policy.permits(request);

        assert!(
            permits(&http_request(Method::GET, "/api/health", None, None)),
            "a non-browser request without Origin stays usable"
        );
        assert!(permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://127.0.0.1:4777"),
            Some("127.0.0.1:4777")
        )));
        assert!(permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://localhost:4777"),
            Some("127.0.0.1:4777")
        )));

        // The rebinding shape: the attacker controls the name, so Origin and
        // Host are BOTH `evil.example` even though the socket is loopback.
        assert!(
            !permits(&http_request(
                Method::POST,
                "/api/repo/app/checkout",
                Some("http://evil.example:4777"),
                Some("evil.example:4777")
            )),
            "Origin == Host must not certify a domain"
        );
        // Another local service on a different port is a different origin.
        assert!(
            !permits(&http_request(
                Method::GET,
                "/api/health",
                Some("http://127.0.0.1:9999"),
                Some("127.0.0.1:4777")
            )),
            "loopback on the wrong port is cross-origin"
        );
        // A sandboxed iframe / data: document sends `Origin: null`.
        assert!(
            !permits(&http_request(
                Method::POST,
                "/api/repo/app/checkout",
                Some("null"),
                Some("127.0.0.1:4777")
            )),
            "Origin: null must never be treated as same-origin"
        );
    }

    #[test]
    fn wildcard_bind_accepts_ip_literals_only_on_the_real_port() {
        let policy = OriginPolicy::Http(HttpOrigins::wildcard(4777));

        assert!(policy.permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://192.0.2.5:4777"),
            Some("192.0.2.5:4777")
        )));
        assert!(policy.permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://127.0.0.1:4777"),
            Some("127.0.0.1:4777")
        )));
        // A domain on the same port is the DNS rebinding shape; refused even
        // when the request's own Host agrees with it.
        assert!(!policy.permits(&http_request(
            Method::POST,
            "/api/repo/app/pull",
            Some("http://evil.example:4777"),
            Some("evil.example:4777")
        )));
        assert!(!policy.permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://192.0.2.5:9999"),
            Some("192.0.2.5:4777")
        )));
    }

    #[test]
    fn explicit_address_only_accepts_its_own_authority() {
        let policy = OriginPolicy::Http(HttpOrigins::address("192.0.2.5", 4777));
        assert!(policy.permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://192.0.2.5:4777"),
            Some("192.0.2.5:4777")
        )));
        assert!(!policy.permits(&http_request(
            Method::GET,
            "/api/health",
            Some("http://192.0.2.6:4777"),
            Some("192.0.2.5:4777")
        )));
    }

    #[test]
    fn custom_protocol_policy_is_explicit_not_a_disabled_guard() {
        // The desktop adapter states that its transport checked the origin;
        // this is the only way to skip the HTTP comparison.
        let policy = OriginPolicy::TransportChecked;
        assert!(policy.permits(&http_request(
            Method::POST,
            "/api/repo/app/pull",
            Some("revision://app"),
            None
        )));
    }

    #[test]
    fn bearer_takes_priority_over_the_query_token() {
        let token = crate::request::SecretToken::from_string("right");
        let context = ApiContext::web(Some(token), OriginPolicy::TransportChecked);
        let mut request = request(Method::GET, "/api/health");
        request.query = vec![("token".to_string(), "right".to_string())];
        assert!(authorized(&request, &context));

        request
            .headers
            .insert("authorization", HeaderValue::from_static("Bearer wrong"));
        assert!(
            !authorized(&request, &context),
            "a present Bearer header wins over the query token"
        );

        let anonymous = ApiContext::web(None, OriginPolicy::TransportChecked);
        assert!(
            authorized(&request, &anonymous),
            "--no-auth accepts anything"
        );
    }

    #[tokio::test]
    async fn static_shell_needs_no_token_but_api_does() {
        let root = tempfile::tempdir().expect("temp root");
        let core = Core::open(root.path()).await.expect("core opens");
        let deps = ApiDeps::web();
        let context = ApiContext::web(
            Some(crate::request::SecretToken::from_string("t0ken")),
            OriginPolicy::TransportChecked,
        );

        let page = dispatch(&core, request(Method::GET, "/"), &context, &deps).await;
        assert_eq!(page.status, StatusCode::OK);

        let health = dispatch(&core, request(Method::GET, "/api/health"), &context, &deps).await;
        assert_eq!(health.status, StatusCode::UNAUTHORIZED);
        assert_eq!(
            health.json_body()["error"],
            UNAUTHORIZED_MESSAGE,
            "401 body matches the reference"
        );
        assert!(health
            .headers
            .iter()
            .any(|(name, value)| name == "www-authenticate" && value == "Bearer"));

        let mut authorized_request = request(Method::GET, "/api/health");
        authorized_request.query = vec![("token".to_string(), "t0ken".to_string())];
        let health = dispatch(&core, authorized_request, &context, &deps).await;
        assert_eq!(health.status, StatusCode::OK);
        assert_eq!(health.json_body(), json!({ "ok": true }));
    }

    #[tokio::test]
    async fn unknown_repo_and_unknown_paths_are_not_found() {
        let root = tempfile::tempdir().expect("temp root");
        let core = Core::open(root.path()).await.expect("core opens");
        let deps = ApiDeps::web();
        let context = ApiContext::web(None, OriginPolicy::TransportChecked);

        let missing = dispatch(
            &core,
            request(Method::GET, "/api/repo/nope/work"),
            &context,
            &deps,
        )
        .await;
        assert_eq!(missing.status, StatusCode::NOT_FOUND);
        assert!(missing.json_body()["error"]
            .as_str()
            .expect("message")
            .starts_with("unknown repo: nope"));

        let unknown = dispatch(&core, request(Method::GET, "/api/nope"), &context, &deps).await;
        assert_eq!(unknown.status, StatusCode::NOT_FOUND);
        assert_eq!(unknown.json_body()["error"], "not found");

        let static_missing = dispatch(&core, request(Method::GET, "/nope"), &context, &deps).await;
        assert_eq!(static_missing.status, StatusCode::NOT_FOUND);

        let wrong_method = dispatch(&core, request(Method::POST, "/"), &context, &deps).await;
        assert_eq!(wrong_method.status, StatusCode::NOT_FOUND);
    }
}
