//! macOS "Local Network" permission probe.
//!
//! Since macOS 15 an app must be granted access to private network addresses
//! (RFC1918, link-local, `*.local`). Without the grant the kernel *rejects* the
//! connection instead of dropping packets, which makes the two cases
//! distinguishable in one short connect attempt:
//!
//! - connect ok / refused / reset -> the LAN answered: the grant is in place
//! - host/network unreachable, permission denied -> rejected by the policy
//! - timeout / anything else -> unknown, stay quiet
//!
//! Only the first two are actionable, so `unknown` never prompts the user.

use std::time::Duration;

use async_trait::async_trait;
use tokio::net::TcpStream;
use tokio::time::timeout;

use crate::model::{LocalNetworkProbe, LocalNetworkStatus};

/// Verdict of one connect attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectVerdict {
    Granted,
    Blocked,
    Timeout,
    Unknown,
}

/// Injectable transport so the probe logic is testable without a network.
#[async_trait]
pub trait NetworkProbe: Send + Sync {
    async fn connect(&self, host: &str, port: u16, timeout: Duration) -> ConnectVerdict;
    async fn gateways(&self) -> Vec<String>;
}

/// Real TCP probe plus default-route discovery.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemProbe;

#[async_trait]
impl NetworkProbe for SystemProbe {
    async fn connect(&self, host: &str, port: u16, limit: Duration) -> ConnectVerdict {
        match timeout(limit, TcpStream::connect((host, port))).await {
            Ok(Ok(_stream)) => ConnectVerdict::Granted,
            Ok(Err(error)) => classify_connect_error(&error),
            Err(_) => ConnectVerdict::Timeout,
        }
    }

    async fn gateways(&self) -> Vec<String> {
        if !cfg!(target_os = "macos") {
            return Vec::new();
        }
        let route = run_command("route", &["-n", "get", "default"]).await;
        let netstat = run_command("netstat", &["-rn", "-f", "inet"]).await;
        let mut found = Vec::new();
        if let Some(output) = route {
            if let Some(gateway) = parse_default_gateway(&output) {
                if is_ipv4(&gateway) && is_private_host(&gateway) {
                    found.push(gateway);
                }
            }
        }
        if let Some(output) = netstat {
            found.extend(parse_default_routes(&output));
        }
        deduplicate(found)
    }
}

/// Map one socket error onto the permission verdict it proves.
pub fn classify_connect_error(error: &std::io::Error) -> ConnectVerdict {
    use std::io::ErrorKind;
    match error.kind() {
        ErrorKind::ConnectionRefused
        | ErrorKind::ConnectionReset
        | ErrorKind::ConnectionAborted => ConnectVerdict::Granted,
        ErrorKind::HostUnreachable
        | ErrorKind::NetworkUnreachable
        | ErrorKind::PermissionDenied => ConnectVerdict::Blocked,
        ErrorKind::TimedOut => ConnectVerdict::Timeout,
        _ => ConnectVerdict::Unknown,
    }
}

/// True for RFC1918 / link-local IPv4, private IPv6, and mDNS-style names.
pub fn is_private_host(raw_host: &str) -> bool {
    let lowered = raw_host.trim().to_lowercase();
    let host = lowered.trim_matches(|ch| ch == '[' || ch == ']');
    if host.is_empty() {
        return false;
    }
    if host == "localhost" {
        return true;
    }
    if [".local", ".lan", ".home", ".internal"]
        .iter()
        .any(|suffix| host.ends_with(suffix))
    {
        return true;
    }
    if is_ipv4(host) {
        return host.starts_with("10.")
            || host.starts_with("127.")
            || host.starts_with("192.168.")
            || host.starts_with("169.254.")
            || is_private_172(host);
    }
    if host.contains(':') {
        return is_private_ipv6(host);
    }
    false
}

fn is_private_172(host: &str) -> bool {
    let mut parts = host.split('.');
    if parts.next() != Some("172") {
        return false;
    }
    match parts.next().and_then(|value| value.parse::<u8>().ok()) {
        Some(octet) => (16..=31).contains(&octet),
        None => false,
    }
}

fn is_private_ipv6(host: &str) -> bool {
    if let Some(rest) = host.strip_prefix("fc").or_else(|| host.strip_prefix("fd")) {
        let scope = rest.split(':').next().unwrap_or("");
        return scope.len() <= 2 && scope.chars().all(|ch| ch.is_ascii_hexdigit());
    }
    if let Some(rest) = host
        .strip_prefix("fe8")
        .or_else(|| host.strip_prefix("fe9"))
        .or_else(|| host.strip_prefix("fea"))
        .or_else(|| host.strip_prefix("feb"))
    {
        let scope = rest.split(':').next().unwrap_or("");
        return scope.len() <= 1 && scope.chars().all(|ch| ch.is_ascii_hexdigit());
    }
    false
}

/// Strict dotted-quad shape check (`\d{1,3}` per octet, exactly four parts).
pub fn is_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|part| (1..=3).contains(&part.len()) && part.chars().all(|ch| ch.is_ascii_digit()))
}

struct RemoteParts {
    scheme: Option<String>,
    host: Option<String>,
    port: Option<u16>,
}

fn parse_remote(remote: &str) -> RemoteParts {
    let url = remote.trim();
    if url.is_empty() {
        return RemoteParts {
            scheme: None,
            host: None,
            port: None,
        };
    }

    if let Some((scheme, rest)) = split_scheme(url) {
        let authority = rest.split('/').next().unwrap_or("");
        let authority = authority.rsplit('@').next().unwrap_or(authority);
        let (host, port) = split_host_port(authority);
        return RemoteParts {
            scheme: Some(scheme),
            host,
            port,
        };
    }

    // scp-like shorthand: [user@]host:path
    let without_user = match url.find('@') {
        Some(index) if !url[..index].contains('/') => &url[index + 1..],
        _ => url,
    };
    match without_user.find(':') {
        Some(index) => {
            let host = &without_user[..index];
            if host.is_empty() || host.contains('/') {
                return RemoteParts {
                    scheme: None,
                    host: None,
                    port: None,
                };
            }
            RemoteParts {
                scheme: None,
                host: Some(host.to_string()),
                port: None,
            }
        }
        None => RemoteParts {
            scheme: None,
            host: None,
            port: None,
        },
    }
}

fn split_scheme(url: &str) -> Option<(String, &str)> {
    let index = url.find("://")?;
    let scheme = &url[..index];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '+' | '-' | '.')) {
        return None;
    }
    Some((scheme.to_lowercase(), &url[index + 3..]))
}

fn split_host_port(authority: &str) -> (Option<String>, Option<u16>) {
    if let Some(rest) = authority.strip_prefix('[') {
        // [::1]:22
        return match rest.split_once(']') {
            Some((host, tail)) => (
                Some(host.to_string()),
                tail.strip_prefix(':').and_then(|port| port.parse().ok()),
            ),
            None => (Some(rest.to_string()), None),
        };
    }
    match authority.rsplit_once(':') {
        Some((host, port)) if !host.is_empty() && port.chars().all(|ch| ch.is_ascii_digit()) => {
            (Some(host.to_string()), port.parse().ok())
        }
        _ => {
            let host = authority.to_string();
            if host.is_empty() {
                (None, None)
            } else {
                (Some(host), None)
            }
        }
    }
}

/// Host of a git remote: `scheme://host/path` or the scp-like `user@host:path`.
pub fn remote_host(remote_url: &str) -> Option<String> {
    parse_remote(remote_url).host
}

/// Port a git remote talks to, so the probe tests the same door.
pub fn remote_port(remote_url: &str) -> u16 {
    let parts = parse_remote(remote_url);
    if let Some(port) = parts.port {
        return port;
    }
    match parts.scheme.as_deref() {
        Some("http") => 80,
        Some("https") => 443,
        _ => 22,
    }
}

/// Parse the `gateway:` line of `route -n get default`.
pub fn parse_default_gateway(route_output: &str) -> Option<String> {
    route_output.lines().find_map(|line| {
        let trimmed = line.trim_start();
        let value = trimmed.strip_prefix("gateway:")?;
        value.split_whitespace().next().map(ToString::to_string)
    })
}

/// Parse every `default <gateway>` row of `netstat -rn -f inet`.
///
/// A VPN adds its own default route, so the LAN gateway is not always the
/// primary one; collecting all of them keeps the probe meaningful on tunnelled
/// machines. IPv6 is skipped: a link-local gateway carries a `%en1` zone that a
/// plain TCP connect cannot use.
pub fn parse_default_routes(netstat_output: &str) -> Vec<String> {
    let mut hosts = Vec::new();
    for line in netstat_output.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.first() != Some(&"default") {
            continue;
        }
        let Some(gateway) = fields.get(1) else {
            continue;
        };
        if is_ipv4(gateway) && is_private_host(gateway) {
            hosts.push((*gateway).to_string());
        }
    }
    hosts
}

fn deduplicate(values: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut unique = Vec::new();
    for value in values {
        if seen.insert(value.clone()) {
            unique.push(value);
        }
    }
    unique
}

async fn run_command(program: &str, args: &[&str]) -> Option<String> {
    let output = timeout(
        Duration::from_millis(2000),
        tokio::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !output.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&output.stdout).into_owned())
}

/// What to probe first, and what to fall back to.
#[derive(Debug, Clone, Default)]
pub struct ProbeOptions {
    /// Tried first — normally the git remote that just failed.
    pub targets: Vec<(String, u16)>,
    /// Override the discovered gateways (tests, or an explicit user setting).
    pub fallback_hosts: Option<Vec<String>>,
    /// Per-attempt connect timeout.
    pub timeout: Option<Duration>,
}

const DEFAULT_PROBE_TIMEOUT: Duration = Duration::from_millis(1200);
const FALLBACK_PORTS: [u16; 3] = [445, 22, 80];

/// Walk the candidate addresses until one of them proves the permission state.
pub async fn probe_local_network(
    probe: &dyn NetworkProbe,
    options: ProbeOptions,
) -> LocalNetworkProbe {
    let limit = options.timeout.unwrap_or(DEFAULT_PROBE_TIMEOUT);
    let mut attempts = options.targets.clone();
    let fallback = match options.fallback_hosts {
        Some(hosts) => hosts,
        None => probe.gateways().await,
    };

    // A remote port that is closed answers instantly with ECONNREFUSED, which is
    // itself proof of reachability; only add well-known ports when we have to.
    for host in fallback {
        if attempts.iter().any(|(existing, _)| *existing == host) {
            continue;
        }
        for port in FALLBACK_PORTS {
            attempts.push((host.clone(), port));
        }
    }

    let mut saw_inconclusive = false;
    for (host, port) in &attempts {
        let verdict = probe.connect(host, *port, limit).await;
        let label = format!("{host}:{port}");
        match verdict {
            ConnectVerdict::Granted => {
                return LocalNetworkProbe {
                    status: LocalNetworkStatus::Granted,
                    target: Some(label),
                    detail: "reached".to_string(),
                }
            }
            ConnectVerdict::Blocked => {
                return LocalNetworkProbe {
                    status: LocalNetworkStatus::Blocked,
                    target: Some(label),
                    detail: "host-unreachable".to_string(),
                }
            }
            _ => saw_inconclusive = true,
        }
    }

    if attempts.is_empty() {
        return LocalNetworkProbe {
            status: LocalNetworkStatus::Unknown,
            target: None,
            detail: "no-target".to_string(),
        };
    }
    LocalNetworkProbe {
        status: LocalNetworkStatus::Unknown,
        target: None,
        detail: if saw_inconclusive {
            "timeout"
        } else {
            "no-answer"
        }
        .to_string(),
    }
}

/// Settings deep link for Privacy & Security -> Local Network (macOS 14+).
pub const LOCAL_NETWORK_SETTINGS_URL: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_LocalNetwork";

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    struct ScriptedProbe {
        verdicts: Mutex<Vec<ConnectVerdict>>,
        gateways: Vec<String>,
        seen: Mutex<Vec<String>>,
    }

    impl ScriptedProbe {
        fn new(verdicts: Vec<ConnectVerdict>, gateways: Vec<String>) -> Self {
            Self {
                verdicts: Mutex::new(verdicts),
                gateways,
                seen: Mutex::new(Vec::new()),
            }
        }

        fn seen(&self) -> Vec<String> {
            self.seen.lock().expect("lock").clone()
        }
    }

    #[async_trait]
    impl NetworkProbe for ScriptedProbe {
        async fn connect(&self, host: &str, port: u16, _timeout: Duration) -> ConnectVerdict {
            self.seen
                .lock()
                .expect("lock")
                .push(format!("{host}:{port}"));
            let mut verdicts = self.verdicts.lock().expect("lock");
            if verdicts.is_empty() {
                ConnectVerdict::Unknown
            } else {
                verdicts.remove(0)
            }
        }

        async fn gateways(&self) -> Vec<String> {
            self.gateways.clone()
        }
    }

    #[test]
    fn private_hosts_cover_rfc1918_link_local_and_mdns() {
        for host in [
            "10.0.0.1",
            "127.0.0.1",
            "192.168.1.10",
            "169.254.10.10",
            "172.16.0.1",
            "172.31.255.255",
            "localhost",
            "printer.local",
            "nas.lan",
            "box.home",
            "svc.internal",
            "fd12:3456::1",
            "fc00::1",
            "fe80::1",
        ] {
            assert!(is_private_host(host), "{host} should be private");
        }
    }

    #[test]
    fn public_hosts_are_not_private() {
        for host in [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.0.1",
            "172.32.0.1",
            "192.169.1.1",
            "example.com",
            "github.com",
            "",
            "  ",
        ] {
            assert!(!is_private_host(host), "{host} should not be private");
        }
    }

    #[test]
    fn remote_host_understands_schemes_and_scp_shorthand() {
        assert_eq!(
            remote_host("https://github.com/a/b.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            remote_host("ssh://git@host.example:2222/repo").as_deref(),
            Some("host.example")
        );
        assert_eq!(
            remote_host("git@github.com:a/b.git").as_deref(),
            Some("github.com")
        );
        assert_eq!(
            remote_host("host.example:a/b").as_deref(),
            Some("host.example")
        );
        assert_eq!(remote_host("/local/path/repo.git"), None);
        assert_eq!(remote_host(""), None);
        assert_eq!(remote_host("https://[::1]:8080/x").as_deref(), Some("::1"));
    }

    #[test]
    fn remote_port_defaults_by_scheme() {
        assert_eq!(remote_port("https://example.com/a"), 443);
        assert_eq!(remote_port("http://example.com/a"), 80);
        assert_eq!(remote_port("ssh://host/x"), 22);
        assert_eq!(remote_port("git@host:x"), 22);
        assert_eq!(remote_port("/local/repo.git"), 22);
        assert_eq!(remote_port("ssh://host:2222/x"), 2222);
    }

    #[test]
    fn default_gateway_parsing_ignores_other_lines() {
        let output = "   route to: default\ndestination: default\n      gateway: 192.168.1.1\n    interface: en0\n";
        assert_eq!(
            parse_default_gateway(output).as_deref(),
            Some("192.168.1.1")
        );
        assert_eq!(parse_default_gateway("no gateway here"), None);
    }

    #[test]
    fn default_routes_collect_only_private_ipv4_gateways() {
        let output = "Destination        Gateway            Flags\n\
default            192.168.1.1        UGScg     en0\n\
default            10.8.0.1           UGSc      utun3\n\
default            fe80::1%en0        UGSc      en0\n\
default            8.8.8.8            UGSc      en1\n";
        assert_eq!(
            parse_default_routes(output),
            vec!["192.168.1.1", "10.8.0.1"]
        );
    }

    #[test]
    fn connect_error_classification_matches_the_reference_table() {
        use std::io::{Error, ErrorKind};
        assert_eq!(
            classify_connect_error(&Error::from(ErrorKind::ConnectionRefused)),
            ConnectVerdict::Granted
        );
        assert_eq!(
            classify_connect_error(&Error::from(ErrorKind::ConnectionReset)),
            ConnectVerdict::Granted
        );
        assert_eq!(
            classify_connect_error(&Error::from(ErrorKind::PermissionDenied)),
            ConnectVerdict::Blocked
        );
        assert_eq!(
            classify_connect_error(&Error::from(ErrorKind::TimedOut)),
            ConnectVerdict::Timeout
        );
        assert_eq!(
            classify_connect_error(&Error::other("weird")),
            ConnectVerdict::Unknown
        );
    }

    #[tokio::test]
    async fn probe_reports_granted_for_the_first_reachable_target() {
        let probe = ScriptedProbe::new(vec![ConnectVerdict::Granted], Vec::new());
        let result = probe_local_network(
            &probe,
            ProbeOptions {
                targets: vec![("192.168.1.5".to_string(), 22)],
                ..ProbeOptions::default()
            },
        )
        .await;
        assert_eq!(result.status, LocalNetworkStatus::Granted);
        assert_eq!(result.target.as_deref(), Some("192.168.1.5:22"));
        assert_eq!(result.detail, "reached");
    }

    #[tokio::test]
    async fn probe_reports_blocked_and_stops() {
        let probe = ScriptedProbe::new(
            vec![
                ConnectVerdict::Unknown,
                ConnectVerdict::Blocked,
                ConnectVerdict::Granted,
            ],
            Vec::new(),
        );
        let result = probe_local_network(
            &probe,
            ProbeOptions {
                targets: vec![
                    ("10.0.0.1".to_string(), 22),
                    ("10.0.0.2".to_string(), 445),
                    ("10.0.0.3".to_string(), 80),
                ],
                ..ProbeOptions::default()
            },
        )
        .await;
        assert_eq!(result.status, LocalNetworkStatus::Blocked);
        assert_eq!(result.target.as_deref(), Some("10.0.0.2:445"));
        assert_eq!(result.detail, "host-unreachable");
        assert_eq!(probe.seen().len(), 2);
    }

    #[tokio::test]
    async fn probe_expands_gateways_with_well_known_ports() {
        let probe = ScriptedProbe::new(
            vec![ConnectVerdict::Timeout, ConnectVerdict::Granted],
            Vec::new(),
        );
        let result = probe_local_network(
            &probe,
            ProbeOptions {
                targets: Vec::new(),
                fallback_hosts: Some(vec!["192.168.1.1".to_string()]),
                ..ProbeOptions::default()
            },
        )
        .await;
        assert_eq!(result.status, LocalNetworkStatus::Granted);
        assert_eq!(result.target.as_deref(), Some("192.168.1.1:22"));
        assert_eq!(
            probe.seen(),
            vec!["192.168.1.1:445".to_string(), "192.168.1.1:22".to_string()]
        );
    }

    #[tokio::test]
    async fn probe_reports_no_target_when_nothing_is_configured() {
        let probe = ScriptedProbe::new(Vec::new(), Vec::new());
        let result = probe_local_network(
            &probe,
            ProbeOptions {
                targets: Vec::new(),
                fallback_hosts: Some(Vec::new()),
                ..ProbeOptions::default()
            },
        )
        .await;
        assert_eq!(result.status, LocalNetworkStatus::Unknown);
        assert_eq!(result.target, None);
        assert_eq!(result.detail, "no-target");
    }

    #[tokio::test]
    async fn probe_reports_timeout_detail_when_every_attempt_is_inconclusive() {
        let probe = ScriptedProbe::new(
            vec![ConnectVerdict::Timeout, ConnectVerdict::Unknown],
            Vec::new(),
        );
        let result = probe_local_network(
            &probe,
            ProbeOptions {
                targets: vec![("10.0.0.1".to_string(), 22), ("10.0.0.2".to_string(), 22)],
                ..ProbeOptions::default()
            },
        )
        .await;
        assert_eq!(result.status, LocalNetworkStatus::Unknown);
        assert_eq!(result.detail, "timeout");
    }
}
