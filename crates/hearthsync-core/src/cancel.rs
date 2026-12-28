//! Stopping a long sync when the user asks (the window's Cancel). What runs on a client's worker thread checks between
//! steps (each addon scanned, packed, sent or fetched) and as bytes move, and fails as cancelled. The request is the
//! worker's flag, seen by everything on its thread (`scope`), so no call has to pass it along.

use crate::errors::{ErrorKind, StorageError};
use anyhow::{Result, bail};
use std::cell::RefCell;
use std::io::Read;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

thread_local! {
    static REQUEST: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

/// Runs `work` on this thread with `request` as its cancel request.
pub fn scope<T>(request: &Arc<AtomicBool>, work: impl FnOnce() -> T) -> T {
    let outer = REQUEST.with(|r| r.replace(Some(request.clone())));
    let done = work();
    REQUEST.with(|r| *r.borrow_mut() = outer);
    done
}

/// Whether the work on this thread was asked to stop.
pub fn requested() -> bool {
    REQUEST.with(|r| r.borrow().as_ref().is_some_and(|request| request.load(Ordering::SeqCst)))
}

/// The error a cancelled sync fails with.
pub fn cancelled() -> StorageError {
    StorageError::new(ErrorKind::Cancelled, "")
}

/// Fails as cancelled once the work on this thread was asked to stop.
pub fn check() -> Result<()> {
    if requested() {
        bail!(cancelled());
    }
    Ok(())
}

/// `error`, or the cancellation it came from: a copy stopped by `Reader` fails as an I/O error.
pub fn or_cancelled(error: anyhow::Error) -> anyhow::Error {
    if requested() { cancelled().into() } else { error }
}

/// Passes reads through until the work on this thread is asked to stop: a transfer reading through it stops at its
/// next read. (Not `Interrupted`: copies retry those.)
pub struct Reader<R>(pub R);

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if requested() {
            return Err(std::io::Error::other(cancelled()));
        }
        self.0.read(buf)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::kind_of;

    #[test]
    fn a_request_stops_only_the_work_of_its_thread() {
        let request = Arc::new(AtomicBool::new(false));
        scope(&request, || {
            assert!(check().is_ok());
            request.store(true, Ordering::SeqCst);
            assert_eq!(kind_of(&check().unwrap_err()), ErrorKind::Cancelled);
            let mut read = Reader(&b"bytes"[..]);
            assert!(read.read(&mut [0; 5]).is_err(), "a transfer stops at its next read");
            // Another thread's work goes on.
            assert!(std::thread::spawn(|| check().is_ok()).join().unwrap());
        });
        assert!(check().is_ok(), "outside its scope nothing is cancelled");
    }
}
