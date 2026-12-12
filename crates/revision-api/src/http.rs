//! HTTP/1 adapter: one listener, one handler, the shared dispatch table.
//!
//! The adapter only does transport work: bind (including the reference's
//! bounded upward port scan), read the JSON body for the one route that has
//! one, attach security headers, and write a one-line access log. All routing
//! and status mapping happens in [`crate::dispatch`].

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderName, HeaderValue, Method, Request, Response, StatusCode};
use axum::Router;
use bytes::Bytes;
use revision_core::{Cancellation, Core};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use crate::dispatch::{dispatch, ApiDeps};
use crate::request::{
    authority, browser_host, parse_query, ApiContext, ApiRequest, HttpOrigins, OriginPolicy,
    SecretToken,
};
use crate::response::{security_headers, ApiResponse};
use crate::MAX_BODY_BYTES;

/// Everything needed to start the web server.
pub struct ServeOptions {
    /// The service this server answers from. If it already carries a shared
    /// cancellation token, [`serve`] adds a second one of its own, so cancelling
    /// either stops in-flight work; otherwise this core is decorated with the
    /// server token before it is served.
    pub core: Core,
    /// Bind address exactly as the user asked for it (`127.0.0.1`, `0.0.0.0`, ...).
    pub host: String,
    /// Requested port; `0` asks the OS once and never scans.
    pub port: u16,
    /// `None` disables authentication.
    pub token: Option<SecretToken>,
    /// Enable host actions (desktop mode). The web CLI leaves this off.
    pub desktop_actions: bool,
    /// Print one access-log line per request to stderr.
    pub access_log: bool,
}

/// A listening server plus what the caller needs to build its URL.
pub struct RunningServer {
    /// The socket that actually got bound, including the OS-assigned port.
    pub local_addr: SocketAddr,
    /// `http://<host>:<actual port>` (no trailing slash).
    pub url: String,
    /// The one token every git call of this server carries.
    cancellation: Cancellation,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl RunningServer {
    /// The token shared by every git call this server makes.
    ///
    /// Exposed so a host can cancel long-running work without dropping the
    /// handle (the desktop shell needs this); [`RunningServer::shutdown`] uses
    /// the same token.
    pub fn cancellation(&self) -> Cancellation {
        self.cancellation.clone()
    }

    /// Cancel in-flight git work, stop accepting connections, join the task.
    ///
    /// Cancellation comes *first*: graceful shutdown waits for in-flight
    /// requests, and a request blocked inside `git` would otherwise sit there
    /// until its own 20 s (or 180 s for `pull`) timeout. Cancelling the shared
    /// token kills every running `git` child of this server, so all outstanding
    /// requests finish immediately with a cancelled error.
    pub async fn shutdown(self) {
        self.cancellation.cancel();
        let _ = self.shutdown.send(());
        let _ = self.task.await;
    }
}

#[derive(Clone)]
struct AppState {
    core: Core,
    context: Arc<ApiContext>,
    deps: Arc<ApiDeps>,
    access_log: bool,
}

/// Bind and serve until [`RunningServer::shutdown`].
pub async fn serve(options: ServeOptions) -> std::io::Result<RunningServer> {
    let listener = bind(&options.host, options.port).await?;
    let local_addr = listener.local_addr()?;
    let bound_port = local_addr.port();
    // The browser is pointed at a dialable address; `local_addr` keeps the
    // wildcard the caller asked for.
    let url = format!(
        "http://{}",
        authority(browser_host(&options.host), bound_port)
    );
    // One token for the whole server, installed on the backend *and* on the
    // registry, which is why it is applied here and not per request.
    let cancellation = Cancellation::new();
    let core = options.core.with_cancellation(cancellation.clone());
    let state = AppState {
        core,
        context: Arc::new(ApiContext {
            session_id: 0,
            token: options.token,
            desktop_actions: options.desktop_actions,
            // Derived from what was really bound, before the first request:
            // the request's own Host header never widens this set.
            origin: OriginPolicy::Http(HttpOrigins::for_bind(&options.host, bound_port)),
        }),
        deps: Arc::new(ApiDeps::web()),
        access_log: options.access_log,
    };

    let app = Router::new().fallback(handle).with_state(state);
    let (shutdown, receiver) = oneshot::channel();
    let task = tokio::spawn(async move {
        let server = axum::serve(listener, app).with_graceful_shutdown(async move {
            let _ = receiver.await;
        });
        if let Err(error) = server.await {
            eprintln!("revision: server error: {error}");
        }
    });

    Ok(RunningServer {
        local_addr,
        url,
        cancellation,
        shutdown,
        task,
    })
}

/// Fixed ports walk upward at most 20 candidates, like the reference; port 0
/// is a single OS-assigned attempt and never scans.
async fn bind(host: &str, port: u16) -> std::io::Result<TcpListener> {
    let mut candidate = port;
    loop {
        match TcpListener::bind((host, candidate)).await {
            Ok(listener) => return Ok(listener),
            Err(error) => {
                let can_retry = port > 0
                    && error.kind() == std::io::ErrorKind::AddrInUse
                    && candidate < port.saturating_add(20);
                if !can_retry {
                    return Err(error);
                }
                candidate += 1;
            }
        }
    }
}

async fn handle(State(state): State<AppState>, request: Request<Body>) -> Response<Body> {
    let started = Instant::now();
    let (parts, body) = request.into_parts();
    let method = parts.method.clone();
    let path = parts.uri.path().to_string();
    let query = parse_query(parts.uri.query().unwrap_or(""));
    let mut api_request = ApiRequest {
        method: method.clone(),
        path: path.clone(),
        query,
        headers: parts.headers,
        body: Bytes::new(),
    };

    let response = if wants_json_body(&method, &path) {
        // Only the commit route has a body; every other request ignores it,
        // exactly like the reference. Over-limit bodies are rejected before
        // parsing so 413 never turns into a JSON error.
        match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
            Ok(bytes) => {
                api_request.body = bytes;
                dispatch(&state.core, api_request, &state.context, &state.deps).await
            }
            Err(_) => ApiResponse::error(
                "POST /api/repo/:id/work/commit",
                StatusCode::PAYLOAD_TOO_LARGE,
                "JSON body too large",
            ),
        }
    } else {
        dispatch(&state.core, api_request, &state.context, &state.deps).await
    };

    if state.access_log {
        eprintln!(
            "{} {} {}ms",
            response.route,
            response.status.as_u16(),
            started.elapsed().as_millis()
        );
    }

    into_http(response)
}

fn wants_json_body(method: &Method, path: &str) -> bool {
    *method == Method::POST && path.starts_with("/api/repo/") && path.ends_with("/work/commit")
}

fn into_http(response: ApiResponse) -> Response<Body> {
    let mut builder = Response::builder().status(response.status);
    for (name, value) in response.headers {
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.as_bytes()),
            HeaderValue::from_str(&value),
        ) {
            builder = builder.header(name, value);
        }
    }
    for (name, value) in security_headers() {
        builder = builder.header(name, value);
    }
    // Status and body are always valid; header failures are filtered above.
    builder
        .body(Body::from(response.body))
        .expect("valid HTTP response")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn core() -> Core {
        let root = tempfile::tempdir().expect("temp root");
        Core::open(root.path()).await.expect("core opens")
        // The directory is kept alive by the caller's tempdir path only for
        // open(); Core holds the resolved path and does not need it again here.
    }

    #[tokio::test]
    async fn port_zero_reports_the_real_assigned_address() {
        let server = serve(ServeOptions {
            core: core().await,
            host: "127.0.0.1".to_string(),
            port: 0,
            token: None,
            desktop_actions: false,
            access_log: false,
        })
        .await
        .expect("serve");
        assert_ne!(server.local_addr.port(), 0);
        assert_eq!(
            server.url,
            format!("http://127.0.0.1:{}", server.local_addr.port())
        );
        server.shutdown().await;
    }

    #[tokio::test]
    async fn busy_fixed_port_walks_up_one_candidate() {
        let blocker = std::net::TcpListener::bind("127.0.0.1:0").expect("blocker");
        let busy = blocker.local_addr().expect("addr").port();
        let server = serve(ServeOptions {
            core: core().await,
            host: "127.0.0.1".to_string(),
            port: busy,
            token: None,
            desktop_actions: false,
            access_log: false,
        })
        .await
        .expect("serve");
        assert!(
            server.local_addr.port() > busy && server.local_addr.port() <= busy + 20,
            "expected an upward scan from {busy}, got {}",
            server.local_addr.port()
        );
        server.shutdown().await;
        drop(blocker);
    }

    #[test]
    fn authority_brackets_ipv6_hosts() {
        assert_eq!(authority("127.0.0.1", 4777), "127.0.0.1:4777");
        assert_eq!(authority("0.0.0.0", 80), "0.0.0.0:80");
        assert_eq!(authority("::1", 4777), "[::1]:4777");
        assert_eq!(authority("[::1]", 4777), "[::1]:4777");
    }

    #[test]
    fn wildcard_binds_point_the_browser_at_loopback() {
        // `local_addr` keeps the wildcard; only the opened URL is rewritten.
        assert_eq!(browser_host("0.0.0.0"), "127.0.0.1");
        assert_eq!(browser_host("::"), "::1");
        assert_eq!(browser_host("127.0.0.1"), "127.0.0.1");
        assert_eq!(browser_host("192.0.2.5"), "192.0.2.5");
    }

    #[tokio::test]
    async fn wildcard_bind_reports_loopback_url_but_the_real_socket() {
        let server = serve(ServeOptions {
            core: core().await,
            host: "0.0.0.0".to_string(),
            port: 0,
            token: None,
            desktop_actions: false,
            access_log: false,
        })
        .await
        .expect("serve on the wildcard address");
        assert!(
            server.local_addr.ip().is_unspecified(),
            "local_addr must stay the actually bound address, got {}",
            server.local_addr
        );
        assert_eq!(
            server.url,
            format!("http://127.0.0.1:{}", server.local_addr.port())
        );
        server.shutdown().await;
    }

    #[test]
    fn only_the_commit_route_has_a_body() {
        assert!(wants_json_body(&Method::POST, "/api/repo/app/work/commit"));
        assert!(!wants_json_body(&Method::GET, "/api/repo/app/work/commit"));
        assert!(!wants_json_body(&Method::POST, "/api/repo/app/work"));
        assert!(!wants_json_body(&Method::POST, "/api/work/commit"));
    }
}
