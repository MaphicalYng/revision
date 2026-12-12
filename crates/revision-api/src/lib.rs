//! `revision-api` — one dispatch table for every transport.
//!
//! The HTTP adapter ([`http`]) and the desktop custom-protocol adapter both
//! build an [`ApiRequest`] and call [`dispatch`]. Routing, authentication
//! ordering, request validation and error mapping live here and nowhere else,
//! so the two transports cannot drift apart.
//!
//! The module owns no git logic: every business operation is a
//! `revision_core::Core` call, and every error is mapped through
//! `CoreError::status` / `CoreError::api_message`.

pub mod dispatch;
pub mod http;
pub mod request;
pub mod response;
pub mod static_page;

pub use dispatch::{dispatch, ApiDeps, HostActions};
pub use http::{serve, RunningServer, ServeOptions};
pub use request::{ApiContext, ApiRequest, HttpOrigins, OriginPolicy, SecretToken};
pub use response::{security_headers, ApiResponse};

/// Raw request-body ceiling, matching the Node reference (`64 * 1024`).
/// The comparison is strict: exactly 64 KiB is accepted, one byte more is 413.
pub const MAX_BODY_BYTES: usize = 64 * 1024;
