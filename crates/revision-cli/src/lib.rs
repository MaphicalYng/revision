//! Command-line front ends for `revision`.
//!
//! Two binaries share this library:
//!
//! - `revision` — the public CLI. Its flags, output, warnings and exit codes
//!   are the documented contract carried over from the Node reference.
//! - `revision-internal` — the host-application entry point (desktop shells
//!   spawn it). It binds, then prints a `NODE_LISTENING=<token>` handshake on
//!   stdout so the parent can build its URL.
//!
//! Neither binary contains git logic; both call `revision-api` which calls
//! `revision-core`.

pub mod args;
pub mod browser;
pub mod serve;
