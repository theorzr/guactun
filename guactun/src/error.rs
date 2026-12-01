//! The error type of the crate.

use std::io;

use thiserror::Error;

use crate::client::ExpectedField;
use crate::protocol::ParseError;


/// A type alias for a result with the [`Error`] of the crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Everything that can go wrong talking to a Guacamole server.
#[derive(Debug, Error)]
pub enum Error {
    /// A REST request could not be made or its answer could not be read.
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    /// The server refused or failed a request, `kind` being the type it reports, such as
    /// `INVALID_CREDENTIALS`, and empty when it reports none.
    #[error("Server answered {status} ({kind}): {message}")]
    Api { status: u16, kind: String, message: String },
    /// The server needs fields the login did not have, such as the code of a second factor,
    /// or the answer of a single sign-on provider, which the user is sent to with a field
    /// whose `redirect_url` is set. Give them with [`Credentials`](crate::Credentials) and
    /// log in again.
    #[error("The server asks for more credentials: {}", names(.fields))]
    Challenge { fields: Vec<ExpectedField> },
    /// The WebSocket of a tunnel could not be opened, or failed.
    #[error("WebSocket error: {0}")]
    WebSocket(#[from] Box<tokio_tungstenite::tungstenite::Error>),
    /// The server closed the tunnel with an error, `reason` being the status of Guacamole
    /// when the server gives one.
    #[error("Tunnel closed with code {code}: {reason}")]
    Closed { code: u16, reason: String },
    /// The URL of the server is not an HTTP one.
    #[error("Invalid server URL {0:?}")]
    InvalidUrl(String),
    /// The server answered in a way the protocol does not allow.
    #[error("Unexpected answer of the server: {0}")]
    Protocol(&'static str),
    /// What the server sent is not made of instructions.
    #[error("Invalid instruction: {0}")]
    Parse(#[from] ParseError),
    /// The TLS configuration could not be built.
    #[error("TLS error: {0}")]
    Tls(#[from] rustls::Error),
    /// A file could not be read or written.
    #[error("I/O error: {0}")]
    Io(#[from] io::Error),
}

impl From<tokio_tungstenite::tungstenite::Error> for Error {
    fn from(err: tokio_tungstenite::tungstenite::Error) -> Self {
        Self::WebSocket(Box::new(err))
    }
}

/// The names of fields, for a message.
fn names(fields: &[ExpectedField]) -> String {
    let names: Vec<&str> = fields.iter().map(|field| field.name.as_str()).collect();
    names.join(", ")
}

impl Error {

    /// Return true if the server rejected the credentials it was given.
    pub fn is_invalid_credentials(&self) -> bool {
        matches!(self, Self::Api { kind, .. } if kind == "INVALID_CREDENTIALS")
    }

    /// Return true if the token of the session is no longer known to the server, which
    /// happens once it expired or was closed.
    pub fn is_unauthorized(&self) -> bool {
        matches!(self, Self::Api { status: 401 | 403 | 404, .. })
    }

}
