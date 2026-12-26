//! OAuth sign-in for an installed app, shared by the providers: the browser opens the provider's consent page,
//! the provider redirects back to a one-shot listener on 127.0.0.1, and the code is exchanged with PKCE (no
//! client secret needed). Access tokens are refreshed from the stored refresh token; a provider that hands out a
//! new refresh token each time (Microsoft) has it stored again.

use crate::credentials::Credential;
use anyhow::{Context, Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use hearthsync_core::errors::{ErrorKind, StorageError};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// One provider's OAuth settings.
pub struct OAuth {
    pub name: &'static str,
    pub auth_uri: &'static str,
    pub token_uri: &'static str,
    pub client_id: &'static str,
    pub scope: Option<&'static str>,
    /// Extra query parameters for the consent page (e.g. Dropbox's token_access_type=offline).
    pub extra: &'static [(&'static str, &'static str)],
    /// The redirect's host as registered with the provider ("localhost" or "127.0.0.1").
    pub redirect_host: &'static str,
    /// A fixed port when the provider wants the exact redirect URI registered (Dropbox); any free port otherwise.
    pub fixed_port: Option<u16>,
    /// Whether the redirect URI ends with "/" (it has to match what's registered exactly).
    pub trailing_slash: bool,
    pub credential: Credential,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: Option<u64>,
    refresh_token: Option<String>,
}

fn random_token(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

impl OAuth {
    pub fn signed_in(&self) -> bool {
        self.credential.exists()
    }

    pub fn sign_out(&self) -> Result<()> {
        self.credential.delete()
    }

    /// Runs the browser sign-in and stores the refresh token.
    pub fn sign_in(&self) -> Result<()> {
        let listener = TcpListener::bind(("127.0.0.1", self.fixed_port.unwrap_or(0)))
            .with_context(|| format!("listening for the {} sign-in", self.name))?;
        let port = listener.local_addr()?.port();
        let redirect =
            format!("http://{}:{port}{}", self.redirect_host, if self.trailing_slash { "/" } else { "" });
        let verifier = random_token(48)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
        let state = random_token(16)?;
        let mut query = form_urlencoded::Serializer::new(String::new());
        query
            .append_pair("client_id", self.client_id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("response_type", "code")
            .append_pair("code_challenge", &challenge)
            .append_pair("code_challenge_method", "S256")
            .append_pair("state", &state);
        if let Some(scope) = self.scope {
            query.append_pair("scope", scope);
        }
        for (k, v) in self.extra {
            query.append_pair(k, v);
        }
        open::that(format!("{}?{}", self.auth_uri, query.finish())).context("opening the browser")?;

        let (mut stream, _) = listener.accept()?;
        let mut request_line = String::new();
        BufReader::new(&stream).read_line(&mut request_line)?;
        let target = request_line.split_whitespace().nth(1).unwrap_or("");
        let params: Vec<(String, String)> =
            form_urlencoded::parse(target.split_once('?').map(|(_, q)| q).unwrap_or("").as_bytes())
                .into_owned()
                .collect();
        let param = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
        let ok = param("state").as_deref() == Some(state.as_str()) && param("code").is_some();
        let page = if ok {
            format!("Signed in to {} for HearthSync. You can close this tab.", self.name)
        } else {
            "HearthSync sign-in didn't complete. You can close this tab and try again.".to_string()
        };
        write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
             <html><body style=\"font-family:sans-serif\"><p>{page}</p></body></html>"
        )?;
        if !ok {
            bail!("sign-in failed: {}", param("error_description").or_else(|| param("error")).unwrap_or_else(|| "state mismatch".into()));
        }
        let code = param("code").unwrap();
        let token = self.token(&[
            ("code", code.as_str()),
            ("client_id", self.client_id),
            ("redirect_uri", redirect.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier.as_str()),
        ])?;
        let refresh = token.refresh_token.with_context(|| format!("{} returned no refresh token", self.name))?;
        self.credential.store(&refresh)
    }

    fn token(&self, form: &[(&str, &str)]) -> Result<TokenResponse> {
        let response = ureq::post(self.token_uri).send_form(form.iter().copied());
        let mut response = match response {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(400 | 401)) => {
                return Err(StorageError::new(ErrorKind::SignedOut, format!("{} sign-in expired or was revoked", self.name)).into());
            }
            Err(ureq::Error::StatusCode(status)) => {
                return Err(StorageError::new(ErrorKind::Busy, format!("{} sign-in: HTTP {status}", self.name)).into());
            }
            Err(e) => return Err(StorageError::new(ErrorKind::Offline, format!("{} sign-in: {e}", self.name)).into()),
        };
        Ok(response.body_mut().read_json()?)
    }
}

/// Hands out access tokens for one provider, refreshing them as they expire.
pub struct Tokens {
    oauth: &'static OAuth,
    cached: Mutex<Option<(String, Instant)>>,
}

impl Tokens {
    pub fn new(oauth: &'static OAuth) -> Tokens {
        Tokens { oauth, cached: Mutex::new(None) }
    }

    /// Drops the cached access token (the provider said it's no longer valid).
    pub fn forget(&self) {
        *self.cached.lock().unwrap() = None;
    }

    pub fn access_token(&self) -> Result<String> {
        let mut cached = self.cached.lock().unwrap();
        if let Some((token, until)) = cached.as_ref() {
            if Instant::now() < *until {
                return Ok(token.clone());
            }
        }
        let refresh = self
            .oauth
            .credential
            .load()
            .map_err(|_| StorageError::new(ErrorKind::SignedOut, format!("not signed in to {}", self.oauth.name)))?;
        let token = self.oauth.token(&[
            ("client_id", self.oauth.client_id),
            ("refresh_token", refresh.as_str()),
            ("grant_type", "refresh_token"),
        ])?;
        if let Some(rotated) = &token.refresh_token {
            if *rotated != refresh {
                self.oauth.credential.store(rotated)?;
            }
        }
        let life = Duration::from_secs(token.expires_in.unwrap_or(3600).saturating_sub(60));
        *cached = Some((token.access_token.clone(), Instant::now() + life));
        Ok(token.access_token)
    }
}
