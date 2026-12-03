//! The authentication of a login: the fields a server accepts, and the ones it asks for.
//!
//! A login is a set of named fields, which `POST /api/tokens` takes whatever the
//! authentication it is for: `username` and `password` for the database or LDAP, `id_token`
//! for OpenID Connect, `state` for SAML, `ticket` for CAS, and the code of a second factor.
//! When the server needs a field it was not given, it says which ones, and for the single
//! sign-on ones where the user is to be sent: see [`ExpectedField`].

use std::fmt::{self, Debug};

use serde::Deserialize;


/// The fields of a login, to be sent as they are. The values are secrets, which `Debug` does
/// not print.
#[derive(Clone, Default)]
pub struct Credentials {
    fields: Vec<(String, String)>,
}

impl Credentials {

    /// No field, to find out what the server asks for.
    pub fn new() -> Self {
        Self::default()
    }

    /// The `username` and the `password` fields.
    pub fn password(username: &str, password: &str) -> Self {
        Self::new()
            .with_field("username", username)
            .with_field("password", password)
    }

    /// Read the fields a single sign-on provider handed back, from the URL the browser
    /// ended on after it: the parameters of its query and of its fragment, such as
    /// `id_token` for OpenID Connect, `state` for SAML or `ticket` for CAS.
    pub fn from_callback_url(url: &str) -> Self {

        let mut credentials = Self::new();

        // The fields follow the first `?` or `#`, and a fragment can hold a route, itself
        // followed by a query.
        let Some(start) = url.find(['?', '#']) else { return credentials };

        for part in url[start + 1..].split(['&', '#', '?']) {
            if let Some((name, value)) = part.split_once('=') {
                credentials.set(&decode(name), &decode(value));
            }
        }

        credentials

    }

    /// Add a field, which replaces the one of the same name.
    pub fn with_field(mut self, name: &str, value: &str) -> Self {
        self.set(name, value);
        self
    }

    /// Set a field, replacing the one of the same name.
    pub fn set(&mut self, name: &str, value: &str) {
        let field = self.fields.iter_mut().find(|(field, _)| field == name);
        match field {
            Some((_, current)) => value.clone_into(current),
            None => self.fields.push((name.to_owned(), value.to_owned())),
        }
    }

    /// Set every field of other credentials, which replace those of the same name.
    pub fn merge(&mut self, other: Credentials) {
        for (name, value) in other.fields {
            self.set(&name, &value);
        }
    }

    /// Return true if a field of that name is set.
    pub fn has(&self, name: &str) -> bool {
        self.value(name).is_some()
    }

    /// Return the value of a field.
    pub fn value(&self, name: &str) -> Option<&str> {
        let field = self.fields.iter().find(|(field, _)| field == name);
        field.map(|(_, value)| value.as_str())
    }

    pub(crate) fn fields(&self) -> &[(String, String)] {
        &self.fields
    }

}

impl Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.fields.iter().map(|(name, _)| name)).finish()
    }
}

/// A field the server asks for, when what it was given does not let a user in.
#[derive(Debug, Clone, Deserialize)]
pub struct ExpectedField {
    pub name: String,
    /// The kind of the field, as the server names it: `USERNAME`, `PASSWORD`, `TEXT`,
    /// `REDIRECT`, and so on.
    #[serde(rename = "type", default)]
    pub kind: String,
    /// For a `REDIRECT` field, where the user is to be sent to sign in: they come back to the
    /// server with the field filled, in the URL they end up on, see
    /// [`Credentials::from_callback_url`].
    #[serde(rename = "redirectUrl", default)]
    pub redirect_url: Option<String>,
    #[serde(default)]
    pub options: Vec<String>,
}

impl ExpectedField {

    /// Return true for a field that sends the user to a provider to sign in.
    pub fn is_redirect(&self) -> bool {
        self.kind == "REDIRECT"
    }

    /// Return true for a field whose value is not to be shown as it is typed.
    pub fn is_secret(&self) -> bool {
        self.kind == "PASSWORD"
    }

}

/// Decode a percent-encoded component: `%XX` is a byte. A provider's redirect URL is not a
/// submitted form, so unlike a query string, a literal `+` stays as it is, rather than
/// becoming a space: a provider that does not bother encoding the `+` of a base64 token would
/// otherwise have it corrupted.
fn decode(text: &str) -> String {

    /// The value of a hexadecimal digit.
    fn hex(byte: u8) -> Option<u8> {
        char::from(byte).to_digit(16).map(|digit| digit as u8)
    }

    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;

    while i < bytes.len() {
        match bytes[i] {
            b'%' if i + 2 < bytes.len() => match (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                (Some(high), Some(low)) => {
                    out.push(high << 4 | low);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            byte => out.push(byte),
        }
        i += 1;
    }

    String::from_utf8_lossy(&out).into_owned()

}
