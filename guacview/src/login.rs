//! Logging in, by whichever way the user chooses, and remembering the token so that the next
//! run does not ask again.
//!
//! The username given on the command line selects the way: a name asks for a password, `_`
//! for an authentication token obtained another way, and `-` is a single sign-on, where the
//! server tells the user where to sign in and the URL they end up on is pasted back.
//!
//! A token that worked is kept by a `TokenCache`, in `~/.cache/guactun/tokens.json` unless
//! `XDG_CACHE_HOME` says otherwise, with one entry per server and username: deleting the file
//! logs out of every server. `GUACTUN_NO_CACHE` disables it altogether.

use std::io::{self, Write};
use std::env;

use guactun::client::{Credentials, Session, TokenCache, Tree};
use guactun::error::{Error, Result};


/// Log in, and get the connections the user has, in their groups, which also proves the login works.
pub async fn login(url: &str, username: &str) -> Result<(Session, Vec<Tree>)> {

    let cache = match env::var_os("GUACTUN_NO_CACHE") {
        Some(_) => None,
        None => TokenCache::default_location(),
    };

    if let Some(cache) = &cache {
        if let Some(session) = cache.resume(url, username).await? {
            let data_sources = session.data_sources().join(", ");
            eprintln!("Logged in with the saved token, data sources: {data_sources}");
            let trees = session.connection_trees().await?;
            return Ok((session, trees));
        }
    }

    let session = match username {
        "_" => login_with_token(url)?,
        "-" => login_with_challenges(url, Credentials::new()).await?,
        _ => {
            let password = match env::var("GUACTUN_PASSWORD") {
                Ok(password) => password,
                Err(_) => rpassword::prompt_password(format!("Password for {username}: "))?,
            };
            login_with_challenges(url, Credentials::password(username, &password)).await?
        }
    };

    // A token that was typed is not checked until now, and is not worth keeping if it is wrong.
    let trees = session.connection_trees().await?;
    eprintln!("Logged in, data sources: {}", session.data_sources().join(", "));

    if let Some(cache) = &cache {
        if let Err(err) = cache.store(url, username, &session).await {
            eprintln!("The token could not be saved to {}: {err}", cache.path().display());
        }
    }

    Ok((session, trees))

}

/// Use a token the user already has.
fn login_with_token(url: &str) -> Result<Session> {

    let token = match env::var("GUACTUN_TOKEN") {
        Ok(token) => token,
        Err(_) => rpassword::prompt_password("Authentication token: ")?,
    };

    let data_sources = match env::var("GUACTUN_DATA_SOURCES") {
        Ok(data_sources) => data_sources,
        Err(_) => prompt("Data sources, separated by commas: ")?,
    };

    let data_sources: Vec<&str> = data_sources
        .split(',')
        .map(str::trim)
        .filter(|source| !source.is_empty())
        .collect();

    Session::from_token(url, token.trim(), &data_sources)

}

/// Log in, answering what the server asks for until it lets the user in: a second factor is
/// typed, and a single sign-on is done in a browser, whose last URL is pasted back.
async fn login_with_challenges(url: &str, mut credentials: Credentials) -> Result<Session> {
    loop {

        let result = Session::login_with(url, &credentials).await;
        let fields = match result {
            Err(Error::Challenge { fields }) => fields,
            result => return result,
        };

        let missing: Vec<_> = fields.iter().filter(|field| !credentials.has(&field.name)).collect();
        for field in missing {
            match &field.redirect_url {
                Some(redirect_url) => {
                    eprintln!("Sign in at:\n\n  {redirect_url}\n");
                    let callback = prompt("Paste the URL you end up on: ")?;
                    credentials.merge(Credentials::from_callback_url(&callback));
                }
                None if field.is_secret() => {
                    let value = rpassword::prompt_password(format!("{}: ", field.name))?;
                    credentials.set(&field.name, &value);
                }
                None => {
                    let value = prompt(&format!("{}: ", field.name))?;
                    credentials.set(&field.name, value.trim());
                }
            }
        }

        // A provider that handed back nothing the server wanted would be asked again forever.
        if fields.iter().all(|field| !credentials.has(&field.name)) {
            return Err(Error::Challenge { fields });
        }

    }
}

/// Ask for a line of text.
fn prompt(message: &str) -> Result<String> {
    eprint!("{message}");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}
