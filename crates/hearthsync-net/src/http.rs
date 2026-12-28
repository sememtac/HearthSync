//! HTTP for storage providers: an agent with timeouts that hands error statuses back as responses, sorting of
//! failures into `ErrorKind`s (with a hook for each provider's own error reasons), retries with backoff, and a
//! reader that reports transfer progress.

use anyhow::Result;
use hearthsync_core::cancel;
use hearthsync_core::errors::{ErrorKind, StorageError, kind_of};
use std::io::Read;
use std::time::Duration;

pub type Response = ureq::http::Response<ureq::Body>;

/// Waits before the 2nd, 3rd and 4th try of something that failed in a way worth retrying.
pub const BACKOFF: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(4), Duration::from_secs(12)];

/// A provider's own reading of an error response (status, body), consulted before the common rules; returns
/// whether trying again may help, and the error.
pub type Special = fn(u16, &str) -> Option<(bool, StorageError)>;

/// Timeouts on every request, and HTTP error statuses handed back as responses so their reason can be read.
pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_resolve(Some(Duration::from_secs(20)))
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .timeout_per_read(Some(Duration::from_secs(60)))
        .timeout_per_write(Some(Duration::from_secs(60)))
        .build()
        .into()
}

/// Sorts a request's outcome: the response when it succeeded, otherwise whether trying again may help and the
/// error. Common rules: connection problems are Offline, 401 SignedOut (retry once with a fresh token), 404
/// NotFound, 408/429/5xx Busy. A request failing once the sync was cancelled is cancelled, not tried again.
pub fn classify(
    what: &str,
    result: std::result::Result<Response, ureq::Error>,
    special: Special,
) -> std::result::Result<Response, (bool, StorageError)> {
    let mut response = match result {
        Ok(response) => response,
        Err(_) if cancel::requested() => return Err((false, cancel::cancelled())),
        Err(e) => {
            let offline = matches!(
                e,
                ureq::Error::Io(_)
                    | ureq::Error::Timeout(_)
                    | ureq::Error::HostNotFound
                    | ureq::Error::ConnectionFailed
                    | ureq::Error::Protocol(_)
            );
            let kind = if offline { ErrorKind::Offline } else { ErrorKind::Other };
            return Err((offline, StorageError::new(kind, format!("{what}: {e}"))));
        }
    };
    let status = response.status().as_u16();
    if status < 400 {
        return Ok(response);
    }
    let body = response.body_mut().read_to_string().unwrap_or_default();
    if let Some(decided) = special(status, &body) {
        return Err(decided);
    }
    let detail = format!("{what}: HTTP {status}");
    Err(match status {
        401 => (true, StorageError::new(ErrorKind::SignedOut, detail)),
        404 => (false, StorageError::new(ErrorKind::NotFound, detail)),
        408 | 429 | 500..=599 => (true, StorageError::new(ErrorKind::Busy, detail)),
        _ => (false, StorageError::new(ErrorKind::Other, format!("{detail} {}", body.chars().take(200).collect::<String>()))),
    })
}

/// Runs `op` again after a pause while it fails with one of `kinds`, up to four tries in all. For whole
/// operations that have to start over, such as a transfer cut off midway. Not once the sync is cancelled.
pub fn retry<T>(kinds: &[ErrorKind], mut op: impl FnMut() -> Result<T>) -> Result<T> {
    let mut attempt = 0;
    loop {
        match op() {
            Err(_) if cancel::requested() => return Err(cancel::cancelled().into()),
            Err(e) if kinds.contains(&kind_of(&e)) && attempt < BACKOFF.len() => {
                std::thread::sleep(BACKOFF[attempt]);
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// Passes reads through and reports `bytes(done, total)` as they go by.
pub struct Counting<'a> {
    inner: &'a mut dyn Read,
    done: u64,
    total: u64,
    bytes: &'a dyn Fn(u64, u64),
}

impl<'a> Counting<'a> {
    pub fn new(inner: &'a mut dyn Read, total: u64, bytes: &'a dyn Fn(u64, u64)) -> Counting<'a> {
        Counting { inner, done: 0, total, bytes }
    }
}

impl Read for Counting<'_> {
    /// Stops the transfer at once when the sync is cancelled.
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if cancel::requested() {
            return Err(std::io::Error::other(cancel::cancelled()));
        }
        let n = self.inner.read(buf)?;
        self.done += n as u64;
        (self.bytes)(self.done, self.total);
        Ok(n)
    }
}

/// An authorised API client for one provider: requests carry a fresh access token, failures are sorted and
/// retried (an expired token is refreshed once).
pub struct Api {
    pub agent: ureq::Agent,
    pub tokens: crate::oauth::Tokens,
    special: Special,
}

impl Api {
    pub fn new(oauth: &'static crate::oauth::OAuth, special: Special) -> Api {
        Api { agent: agent(), tokens: crate::oauth::Tokens::new(oauth), special }
    }

    /// Sends a request, up to four tries on failures worth retrying. `request` gets the agent and the
    /// Authorization header value.
    pub fn send(
        &self,
        what: &str,
        request: impl Fn(&ureq::Agent, &str) -> std::result::Result<Response, ureq::Error>,
    ) -> Result<Response> {
        let mut attempt = 0;
        loop {
            let auth = format!("Bearer {}", self.tokens.access_token()?);
            match classify(what, request(&self.agent, &auth), self.special) {
                Ok(response) => return Ok(response),
                Err((retry, error)) => {
                    if error.kind == ErrorKind::SignedOut {
                        self.tokens.forget();
                    }
                    if !retry || attempt >= BACKOFF.len() {
                        return Err(error.into());
                    }
                    std::thread::sleep(BACKOFF[attempt]);
                    attempt += 1;
                }
            }
        }
    }

    /// Like `send`, but a 404 is None instead of an error.
    pub fn send_opt(
        &self,
        what: &str,
        request: impl Fn(&ureq::Agent, &str) -> std::result::Result<Response, ureq::Error>,
    ) -> Result<Option<Response>> {
        match self.send(what, request) {
            Ok(response) => Ok(Some(response)),
            Err(e) if kind_of(&e) == ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Percent-encodes one path segment for a URL.
pub fn encode_segment(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn a_cancelled_transfer_stops_at_once_and_isnt_tried_again() {
        let request = Arc::new(AtomicBool::new(false));
        let tries = std::cell::Cell::new(0);
        let started = std::time::Instant::now();
        let result: Result<()> = cancel::scope(&request, || {
            retry(&[ErrorKind::Offline], || {
                tries.set(tries.get() + 1);
                request.store(true, Ordering::SeqCst);
                Err(StorageError::new(ErrorKind::Offline, "cut off").into())
            })
        });
        assert_eq!(kind_of(&result.unwrap_err()), ErrorKind::Cancelled);
        assert_eq!(tries.get(), 1);
        assert!(started.elapsed() < BACKOFF[0], "no pause before giving up");

        // A transfer reading through Counting stops at its next read.
        let mut source: &[u8] = b"bytes";
        let quiet = |_: u64, _: u64| {};
        let mut counting = Counting::new(&mut source, 5, &quiet);
        assert!(cancel::scope(&request, || counting.read(&mut [0; 5])).is_err());
    }
}
