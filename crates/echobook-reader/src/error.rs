//! Reader errors, worded so the UI can show them as they are.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ReaderError {
    #[error("Couldn't open the file: {0}")]
    Io(String),
    #[error("This isn't a readable zip file: {0}")]
    Zip(String),
    /// The file was refused for safety (zip bomb, path traversal, too many entries).
    #[error("This file was refused for safety: {0}")]
    Unsafe(String),
    #[error("The book is missing {0}")]
    Missing(String),
    #[error("The book is damaged: {0}")]
    Malformed(String),
    #[error("EchoBook can't open {0} yet.")]
    Unsupported(String),
}

pub type Result<T, E = ReaderError> = std::result::Result<T, E>;

impl From<std::io::Error> for ReaderError {
    fn from(e: std::io::Error) -> Self {
        ReaderError::Io(e.to_string())
    }
}
