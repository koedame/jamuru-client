//! Why an audio session could not start or had to end.

/// Why an audio session ended with a failure. What says where it failed is the variant, so that
/// whoever reports the failure (the app's usage report) matches on it and is told by the compiler
/// of a new one; the message is for the log and the screen only.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// The socket the room was told of could not be taken over by the session
    #[error("Failed to adopt the prepared audio socket: {0}")]
    Socket(String),
    /// The ASIO driver, which opens the input and the output together, would not start
    #[error("Failed to start the ASIO session: {0}")]
    Asio(String),
    /// The output device would not open. (An input that will not open does not end the session:
    /// it runs on silence and the screen says so.)
    #[error("Failed to start playback: {0}")]
    Playback(String),
    /// The file that stands in for the output device (a test or the CLI) could not be written
    #[error("{0}")]
    OutputFile(String),
}
