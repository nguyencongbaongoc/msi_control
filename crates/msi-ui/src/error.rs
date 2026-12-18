use thiserror::Error;

/// Errors returned by the `msi-ui` tray loop, IPC transport, or egui window.
#[derive(Debug, Error)]
pub enum UiError {
    /// Underlying I/O or TCP socket failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    /// JSON serialization or deserialization failure on the IPC stream.
    #[error("ipc serialization error: {0}")]
    Serde(#[from] serde_json::Error),

    /// Tray icon or menu construction/update failure.
    #[error("tray error: {0}")]
    Tray(String),

    /// egui / eframe window creation or event loop failure.
    #[error("window error: {0}")]
    Window(String),

    /// IPC authentication or protocol handshake failure.
    #[error("ipc protocol error: {0}")]
    Protocol(String),
}
