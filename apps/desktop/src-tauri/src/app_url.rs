//! The one definition of "the revision app origin".
//!
//! Everything that has to answer "is this request/URL/window really the app?"
//! comes through here: the custom-protocol adapter, the two `desktop_*`
//! commands and the navigation guard.
//!
//! # Why two spellings
//!
//! Tauri routes a registered custom scheme through the platform webview. On
//! macOS and Linux the document origin is exactly `revision://app`. WebView2
//! cannot serve custom schemes, so wry maps `<scheme>://<host>/<path>` to
//! `http://<scheme>.<host>/<path>` there: the same document is `http://revision.app`.
//! That mapping is imposed by the webview engine, not a choice. Both forms are
//! therefore the *same* logical origin, and the adapter accepts exactly these
//! two — never another host, scheme, port, path prefix or embedded credentials.
//!
//! The token/origin guard is not weakened by accepting the Windows spelling:
//! the protocol handler is in-process, every request is served through
//! `revision_api::dispatch` with the session token injected in Rust, and
//! `OriginPolicy::TransportChecked` is only used after this module has accepted
//! the URL and the handler has confirmed the calling webview is `main`.

use crate::platform::Platform;

/// Custom URI scheme registered with the webview.
pub const APP_SCHEME: &str = "revision";
/// Host component of the app origin on macOS/Linux.
pub const APP_HOST: &str = "app";
/// Full app origin on macOS and Linux.
pub const CANONICAL_ORIGIN: &str = "revision://app";
/// The origin WebView2 exposes for the same document on Windows.
pub const WINDOWS_ORIGIN: &str = "http://revision.app";

/// Canonical origin for the current target OS.
pub fn app_origin() -> &'static str {
    match Platform::current() {
        Platform::Windows => WINDOWS_ORIGIN,
        Platform::Macos | Platform::Linux => CANONICAL_ORIGIN,
    }
}

/// URL the main window is navigated to once a session is ready.
///
/// Fixed: it never carries a token, a repository path or any other value that
/// came from a menu event or a recent-folder record.
pub fn app_root_url() -> String {
    format!("{}/", app_origin())
}

/// First-run screen, served by the same protocol before a session exists.
pub fn welcome_url() -> String {
    format!("{}/welcome", app_origin())
}

/// A path+query pair the protocol adapter can serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPath {
    /// Raw (still percent-encoded) pathname, exactly as the webview sent it.
    pub path: String,
    /// Raw query string without the leading `?`, or empty.
    pub query: String,
}

/// Accept an app URL and split it into path and query.
///
/// Both platform spellings are accepted (see the module docs). Anything else —
/// a different scheme, host, port, userinfo — is rejected with `None` so no
/// caller has to re-implement the check.
pub fn app_path(url: &str) -> Option<AppPath> {
    let (scheme, rest) = url.split_once("://")?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    let rest = &rest[end..];
    if !authority_matches(scheme, authority) {
        return None;
    }
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, query),
        None => (rest, ""),
    };
    // A fragment is never part of an API request; keep it out of the path so a
    // crafted `#` cannot smuggle a second path past the router.
    let path = path.split('#').next().unwrap_or("");
    let path = if path.is_empty() { "/" } else { path };
    if !path.starts_with('/') || path.starts_with("//") {
        return None;
    }
    Some(AppPath {
        path: path.to_string(),
        query: query.split('#').next().unwrap_or("").to_string(),
    })
}

/// Whether `url` belongs to a revision app origin.
pub fn is_app_url(url: &str) -> bool {
    app_path(url).is_some()
}

/// Whether `url` belongs to the origin this platform's main window loads.
///
/// Stricter than [`is_app_url`]: the protocol adapter accepts both transport
/// spellings because only the in-process webview can reach it, but a
/// *navigation* may only go to the spelling this platform actually serves.
pub fn is_platform_app_url(url: &str) -> bool {
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..end];
    if !authority_matches(scheme, authority) {
        return false;
    }
    match Platform::current() {
        Platform::Windows => {
            scheme.eq_ignore_ascii_case("http") && authority.eq_ignore_ascii_case("revision.app")
        }
        Platform::Macos | Platform::Linux => {
            scheme == APP_SCHEME && authority.eq_ignore_ascii_case(APP_HOST)
        }
    }
}

/// Exact `(scheme, authority)` pairs that make up the app origin.
fn authority_matches(scheme: &str, authority: &str) -> bool {
    // Neither spelling of the app origin has userinfo or an explicit port, and
    // `revision://user@app` must never be treated as trusted.
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    let canonical = scheme == APP_SCHEME && authority.eq_ignore_ascii_case(APP_HOST);
    let windows =
        scheme.eq_ignore_ascii_case("http") && authority.eq_ignore_ascii_case("revision.app");
    canonical || windows
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_canonical_origin_is_revision_app() {
        assert_eq!(CANONICAL_ORIGIN, "revision://app");
        assert_eq!(WINDOWS_ORIGIN, "http://revision.app");
    }

    #[test]
    fn app_root_and_welcome_are_fixed_urls() {
        let origin = app_origin();
        assert_eq!(app_root_url(), format!("{origin}/"));
        assert_eq!(welcome_url(), format!("{origin}/welcome"));
        assert!(!app_root_url().contains("token"));
    }

    #[test]
    fn both_platform_spellings_map_to_the_same_path() {
        for url in [
            "revision://app/",
            "revision://app/index.html",
            "revision://app/api/health?x=1",
            "http://revision.app/",
            "http://revision.app/api/repos?branch=main",
        ] {
            assert!(is_app_url(url), "{url} should be an app url");
        }
        assert_eq!(
            app_path("revision://app/api/health?x=1").unwrap(),
            AppPath {
                path: "/api/health".into(),
                query: "x=1".into()
            }
        );
        assert_eq!(
            app_path("http://revision.app/api/repos").unwrap().path,
            "/api/repos"
        );
    }

    #[test]
    fn empty_path_becomes_the_document_root() {
        assert_eq!(app_path("revision://app").unwrap().path, "/");
        assert_eq!(app_path("revision://app?token=x").unwrap().path, "/");
    }

    #[test]
    fn foreign_origins_are_rejected() {
        for url in [
            "revision://evil/",
            "revision://app.evil/",
            "http://evil/",
            "http://revision.app.evil/",
            "https://revision.app/",
            "file:///etc/passwd",
            "https://app/",
            "revision://user@app/",
            "revision://app:8080/",
            "data:text/html,<h1>x</h1>",
            "javascript:alert(1)",
            "revision://app.evil",
            "",
        ] {
            assert!(!is_app_url(url), "{url} must not be an app url");
        }
    }

    #[test]
    fn only_the_platform_origin_passes_the_navigation_guard() {
        match Platform::current() {
            Platform::Windows => {
                assert!(is_platform_app_url("http://revision.app/"));
                assert!(!is_platform_app_url("revision://app/"));
            }
            Platform::Macos | Platform::Linux => {
                assert!(is_platform_app_url("revision://app/"));
                assert!(!is_platform_app_url("http://revision.app/"));
            }
        }
        assert!(!is_platform_app_url("revision://evil/"));
        assert!(!is_platform_app_url("revision://app.evil/"));
        assert!(!is_platform_app_url("revision://user@app/"));
    }

    #[test]
    fn query_is_split_without_decoding_it() {
        let path = app_path("revision://app/api/repo/a%2Fb/log?q=a%20b&skip=0").unwrap();
        assert_eq!(path.path, "/api/repo/a%2Fb/log");
        assert_eq!(path.query, "q=a%20b&skip=0");
    }

    #[test]
    fn fragments_never_reach_the_router() {
        assert_eq!(
            app_path("revision://app/api/health#/etc/passwd").unwrap(),
            AppPath {
                path: "/api/health".into(),
                query: String::new()
            }
        );
    }

    #[test]
    fn double_slash_paths_are_rejected() {
        assert!(app_path("revision://app//etc/passwd").is_none());
    }
}
