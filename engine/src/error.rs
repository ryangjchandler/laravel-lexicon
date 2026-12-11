use std::error::Error as StdError;
use std::fmt;

/// What went wrong in the engine or in the [`Storage`](crate::Storage) or [`Host`](crate::Host)
/// it runs on.
pub struct Error(Box<dyn StdError + Send + Sync>);

pub type Result<T, E = Error> = std::result::Result<T, E>;

impl Error {
    /// An error that only says `message`.
    pub fn msg(message: impl fmt::Display) -> Self {
        Self(message.to_string().into())
    }

    /// An error from the storage or host the engine runs on, such as a failed request.
    pub fn other(error: impl Into<Box<dyn StdError + Send + Sync>>) -> Self {
        Self(error.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.0, f)
    }
}

impl StdError for Error {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        self.0.source()
    }
}

impl From<serde_json::Error> for Error {
    fn from(error: serde_json::Error) -> Self {
        Self::other(error)
    }
}

impl From<tokio::task::JoinError> for Error {
    fn from(error: tokio::task::JoinError) -> Self {
        Self::other(error)
    }
}
