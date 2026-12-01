//! A file remembering the tokens of the sessions, so that a login is not asked again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::io::Write as _;
use std::{env, fs};

use serde::{Deserialize, Serialize};

use crate::error::Result;

use super::session::Session;


/// A file keeping the tokens of sessions, one for each server and account, which a later run
/// of the program resumes instead of logging in again.
///
/// The file is readable by its owner alone, since a token is a secret: it gives access to
/// everything the user can reach until the server expires it. An entry is checked against the
/// server before it is used, and forgotten once the server rejects it.
///
/// The file is read and written whole, on a thread meant for blocking, which is cheap since it
/// holds a few entries. Nothing here protects two processes writing it at once, the last one
/// winning. A file that cannot be read as what it should be is treated as empty.
#[derive(Debug, Clone)]
pub struct TokenCache {
    path: PathBuf,
}

/// What is kept of a session: the token, and the data sources it gives access to.
#[derive(Serialize, Deserialize)]
struct Entry {
    token: String,
    data_sources: Vec<String>,
}

impl TokenCache {

    /// A cache in the file at the given path, which is created when something is stored.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The cache of the user: `$XDG_CACHE_HOME/guactun/tokens.json`, or the same in
    /// `~/.cache` when it is not set. Returns `None` if neither is known.
    pub fn default_location() -> Option<Self> {

        let base = match env::var_os("XDG_CACHE_HOME") {
            Some(dir) if !dir.is_empty() => PathBuf::from(dir),
            _ => PathBuf::from(env::var_os("HOME")?).join(".cache"),
        };

        Some(Self::new(base.join("guactun").join("tokens.json")))

    }

    /// Return the path of the file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Resume the session kept for an account of the server, or return `None` if there is
    /// none, or if the server no longer accepts its token, which is then forgotten. The
    /// account is any name the program chooses to tell its logins apart.
    ///
    /// The server is asked for the connections of the session, which is what proves it is
    /// valid. Any other failure, such as a server that cannot be reached, is returned and
    /// leaves the entry in place.
    pub async fn resume(&self, base_url: &str, account: &str) -> Result<Option<Session>> {

        let path = self.path.clone();
        let mut entries = blocking(move || Ok(read_entries(&path))).await?;

        let Some(entry) = entries.remove(&key(base_url, account)) else {
            return Ok(None);
        };

        let data_sources: Vec<&str> = entry.data_sources.iter().map(String::as_str).collect();
        let session = Session::from_token(base_url, &entry.token, &data_sources)?;

        let listing = session.connections().await;
        match listing {
            Ok(_) => Ok(Some(session)),
            Err(err) if err.is_unauthorized() => {
                self.forget(base_url, account).await?;
                Ok(None)
            }
            Err(err) => Err(err),
        }

    }

    /// Keep the token of a session for an account of the server, replacing the one kept.
    pub async fn store(&self, base_url: &str, account: &str, session: &Session) -> Result<()> {

        let key = key(base_url, account);
        let entry = Entry {
            token: session.token().to_owned(),
            data_sources: session.data_sources().to_vec(),
        };

        self.update(move |entries| {
            entries.insert(key, entry);
            true
        }).await

    }

    /// Forget what is kept for an account of the server, if anything.
    pub async fn forget(&self, base_url: &str, account: &str) -> Result<()> {
        let key = key(base_url, account);
        self.update(move |entries| entries.remove(&key).is_some()).await
    }

    /// Read the file, let `change` modify what it holds, and write it back if `change` says
    /// it did modify it. This is done on a thread meant for blocking, not on the one of the
    /// caller.
    async fn update(
        &self,
        change: impl FnOnce(&mut BTreeMap<String, Entry>) -> bool + Send + 'static,
    ) -> Result<()> {

        let path = self.path.clone();

        blocking(move || {
            let mut entries = read_entries(&path);
            if change(&mut entries) {
                write_entries(&path, &entries)?;
            }
            Ok(())
        }).await

    }

}

/// Run what blocks, such as the access to a file, on a thread of the runtime meant for it.
async fn blocking<T>(work: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T>
where
    T: Send + 'static,
{
    let joined = tokio::task::spawn_blocking(work).await;
    match joined {
        Ok(result) => result,
        Err(err) => Err(std::io::Error::other(err).into()),
    }
}

/// Read the entries of a file, which is none when it is missing or not what it should be.
fn read_entries(path: &Path) -> BTreeMap<String, Entry> {
    let text = fs::read_to_string(path).unwrap_or_default();
    serde_json::from_str(&text).unwrap_or_default()
}

/// Write the entries to a file, creating it and its directory where only its owner can read.
fn write_entries(path: &Path, entries: &BTreeMap<String, Entry>) -> Result<()> {

    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};

    if let Some(dir) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        builder.mode(0o700);
        builder.create(dir)?;
    }

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);

    let text = serde_json::to_string_pretty(entries).map_err(std::io::Error::other)?;
    options.open(path)?.write_all(text.as_bytes())?;
    Ok(())

}

/// The name an entry is kept under, which tells the servers and the accounts apart.
fn key(base_url: &str, account: &str) -> String {
    format!("{} {account}", base_url.trim_end_matches('/'))
}
