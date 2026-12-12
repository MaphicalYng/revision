//! Public argument parsing.
//!
//! `clap` parses the tokens, but the observable contract is the reference
//! CLI's: `revision: <message>` on stderr, `try "revision --help"`, exit 2,
//! and the same usage/examples text. A compatibility pass runs first so the
//! messages stay identical instead of exposing clap's own wording.

use clap::{Arg, ArgAction, Command};

pub const DEFAULT_HOST: &str = "127.0.0.1";
pub const DEFAULT_PORT: u16 = 4777;

/// Parsed options for one `revision` invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliOptions {
    /// Directory argument exactly as typed; resolved against the cwd later.
    pub dir: String,
    pub host: String,
    pub port: u16,
    /// `false` for `--no-open`.
    pub open: bool,
    /// `None` with `auth_set` means `--no-auth`.
    pub token: Option<String>,
    /// The user explicitly chose `--token` or `--no-auth`.
    pub auth_set: bool,
}

/// A successful parse that may not need to start a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parsed {
    Run(CliOptions),
    Help,
    Version,
}

/// A user-facing argument error (exit code 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CliError {
    pub message: String,
}

impl CliError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Parse `argv` (without the program name).
pub fn parse(argv: &[String]) -> Result<Parsed, CliError> {
    let signals = analyse(argv)?;
    if signals.version {
        return Ok(Parsed::Version);
    }

    let matches = command()
        .try_get_matches_from(std::iter::once("revision".to_string()).chain(argv.iter().cloned()))
        .map_err(|_| CliError::new("invalid arguments"))?;

    if signals.help {
        return Ok(Parsed::Help);
    }

    let port = match matches.get_one::<String>("port") {
        Some(raw) => parse_port(raw)?,
        None => DEFAULT_PORT,
    };
    let host = matches
        .get_one::<String>("host")
        .cloned()
        .unwrap_or_else(|| DEFAULT_HOST.to_string());
    // Authentication is resolved from the raw token order, not from clap's
    // single-occurrence flags: the reference is last-wins, so `--no-auth
    // --token x` still requires `x` while `--token x --no-auth` disables it.
    // Taking the wrong one silently drops authentication.
    let (token, auth_set) = match &signals.auth {
        Some(AuthChoice::Token(value)) => (Some(value.clone()), true),
        Some(AuthChoice::Disabled) => (None, true),
        None => (None, false),
    };

    Ok(Parsed::Run(CliOptions {
        dir: matches
            .get_one::<String>("dir")
            .cloned()
            .unwrap_or_else(|| ".".to_string()),
        host,
        port,
        open: !matches.get_flag("no-open"),
        token,
        auth_set,
    }))
}

/// Usage text shared by `-h/--help`; kept byte-compatible with the reference.
pub fn usage() -> String {
    format!(
        "revision {} — web UI for local git repos

Usage
  revision [dir] [options]

Options
  -p, --port <n>     port (default {}; walks up to +20 if busy)
  --host <ip>        bind address (default {}; use 0.0.0.0 for LAN)
  --token <secret>   access token (default: random token, printed at startup)
  --no-auth          disable token authentication
  --no-open          skip opening the browser
  -v, --version      print version
  -h, --help         show this help

Examples
  revision                     # serve repos under the current directory
  revision ~/code              # serve every repo under ~/code
  revision ~/code/app          # serve that one repo
  revision ~/code --no-auth    # LAN-trusted environments only
",
        version(),
        DEFAULT_PORT,
        DEFAULT_HOST
    )
}

fn command() -> Command {
    Command::new("revision")
        .version(version())
        .disable_help_flag(true)
        .disable_version_flag(true)
        .arg(Arg::new("dir").value_name("dir").num_args(0..=1))
        .arg(
            Arg::new("port")
                .short('p')
                .long("port")
                .value_name("n")
                .num_args(1)
                .allow_hyphen_values(true),
        )
        .arg(
            Arg::new("host")
                .long("host")
                .value_name("ip")
                .num_args(1)
                .allow_hyphen_values(true),
        )
        .arg(
            Arg::new("token")
                .long("token")
                .value_name("secret")
                .num_args(1)
                .allow_hyphen_values(true),
        )
        .arg(
            Arg::new("no-auth")
                .long("no-auth")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("no-open")
                .long("no-open")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("version")
                .short('v')
                .long("version")
                .action(ArgAction::SetTrue),
        )
        .arg(
            Arg::new("help")
                .short('h')
                .long("help")
                .action(ArgAction::SetTrue),
        )
}

/// Compatibility pass over the raw tokens.
///
/// Returns the parsed help/version signals and the final authentication
/// choice; every invalid form is rejected with the reference's message.
/// `--version` short-circuits left to right like the reference
/// (`revision --version --bogus` prints the version, while
/// `revision --bogus --version` fails on the first token).
fn analyse(argv: &[String]) -> Result<Signals, CliError> {
    let mut signals = Signals::default();
    let mut positionals = 0usize;
    let mut index = 0;
    while index < argv.len() {
        let token = argv[index].as_str();
        match token {
            "-v" | "--version" => {
                signals.version = true;
                return Ok(signals);
            }
            "-h" | "--help" => signals.help = true,
            "--no-open" => {}
            "--no-auth" => signals.auth = Some(AuthChoice::Disabled),
            "-p" | "--port" => {
                let Some(raw) = argv.get(index + 1) else {
                    return Err(CliError::new("invalid port: undefined"));
                };
                parse_port(raw)?;
                index += 1;
            }
            "--host" => {
                if argv.get(index + 1).is_none() {
                    return Err(CliError::new("missing value for --host"));
                }
                index += 1;
            }
            "--token" => {
                let Some(raw) = argv.get(index + 1) else {
                    return Err(CliError::new("missing value for --token"));
                };
                if raw.is_empty() {
                    return Err(CliError::new("--token must not be empty"));
                }
                signals.auth = Some(AuthChoice::Token(raw.clone()));
                index += 1;
            }
            other => {
                if let Some(value) = other.strip_prefix("--port=") {
                    parse_port(value)?;
                } else if let Some(value) = other.strip_prefix("--token=") {
                    if value.is_empty() {
                        return Err(CliError::new("--token must not be empty"));
                    }
                    signals.auth = Some(AuthChoice::Token(value.to_string()));
                } else if other.starts_with("--host=") {
                    // `--opt=value` forms are accepted as a superset.
                } else if other.starts_with('-') && other != "-" {
                    return Err(CliError::new(format!("unknown option: {other}")));
                } else {
                    positionals += 1;
                    if positionals > 1 {
                        return Err(CliError::new(format!("unexpected extra argument: {other}")));
                    }
                }
            }
        }
        index += 1;
    }
    Ok(signals)
}

/// The last authentication flag on the command line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum AuthChoice {
    Token(String),
    Disabled,
}

#[derive(Debug, Default)]
struct Signals {
    help: bool,
    version: bool,
    auth: Option<AuthChoice>,
}

/// `parseInt(value, 10)` then the 1..=65535 range check.
fn parse_port(raw: &str) -> Result<u16, CliError> {
    let trimmed = raw.trim_start();
    let (negative, digits) = match trimmed.as_bytes().first() {
        Some(b'-') => (true, &trimmed[1..]),
        Some(b'+') => (false, &trimmed[1..]),
        _ => (false, trimmed),
    };
    let mut value: i128 = 0;
    let mut found = false;
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            break;
        }
        found = true;
        value = value
            .saturating_mul(10)
            .saturating_add(i128::from(byte - b'0'));
    }
    if !found {
        return Err(CliError::new(format!("invalid port: {raw}")));
    }
    if negative {
        value = -value;
    }
    if !(1..=65535).contains(&value) {
        return Err(CliError::new(format!("invalid port: {raw}")));
    }
    Ok(value as u16)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(argv: &[&str]) -> Result<Parsed, CliError> {
        parse(
            &argv
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>(),
        )
    }

    #[test]
    fn defaults_match_the_reference() {
        assert_eq!(
            parse_args(&[]).expect("parse"),
            Parsed::Run(CliOptions {
                dir: ".".to_string(),
                host: "127.0.0.1".to_string(),
                port: 4777,
                open: true,
                token: None,
                auth_set: false,
            })
        );
    }

    #[test]
    fn positional_directory_is_accepted_once() {
        let Parsed::Run(options) = parse_args(&["~/code", "--no-open"]).expect("parse") else {
            panic!("expected run");
        };
        assert_eq!(options.dir, "~/code");
        assert!(!options.open);
        assert!(parse_args(&["a", "b"]).is_err());
    }

    #[test]
    fn port_accepts_parse_int_prefix_and_rejects_out_of_range() {
        let Parsed::Run(options) = parse_args(&["-p", "5000"]).expect("parse") else {
            panic!("expected run");
        };
        assert_eq!(options.port, 5000);
        let Parsed::Run(options) = parse_args(&["--port", "6000abc"]).expect("parse") else {
            panic!("expected run");
        };
        assert_eq!(options.port, 6000);

        for bad in ["0", "65536", "-1", "abc", ""] {
            let error = parse_args(&["--port", bad]).expect_err("invalid port");
            assert_eq!(error.message, format!("invalid port: {bad}"));
        }
        assert_eq!(
            parse_args(&["--port"]).expect_err("missing").message,
            "invalid port: undefined"
        );
    }

    #[test]
    fn auth_flags_are_last_wins_like_the_reference() {
        // `--no-auth` first, `--token` second: the token wins.
        let Parsed::Run(options) =
            parse_args(&["--no-auth", "--token", "<your-token>"]).expect("parse")
        else {
            panic!("expected run");
        };
        assert_eq!(options.token.as_deref(), Some("<your-token>"));
        assert!(options.auth_set);

        // `--token` first, `--no-auth` second: authentication is off.
        let Parsed::Run(options) =
            parse_args(&["--token", "<your-token>", "--no-auth"]).expect("parse")
        else {
            panic!("expected run");
        };
        assert_eq!(options.token, None);
        assert!(options.auth_set);

        // The `--token=` form participates in the same ordering.
        let inline = ["--token", "=", "<your-token>"].concat();
        let Parsed::Run(options) = parse_args(&["--no-auth", inline.as_str()]).expect("parse")
        else {
            panic!("expected run");
        };
        assert_eq!(options.token.as_deref(), Some("<your-token>"));
        let Parsed::Run(options) = parse_args(&[inline.as_str(), "--no-auth"]).expect("parse")
        else {
            panic!("expected run");
        };
        assert_eq!(options.token, None);

        assert_eq!(
            parse_args(&["--token="]).expect_err("empty").message,
            "--token must not be empty"
        );
    }

    #[test]
    fn token_and_no_auth_set_the_auth_flag() {
        let Parsed::Run(options) = parse_args(&["--token", "abc"]).expect("parse") else {
            panic!("expected run");
        };
        assert_eq!(options.token.as_deref(), Some("abc"));
        assert!(options.auth_set);

        let Parsed::Run(options) = parse_args(&["--no-auth"]).expect("parse") else {
            panic!("expected run");
        };
        assert_eq!(options.token, None);
        assert!(options.auth_set);

        assert_eq!(
            parse_args(&["--token", ""]).expect_err("empty").message,
            "--token must not be empty"
        );
        assert_eq!(
            parse_args(&["--token"]).expect_err("missing").message,
            "missing value for --token"
        );
    }

    #[test]
    fn unknown_options_and_missing_host_values_use_reference_wording() {
        assert_eq!(
            parse_args(&["--nope"]).expect_err("unknown").message,
            "unknown option: --nope"
        );
        assert_eq!(
            parse_args(&["--host"]).expect_err("missing").message,
            "missing value for --host"
        );
    }

    #[test]
    fn version_short_circuits_but_help_does_not() {
        assert_eq!(
            parse_args(&["--version", "--nope"]).expect("version"),
            Parsed::Version
        );
        assert!(parse_args(&["--nope", "--version"]).is_err());
        assert_eq!(parse_args(&["--help"]).expect("help"), Parsed::Help);
        assert!(parse_args(&["--help", "--nope"]).is_err());
    }

    #[test]
    fn usage_lists_every_documented_flag_with_defaults() {
        let usage = usage();
        for needle in [
            "Usage",
            "-p, --port <n>",
            "default 4777",
            "127.0.0.1",
            "--token <secret>",
            "--no-auth",
            "--no-open",
            "-v, --version",
            "-h, --help",
            "Examples",
        ] {
            assert!(usage.contains(needle), "usage should mention {needle}");
        }
    }
}
