//! The WebSocket transport, chosen by target as in metor-ci: tokio-tungstenite natively, the
//! browser's `WebSocket` on wasm. Both read [`Frame`]s and send text.

#[cfg(target_family = "wasm")]
mod browser;
#[cfg(not(target_family = "wasm"))]
mod native;

#[cfg(target_family = "wasm")]
pub(crate) use browser::Socket;
#[cfg(not(target_family = "wasm"))]
pub(crate) use native::Socket;

/// One item read from a socket, whatever the backend.
#[derive(Debug, PartialEq)]
pub(crate) enum Frame {
    Text(String),
    /// The socket closed or failed.
    Closed { code: Option<u16>, reason: String },
    /// Binary, ping or pong: ignored.
    Other,
}
