//! Errors from talking to a library server, worded so the UI can show them as they are.

use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("That isn't a server address: {0}")]
    InvalidUrl(String),
    /// The server couldn't be reached, or the connection broke.
    #[error("Couldn't reach the server: {0}")]
    Network(String),
    /// The server refused the request; `detail` is the server's own explanation.
    #[error("{detail}")]
    Api { status: u16, detail: String },
    /// 401 from an endpoint that isn't a token refresh: a wrong password or code, for example.
    #[error("{0}")]
    Unauthorized(String),
    /// Too many requests. Nothing more is sent to this server until `retry_after` has passed.
    #[error("{}", rate_limited_message(.detail, .retry_after))]
    RateLimited {
        retry_after: Duration,
        detail: Option<String>,
    },
    /// The session has ended (signed out elsewhere, revoked, or expired): sign in again.
    #[error("Your session has ended. Please sign in again.")]
    SignInRequired,
    /// The answer wasn't what this version of the app understands.
    #[error("The server sent an answer this app doesn't understand: {0}")]
    Decode(String),
    /// The secure store (keychain) failed.
    #[error("Couldn't use the secure store: {0}")]
    Storage(String),
    /// A downloaded update failed verification (no checksum, or it didn't match) and was deleted.
    #[error("The update couldn't be verified and was discarded: {0}")]
    Verify(String),
    /// This kind of server can't do that.
    #[error("This server doesn't support {0}.")]
    Unsupported(&'static str),
}

fn rate_limited_message(detail: &Option<String>, wait: &Duration) -> String {
    let secs = wait.as_secs().max(1);
    let when = if secs < 90 {
        format!("{secs} seconds")
    } else {
        format!("{} minutes", secs.div_ceil(60))
    };
    match detail {
        Some(d) => format!("{d}. Try again in {when}."),
        None => format!("Too many attempts. Try again in {when}."),
    }
}

pub type Result<T, E = Error> = std::result::Result<T, E>;
