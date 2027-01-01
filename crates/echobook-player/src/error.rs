//! Player errors, worded for the UI.

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PlayerError {
    #[error("Couldn't open the file: {0}")]
    Io(String),
    #[error("This audio can't be played: {0}")]
    Unsupported(String),
    #[error("The audio is damaged: {0}")]
    Decode(String),
    #[error("No sound output: {0}")]
    Output(String),
}

pub type Result<T, E = PlayerError> = std::result::Result<T, E>;
