//! `revision-internal` — host-application entry point.
//!
//! A desktop shell spawns this binary with a fixed root and port 0, reads the
//! `NODE_LISTENING=<token>` / `NODE_PORT=<port>` handshake from stdout, and
//! loads `http://127.0.0.1:<port>/?token=<token>`. Port 0 is explicitly
//! supported here (the public CLI keeps its documented 1..=65535 range).
//!
//! `--quiet` suppresses access logs; the handshake always stays on stdout
//! because it is the parent/child contract, not a log line.

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};
use revision_cli::serve;

#[derive(Parser)]
#[command(
    name = "revision-internal",
    version,
    about = "Internal service entry point spawned by revision host applications"
)]
struct Internal {
    #[command(subcommand)]
    command: InternalCommand,
}

#[derive(Subcommand)]
enum InternalCommand {
    /// Serve the revision API for a host application (no browser is opened).
    Serve(ServeArgs),
}

#[derive(Args)]
struct ServeArgs {
    /// Directory whose repositories are served.
    #[arg(long, value_name = "path")]
    root: PathBuf,
    /// Port to bind; 0 asks the OS and reports the real port.
    #[arg(long, default_value_t = 0, value_name = "n")]
    port: u16,
    /// Bind address.
    #[arg(long, default_value = "127.0.0.1", value_name = "ip")]
    host: String,
    /// Suppress access logs (the stdout handshake remains).
    #[arg(long)]
    quiet: bool,
}

fn main() -> ExitCode {
    let internal = Internal::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            eprintln!("revision-internal: {error}");
            return ExitCode::from(1);
        }
    };

    let result = match internal.command {
        InternalCommand::Serve(args) => runtime.block_on(async move {
            let server = serve::start_internal(args.root, args.host, args.port, args.quiet).await?;
            serve::wait_for_shutdown().await;
            server.shutdown().await;
            Ok::<(), String>(())
        }),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("revision-internal: {message}");
            ExitCode::from(1)
        }
    }
}
