//! Startup helpers shared by both binaries: root resolution, the public
//! startup banner, browser launch and shutdown.

use std::io::Write;
use std::path::{Component, Path, PathBuf};

use revision_api::{serve, RunningServer, SecretToken, ServeOptions};
use revision_core::Core;

use crate::args::{version, CliOptions};
use crate::browser;

/// Start the public CLI server and block until the process is signalled.
pub fn run_public(options: CliOptions) -> Result<(), String> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|error| error.to_string())?;
    runtime.block_on(serve_public(options))
}

async fn serve_public(options: CliOptions) -> Result<(), String> {
    let cwd = std::env::current_dir().map_err(|error| error.to_string())?;
    let root = resolve_root(&cwd, &options.dir);

    // Default to a fresh random token unless the user explicitly opted in/out.
    let token = if options.auth_set {
        options.token.clone().map(SecretToken::from_string)
    } else {
        Some(SecretToken::generate())
    };
    warn_about_exposure(&options, token.is_some());

    let core = Core::open(&root)
        .await
        .map_err(|error| error.api_message())?;
    let server = serve(ServeOptions {
        core,
        host: options.host.clone(),
        port: options.port,
        token: token.clone(),
        desktop_actions: false,
        // One line per request on stderr; stdout stays the reference banner.
        access_log: true,
    })
    .await
    .map_err(|error| error.to_string())?;

    let page_url = match token.as_ref() {
        Some(token) => format!(
            "{}/?token={}",
            server.url,
            encode_uri_component(token.as_str())
        ),
        None => format!("{}/", server.url),
    };

    println!("revision {}", version());
    println!("  serving : {}", display_root(&cwd, &root));
    println!("  listen  : {page_url}");
    if token.is_some() {
        println!("  auth    : token required (--token to set your own, --no-auth to disable)");
    }
    let _ = std::io::stdout().flush();

    if options.open {
        browser::open(&page_url);
    }

    wait_for_shutdown().await;
    server.shutdown().await;
    Ok(())
}

fn warn_about_exposure(options: &CliOptions, has_token: bool) {
    if !has_token && !is_loopback(&options.host) {
        eprintln!("revision: warning: --no-auth on a non-loopback address exposes the repos to the network.");
    } else if has_token && !options.auth_set && !is_loopback(&options.host) {
        eprintln!(
            "revision: warning: binding to a non-loopback address with an auto-generated token;"
        );
        eprintln!("  copy the token below to every client, or set a known one with --token.");
    }
}

/// The reference only treats these three literals as loopback.
pub fn is_loopback(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "::1" | "localhost")
}

/// `path.resolve(cwd, dir)` semantics: join, then normalise `.`/`..` lexically.
pub fn resolve_root(cwd: &Path, dir: &str) -> PathBuf {
    normalize(&cwd.join(dir))
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                _ if out.has_root() => {}
                _ => out.push(".."),
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// `path.relative(cwd, root) || "."`.
pub fn display_root(cwd: &Path, root: &Path) -> String {
    match root.strip_prefix(cwd) {
        Ok(rest) if rest.as_os_str().is_empty() => ".".to_string(),
        Ok(rest) => rest.to_string_lossy().replace('\\', "/"),
        Err(_) => root.to_string_lossy().into_owned(),
    }
}

/// `encodeURIComponent` for the few characters a token can contain.
pub fn encode_uri_component(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Ctrl-C on every platform, plus SIGTERM on Unix.
pub async fn wait_for_shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Shared by the internal entry point: start the server, print the handshake.
pub async fn start_internal(
    root: PathBuf,
    host: String,
    port: u16,
    quiet: bool,
) -> Result<RunningServer, String> {
    let token = SecretToken::generate();
    let core = Core::open(&root)
        .await
        .map_err(|error| error.api_message())?;
    let server = serve(ServeOptions {
        core,
        host,
        port,
        token: Some(token.clone()),
        desktop_actions: false,
        access_log: !quiet,
    })
    .await
    .map_err(|error| error.to_string())?;
    // Handshake: one documented line plus the address the OS actually bound.
    println!("NODE_LISTENING={}", token.as_str());
    println!("NODE_PORT={}", server.local_addr.port());
    let _ = std::io::stdout().flush();
    Ok(server)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roots_resolve_like_path_resolve() {
        let cwd = Path::new("/work/apps");
        assert_eq!(resolve_root(cwd, "."), PathBuf::from("/work/apps"));
        assert_eq!(resolve_root(cwd, ".."), PathBuf::from("/work"));
        assert_eq!(
            resolve_root(cwd, "sub/./x/.."),
            PathBuf::from("/work/apps/sub")
        );
        assert_eq!(resolve_root(cwd, "/tmp/repo"), PathBuf::from("/tmp/repo"));
        // `..` above the filesystem root stays at the root.
        assert_eq!(resolve_root(Path::new("/"), ".."), PathBuf::from("/"));
    }

    #[test]
    fn display_is_relative_or_dot() {
        let cwd = Path::new("/work/apps");
        assert_eq!(display_root(cwd, Path::new("/work/apps")), ".");
        assert_eq!(display_root(cwd, Path::new("/work/apps/repo")), "repo");
        assert_eq!(
            display_root(cwd, Path::new("/elsewhere/repo")),
            "/elsewhere/repo"
        );
    }

    #[test]
    fn token_encoding_matches_encode_uri_component() {
        assert_eq!(encode_uri_component("abc-123_x.y~"), "abc-123_x.y~");
        assert_eq!(encode_uri_component("a b&c=d/e"), "a%20b%26c%3Dd%2Fe");
        assert_eq!(encode_uri_component("ü"), "%C3%BC");
    }

    #[test]
    fn only_the_reference_loopback_literals_count() {
        assert!(is_loopback("127.0.0.1"));
        assert!(is_loopback("::1"));
        assert!(is_loopback("localhost"));
        assert!(!is_loopback("0.0.0.0"));
        assert!(!is_loopback("127.0.0.2"));
    }
}
