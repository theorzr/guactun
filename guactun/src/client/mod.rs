//! Talking to a Guacamole server over HTTP: logging in, and the WebSocket tunnel carrying the
//! instructions of a connection.

mod auth;
mod cache;
mod session;
mod tunnel;

pub use cache::TokenCache;
pub use auth::{Credentials, ExpectedField};
pub use session::{Connection, Group, GroupKind, Session, Tree};
pub use tunnel::{ConnectParams, DEFAULT_KEEPALIVE, Target, Tunnel, TunnelReader, TunnelWriter};
