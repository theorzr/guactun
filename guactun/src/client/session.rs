//! The REST API of the server: logging in, and what a user can reach.

use std::collections::{BTreeMap, HashMap};
use std::time::Duration;
use std::sync::Arc;

use rustls_platform_verifier::BuilderVerifierExt;
use rustls::{ClientConfig, crypto};
use serde::Deserialize;

use crate::error::{Error, Result};

use super::auth::{Credentials, ExpectedField};
use super::tunnel::{ConnectParams, Tunnel};


/// A login on a Guacamole server, whose token every other request carries.
///
/// The session owns the connection pool of its HTTP client, and the TLS configuration the
/// tunnels it opens share with it. The certificates of a secure server are checked against
/// the trust store of the platform.
pub struct Session {
    client: reqwest::Client,
    tls: Arc<ClientConfig>,
    /// The URL of the web application, without a trailing slash.
    base: String,
    token: String,
    username: String,
    data_source: String,
    data_sources: Vec<String>,
}

#[derive(Deserialize)]
struct TokenAnswer {
    #[serde(rename = "authToken")]
    token: String,
    username: String,
    #[serde(rename = "dataSource")]
    data_source: String,
    #[serde(rename = "availableDataSources", default)]
    data_sources: Vec<String>,
}

#[derive(Deserialize)]
struct ErrorAnswer {
    message: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    expected: Vec<ExpectedField>,
}

/// A connection of the server a user can open, as the server lists it.
#[derive(Debug, Clone, Deserialize)]
pub struct Connection {
    pub identifier: String,
    pub name: String,
    #[serde(rename = "parentIdentifier")]
    pub parent_identifier: Option<String>,
    pub protocol: String,
    #[serde(rename = "activeConnections", default)]
    pub active_connections: u32,
    /// The data source the connection was listed in, which a tunnel to it must be opened with,
    /// see [`ConnectParams::data_source`]. The server does not send it.
    #[serde(skip)]
    pub data_source: String,
}

/// A protocol of the server, as its schema describes it.
#[derive(Debug, Deserialize)]
struct Protocol {
    #[serde(rename = "connectionForms", default)]
    forms: Vec<Form>,
}

/// A section of the parameters of a protocol, such as the network or the display.
#[derive(Debug, Deserialize)]
struct Form {
    #[serde(default)]
    fields: Vec<Field>,
}

#[derive(Debug, Deserialize)]
struct Field {
    name: String,
}

/// What a group of connections is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum GroupKind {
    /// A folder, which only holds what is in it.
    Organizational,
    /// A set of connections to one service, of which the server picks one when it is opened.
    Balancing,
    /// A kind this client does not know.
    #[serde(other)]
    Other,
}

/// A group of connections, the category the web interface shows them under, with what it
/// holds.
#[derive(Debug, Clone, Deserialize)]
pub struct Group {
    pub identifier: String,
    pub name: String,
    #[serde(rename = "type")]
    pub kind: GroupKind,
    /// The groups inside this one.
    #[serde(rename = "childConnectionGroups", default)]
    pub groups: Vec<Group>,
    /// The connections directly inside this group.
    #[serde(rename = "childConnections", default)]
    pub connections: Vec<Connection>,
}

impl Group {

    /// Record the data source of the connections of the group, and of the groups inside it.
    fn assign_data_source(&mut self, data_source: &str) {

        for connection in &mut self.connections {
            connection.data_source = data_source.to_owned();
        }

        for group in &mut self.groups {
            group.assign_data_source(data_source);
        }

    }

}

/// The connections of one data source, organized in groups as the server has them.
#[derive(Debug, Clone)]
pub struct Tree {
    pub data_source: String,
    /// The group everything of the data source is in, whose name is `ROOT`.
    pub root: Group,
}

impl Session {

    /// Log in with a username and a password to the server at the given URL, the one of its
    /// web application, such as `https://host/guacamole`.
    pub async fn login(base_url: &str, username: &str, password: &str) -> Result<Self> {
        Self::login_with(base_url, &Credentials::password(username, password)).await
    }

    /// Log in with any fields, which is what a single sign-on or a second factor needs.
    ///
    /// When the server needs a field it was not given, this fails with [`Error::Challenge`],
    /// which says which fields to add. A field sending the user to a provider has a
    /// `redirect_url`, and what the provider hands back is read by
    /// [`Credentials::from_callback_url`]. Logging in with no field at all is a way to ask
    /// the server what it wants. A rejected login stays an [`Error::Api`], whose
    /// [`is_invalid_credentials`](Error::is_invalid_credentials) tells so.
    pub async fn login_with(base_url: &str, credentials: &Credentials) -> Result<Self> {

        let base = checked_base(base_url)?;
        let (client, tls) = new_client()?;

        let request = client.post(format!("{base}/api/tokens")).form(credentials.fields());
        let response = check(request.send().await?, Some(credentials)).await?;
        let answer = response.json::<TokenAnswer>().await?;

        Ok(Self {
            client,
            tls,
            base,
            token: answer.token,
            username: answer.username,
            data_source: answer.data_source,
            data_sources: answer.data_sources,
        })

    }

    /// Use a token obtained another way, with the data sources it gives access to, the first
    /// being the one that authenticated it, such as `availableDataSources` in the answer of the
    /// server to a login. Nothing is asked to the server: a token it does not know makes the
    /// first request fail, and the name of the user is not known, [`username`](Self::username)
    /// being empty.
    pub fn from_token(base_url: &str, token: &str, data_sources: &[&str]) -> Result<Self> {

        let Some(data_source) = data_sources.first() else {
            return Err(Error::Protocol("A token needs at least one data source"));
        };

        let base = checked_base(base_url)?;
        let (client, tls) = new_client()?;

        Ok(Self {
            client,
            tls,
            base,
            token: token.to_owned(),
            username: String::new(),
            data_source: (*data_source).to_owned(),
            data_sources: data_sources.iter().map(|&source| source.to_owned()).collect(),
        })

    }

    /// Return the token of the session.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// Return the name of the user, which is empty for a session made from a token.
    pub fn username(&self) -> &str {
        &self.username
    }

    /// Return the data source that authenticated the user. A single sign-on provider, such as
    /// `openid`, only authenticates: its connections are in the other data sources, see
    /// [`data_sources`](Self::data_sources).
    pub fn data_source(&self) -> &str {
        &self.data_source
    }

    /// Return every data source the user has access to, the one that authenticated them first.
    pub fn data_sources(&self) -> &[String] {
        &self.data_sources
    }

    /// List the connections of every data source of the session. A data source that holds no
    /// connections, such as a single sign-on provider, is left out.
    pub async fn connections(&self) -> Result<Vec<Connection>> {

        let mut all = Vec::new();

        for data_source in &self.data_sources {
            let listing = self.connections_in(data_source).await;
            match listing {
                Ok(connections) => all.extend(connections),
                Err(Error::Api { status: 404, .. }) => {}
                Err(err) => return Err(err),
            }
        }

        Ok(all)

    }

    /// List the connections of a data source.
    pub async fn connections_in(&self, data_source: &str) -> Result<Vec<Connection>> {

        let mut url = String::with_capacity(self.base.len() + 64);
        url.push_str(&self.base);
        url.push_str("/api/session/data/");
        push_encoded(&mut url, data_source);
        url.push_str("/connections");

        let request = self.client.get(url).query(&[("token", &self.token)]);
        let response = check(request.send().await?, None).await?;
        let connections = response.json::<HashMap<String, Connection>>().await?;

        Ok(connections.into_values().map(|mut connection| {
            connection.data_source = data_source.to_owned();
            connection
        }).collect())

    }

    /// Get the groups and connections of every data source of the session. A data source that
    /// holds none, such as a single sign-on provider, is left out.
    pub async fn connection_trees(&self) -> Result<Vec<Tree>> {

        let mut all = Vec::new();

        for data_source in &self.data_sources {
            let tree = self.connection_tree_in(data_source).await;
            match tree {
                Ok(root) => all.push(Tree { data_source: data_source.clone(), root }),
                Err(Error::Api { status: 404, .. }) => {}
                Err(err) => return Err(err),
            }
        }

        Ok(all)

    }

    /// Get the root group of a data source, with everything in it.
    pub async fn connection_tree_in(&self, data_source: &str) -> Result<Group> {

        let mut url = String::with_capacity(self.base.len() + 80);
        url.push_str(&self.base);
        url.push_str("/api/session/data/");
        push_encoded(&mut url, data_source);
        url.push_str("/connectionGroups/ROOT/tree");

        let request = self.client.get(url).query(&[("token", &self.token)]);
        let response = check(request.send().await?, None).await?;
        let mut root = response.json::<Group>().await?;
        root.assign_data_source(data_source);

        Ok(root)

    }

    /// Get the parameters a connection is configured with, such as `hostname`, `enable-drive`
    /// or `static-channels`, by name. The server only gives them to a user allowed to edit the
    /// connection, and answers 403 otherwise. Secrets such as `password` are part of them.
    pub async fn get_connection_parameters(
        &self,
        data_source: &str,
        identifier: &str,
    ) -> Result<BTreeMap<String, String>> {

        let mut url = String::with_capacity(self.base.len() + 96);
        url.push_str(&self.base);
        url.push_str("/api/session/data/");
        push_encoded(&mut url, data_source);
        url.push_str("/connections/");
        push_encoded(&mut url, identifier);
        url.push_str("/parameters");

        let request = self.client.get(url).query(&[("token", &self.token)]);
        let response = check(request.send().await?, None).await?;

        Ok(response.json::<BTreeMap<String, String>>().await?)

    }

    /// List the names of the parameters a protocol accepts, such as `enable-drive`, in the
    /// order the server groups them. Unlike [`get_connection_parameters`], this tells what a
    /// connection of that protocol can be configured with, not what it is, and is open to every
    /// user.
    ///
    /// [`get_connection_parameters`]: Self::get_connection_parameters
    pub async fn list_protocol_parameters(
        &self,
        data_source: &str,
        protocol: &str,
    ) -> Result<Vec<String>> {

        let mut url = String::with_capacity(self.base.len() + 96);
        url.push_str(&self.base);
        url.push_str("/api/session/data/");
        push_encoded(&mut url, data_source);
        url.push_str("/schema/protocols");

        let request = self.client.get(url).query(&[("token", &self.token)]);
        let response = check(request.send().await?, None).await?;
        let mut protocols = response.json::<HashMap<String, Protocol>>().await?;

        let Some(found) = protocols.remove(protocol) else {
            return Err(Error::Protocol("The server does not know the protocol of the connection"));
        };

        let fields = found.forms.into_iter().flat_map(|form| form.fields);
        Ok(fields.map(|field| field.name).collect())

    }

    /// Open a tunnel to a connection of the server.
    pub async fn connect(&self, params: &ConnectParams<'_>) -> Result<Tunnel> {
        Tunnel::connect(&self.base, &self.token, &self.data_source, params, &self.tls).await
    }

    /// Log out, which invalidates the token for the server, and with it the tunnels.
    pub async fn logout(self) -> Result<()> {

        let mut url = String::with_capacity(self.base.len() + 64);
        url.push_str(&self.base);
        url.push_str("/api/session/tokens/");
        push_encoded(&mut url, &self.token);

        check(self.client.delete(url).send().await?, None).await?;
        Ok(())

    }

}

/// Return the base URL without its trailing slash, if it is an HTTP one.
fn checked_base(base_url: &str) -> Result<String> {

    let base = base_url.trim_end_matches('/');
    if base.starts_with("http://") || base.starts_with("https://") {
        return Ok(base.to_owned());
    }

    Err(Error::InvalidUrl(base.to_owned()))

}

/// Build the HTTP client of a session, and the TLS configuration it shares with its tunnels.
fn new_client() -> Result<(reqwest::Client, Arc<ClientConfig>)> {

    let tls = Arc::new(tls_config()?);

    let client = reqwest::Client::builder()
        .use_preconfigured_tls(ClientConfig::clone(&tls))
        .connect_timeout(Duration::from_secs(10))
        .build()?;

    Ok((client, tls))

}

/// Build the TLS configuration of the crate: the ring provider, and the certificate
/// verification of the platform.
fn tls_config() -> Result<ClientConfig> {
    let provider = Arc::new(crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(config)
}

/// Return the response if the server succeeded, or the error it reports.
///
/// For a login, the credentials that were sent tell a challenge from a rejection: the server
/// lists the fields it expects in both cases, but only asks for more when one of them was
/// not given.
async fn check(
    response: reqwest::Response,
    sent: Option<&Credentials>,
) -> Result<reqwest::Response> {

    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }

    // The server reports its errors as JSON, but a proxy in front of it may not.
    let answer = response.json::<ErrorAnswer>().await.ok();
    let Some(answer) = answer else {
        return Err(Error::Api {
            status: status.as_u16(),
            kind: String::new(),
            message: status.to_string(),
        });
    };

    if let Some(sent) = sent {
        if answer.expected.iter().any(|field| !sent.has(&field.name)) {
            return Err(Error::Challenge { fields: answer.expected });
        }
    }

    Err(Error::Api {
        status: status.as_u16(),
        kind: answer.kind.unwrap_or_default(),
        message: answer.message.unwrap_or_else(|| status.to_string()),
    })

}

/// Append a text to a URL, percent-encoding everything that is not unreserved.
pub fn push_encoded(url: &mut String, text: &str) {

    const HEX: &[u8; 16] = b"0123456789ABCDEF";

    for &byte in text.as_bytes() {
        match byte {
            b'A'..=b'Z' |
            b'a'..=b'z' |
            b'0'..=b'9' |
            b'-' |
            b'.' |
            b'_' |
            b'~' => {
                url.push(char::from(byte));
            }
            _ => {
                url.push('%');
                url.push(char::from(HEX[usize::from(byte >> 4)]));
                url.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
    }

}
