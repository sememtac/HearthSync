//! Google sign-in for an installed app: the browser opens Google's consent page, Google redirects back to a
//! one-shot listener on 127.0.0.1, and the code is exchanged with PKCE. The refresh token lives in the OS
//! keychain (Windows Credential Manager), or in a file only this user can read when the app asks for that:
//! macOS ties a Keychain item to the exact app build that made it, so without an Apple signature every
//! update would ask for the login keychain password.

use anyhow::{Context, Result, bail};
use hearthsync_core::errors::{ErrorKind, StorageError};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const SCOPE: &str = "https://www.googleapis.com/auth/drive.file";
const AUTH_URI: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
const KEYRING_SERVICE: &str = "HearthSync";
const KEYRING_USER: &str = "google-refresh-token";

/// The OAuth client. Google treats a desktop client's secret as not confidential; it ships inside the app.
#[derive(Clone, Deserialize)]
pub struct Client {
    pub client_id: String,
    pub client_secret: String,
}

impl Client {
    /// Reads the `installed` client from the JSON file Google Cloud's console downloads.
    pub fn from_json_file(path: &Path) -> Result<Client> {
        #[derive(Deserialize)]
        struct File {
            installed: Client,
        }
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        Ok(serde_json::from_str::<File>(&text)?.installed)
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    expires_in: u64,
    refresh_token: Option<String>,
}

fn random_token(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    getrandom::fill(&mut buf).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

static TOKEN_FILE: OnceLock<PathBuf> = OnceLock::new();

/// Keep the refresh token in this file instead of the OS keychain. Call before anything else here.
pub fn use_token_file(path: PathBuf) {
    let _ = TOKEN_FILE.set(path);
}

fn keyring_entry() -> Result<keyring::Entry> {
    Ok(keyring::Entry::new(KEYRING_SERVICE, KEYRING_USER)?)
}

fn load_token() -> Result<String> {
    match TOKEN_FILE.get() {
        Some(path) => Ok(std::fs::read_to_string(path)?.trim().to_string()),
        None => Ok(keyring_entry()?.get_password()?),
    }
}

fn store_token(token: &str) -> Result<()> {
    let Some(path) = TOKEN_FILE.get() else {
        return Ok(keyring_entry()?.set_password(token)?);
    };
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)?.write_all(token.as_bytes())?;
    Ok(())
}

pub fn signed_in() -> bool {
    load_token().is_ok_and(|t| !t.is_empty())
}

pub fn sign_out() -> Result<()> {
    if let Some(path) = TOKEN_FILE.get() {
        return match std::fs::remove_file(path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        };
    }
    match keyring_entry()?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Runs the browser sign-in and stores the refresh token.
pub fn sign_in(client: &Client) -> Result<()> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let redirect = format!("http://127.0.0.1:{}", listener.local_addr()?.port());
    let verifier = random_token(48)?;
    let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    let state = random_token(16)?;
    let query = form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client.client_id)
        .append_pair("redirect_uri", &redirect)
        .append_pair("response_type", "code")
        .append_pair("scope", SCOPE)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("state", &state)
        .finish();
    open::that(format!("{AUTH_URI}?{query}")).context("opening browser")?;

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
        "HearthSync: signed in. You can close this tab."
    } else {
        "HearthSync: sign-in didn't complete. Close this tab and try again."
    };
    write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
         <html><body style=\"font-family:sans-serif\"><p>{page}</p></body></html>"
    )?;
    if !ok {
        bail!("sign-in failed: {}", param("error").unwrap_or_else(|| "state mismatch".into()));
    }

    let token: TokenResponse = ureq::post(TOKEN_URI)
        .send_form([
            ("code", param("code").unwrap().as_str()),
            ("client_id", client.client_id.as_str()),
            ("client_secret", client.client_secret.as_str()),
            ("redirect_uri", redirect.as_str()),
            ("grant_type", "authorization_code"),
            ("code_verifier", verifier.as_str()),
        ])?
        .body_mut()
        .read_json()?;
    let refresh = token.refresh_token.context("Google returned no refresh token")?;
    store_token(&refresh)?;
    Ok(())
}

/// Hands out access tokens, refreshing them from the stored refresh token as they expire.
pub struct Tokens {
    client: Client,
    cached: Mutex<Option<(String, Instant)>>,
}

impl Tokens {
    pub fn new(client: Client) -> Tokens {
        Tokens { client, cached: Mutex::new(None) }
    }

    /// Drops the cached access token (Google said it's no longer valid); the next call refreshes it.
    pub fn forget_access(&self) {
        *self.cached.lock().unwrap() = None;
    }

    pub fn access_token(&self) -> Result<String> {
        let mut cached = self.cached.lock().unwrap();
        if let Some((token, until)) = cached.as_ref() {
            if Instant::now() < *until {
                return Ok(token.clone());
            }
        }
        let refresh = load_token()
            .map_err(|_| StorageError::new(ErrorKind::SignedOut, "not signed in to Google"))?;
        // A refused refresh (400/401: revoked, expired, or the password changed) means signing in again;
        // anything that never reached Google means offline.
        let response = ureq::post(TOKEN_URI).send_form([
            ("client_id", self.client.client_id.as_str()),
            ("client_secret", self.client.client_secret.as_str()),
            ("refresh_token", refresh.as_str()),
            ("grant_type", "refresh_token"),
        ]);
        let mut response = match response {
            Ok(response) => response,
            Err(ureq::Error::StatusCode(400 | 401)) => {
                return Err(StorageError::new(ErrorKind::SignedOut, "Google sign-in expired or was revoked").into());
            }
            Err(ureq::Error::StatusCode(status)) => {
                return Err(StorageError::new(ErrorKind::Busy, format!("refreshing the sign-in: HTTP {status}")).into());
            }
            Err(e) => return Err(StorageError::new(ErrorKind::Offline, format!("refreshing the sign-in: {e}")).into()),
        };
        let token: TokenResponse = response.body_mut().read_json()?;
        let until = Instant::now() + Duration::from_secs(token.expires_in.saturating_sub(60));
        *cached = Some((token.access_token.clone(), until));
        Ok(token.access_token)
    }
}
