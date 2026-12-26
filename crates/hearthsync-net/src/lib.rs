//! What every online storage provider shares: HTTP with timeouts, retries and error kinds, progress
//! counting, and keeping a sign-in on this computer.

pub mod credentials;
pub mod files;
pub mod http;
pub mod oauth;
