//! The client's errors. Server errors keep their `ApiError` and typed code.

use circular_types::api::ApiError;
use circular_types::codes::Code;
use circular_types::coded_diagnostic;
use circular_types::{Chart, Object};

/// Convenience result alias defaulting to [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// Every error the client produces.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The server answered with an error body. Boxed, so `Result`s stay small.
    #[error("{error}")]
    Api { status: u16, error: Box<ApiError> },
    /// The server couldn't be reached, or the connection failed.
    #[error("transport: {0}")]
    Transport(String),
    /// A response or frame didn't parse.
    #[error("decode: {0}")]
    Decode(String),
}

coded_diagnostic!(Error, |e| e.code());

impl Error {
    /// The error's code. An `ApiError` with a code this client doesn't know is
    /// `client_unknown_code`.
    pub fn code(&self) -> Code {
        match self {
            Self::Api { error, .. } => match error.typed_code() {
                Code::Unknown => Code::ClientUnknownCode,
                c => c,
            },
            Self::Transport(_) => Code::ClientTransport,
            Self::Decode(_) => Code::ClientDecode,
        }
    }

    /// Whether this is the server's error `code`.
    pub fn is(&self, code: Code) -> bool {
        matches!(self, Self::Api { error, .. } if error.typed_code() == code)
    }

    /// The error for a non-2xx response: its `ApiError` body, or `client_decode` with the text.
    pub(crate) fn from_body(status: u16, body: &[u8]) -> Self {
        match serde_json::from_slice::<ApiError>(body) {
            Ok(error) => Self::Api {
                status,
                error: Box::new(error),
            },
            Err(_) => Self::Decode(format!(
                "HTTP {status}: {}",
                String::from_utf8_lossy(body).chars().take(200).collect::<String>()
            )),
        }
    }

    /// Whether a watch should stop instead of reconnecting.
    pub(crate) fn is_terminal(&self) -> bool {
        match self {
            Self::Api { status, .. } => matches!(status, 400 | 401 | 403 | 404 | 410),
            Self::Decode(_) => true,
            Self::Transport(_) => false,
        }
    }
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        if e.is_decode() {
            Self::Decode(e.to_string())
        } else {
            Self::Transport(e.to_string())
        }
    }
}

impl From<url::ParseError> for Error {
    fn from(e: url::ParseError) -> Self {
        Self::Transport(format!("bad url: {e}"))
    }
}

impl Error {
    /// The current chart a `chart_stale` refusal carries.
    pub fn stale_chart(&self) -> Option<Object<Chart>> {
        match self {
            Self::Api { error, .. } if error.typed_code() == Code::ChartStale => {
                serde_json::from_value(error.details.get("chart")?.clone()).ok()
            }
            _ => None,
        }
    }

    /// The server's own outcome a `schedule_stale` refusal carries, to preview in place of the
    /// client's.
    pub fn schedule_outcome(&self) -> Option<circular_types::schedule::Outcome> {
        match self {
            Self::Api { error, .. } if error.typed_code() == Code::ScheduleStale => {
                serde_json::from_value(error.details.clone()).ok()
            }
            _ => None,
        }
    }
}
