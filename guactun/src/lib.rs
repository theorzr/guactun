//! A client of the Apache Guacamole protocol, for a server reachable over HTTP.
//!
//! The crate is layered, each layer being a module of its own:
//!
//! - [`protocol`] knows nothing of the network: the [`Instruction`](protocol::Instruction)s,
//!   the [`Parser`](protocol::Parser) reading them from bytes, and the
//!   [`Streams`](protocol::Streams) a server opens.
//! - [`display`] follows the drawing instructions of a connection and keeps its picture.
//! - [`client`] logs in to the REST API of the server with a [`Session`](client::Session), and
//!   opens a [`Tunnel`](client::Tunnel) to a connection of it.
//! - [`terminal`] types into a terminal connection and reads what it prints as text.

pub mod protocol;
pub mod display;
pub mod client;
pub mod terminal;
pub mod error;
