//! Errors of the API client.

/// A failed API call. `Display` is the message the command-line tool shows.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The daemon could not be reached: refused, DNS, TLS handshake, timeout or reset.
    #[error("Cannot connect to the qjob API at {url}: {reason}")]
    Connect {
        /// Base URL of the API.
        url: String,
        /// Innermost cause.
        reason: String,
    },
    /// The API token is missing or unreadable; the text never contains the token.
    #[error("{0}")]
    Token(String),
    /// The daemon answered with a status other than 2xx.
    #[error("API request failed [{status}]: {detail}")]
    Api {
        /// HTTP status code.
        status: u16,
        /// `detail` of the error body, or the status text when there is none.
        detail: String,
    },
    /// A success response whose body is not what the API documents.
    #[error("{0}")]
    Decode(String),
    /// The settings cannot be used: a bad URL or an unusable CA file.
    #[error("{0}")]
    Config(String),
}
