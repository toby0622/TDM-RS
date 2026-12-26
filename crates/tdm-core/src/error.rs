use thiserror::Error;

/// Errors produced by `tdm-extractor` while probing or deciphering media URLs.
#[derive(Debug, Error)]
pub enum ExtractError {
    #[error("unsupported URL: {0}")]
    UnsupportedUrl(String),

    #[error("network request failed: {0}")]
    Network(String),

    #[error("HTTP error {status}: {message}")]
    HttpStatus { status: u16, message: String },

    #[error("manifest or document parse error: {0}")]
    Parse(String),

    #[error("JS sandbox execution failed: {0}")]
    JsSandbox(String),

    #[error("signature or cipher solver failed: {0}")]
    Cipher(String),

    #[error("no downloadable media streams found")]
    NoStreamsFound,

    #[error("authentication or cookies required: {0}")]
    AuthRequired(String),
}

/// Errors produced by `tdm-engine` during downloading, disk I/O, or muxing.
#[derive(Debug, Error)]
pub enum EngineError {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("network error: {0}")]
    Network(String),

    #[error("HTTP error {status}: {message}")]
    HttpStatus { status: u16, message: String },

    #[error("invalid download plan: {0}")]
    InvalidPlan(String),

    #[error("persistence store error: {0}")]
    Persistence(String),

    #[error("decryption error: {0}")]
    Crypto(String),

    #[error("muxer error: {0}")]
    Muxer(String),

    #[error("task cancelled")]
    Cancelled,

    #[error("integrity verification failed: expected {expected}, got {actual}")]
    IntegrityMismatch { expected: String, actual: String },
}

/// Errors produced by IPC / Native Messaging bridge (`tdm-nmh` and Named Pipe server).
#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid IPC frame or JSON payload: {0}")]
    Protocol(String),

    #[error("named pipe unavailable or connection timed out: {0}")]
    PipeUnavailable(String),

    #[error("failed to launch desktop host process: {0}")]
    GuiLaunchFailed(String),
}
