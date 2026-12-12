//! The native transport: tokio-tungstenite, with the token in `Authorization`.

use std::time::Duration;

use circular_types::api::SUBPROTOCOL;
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use url::Url;

use super::Frame;
use crate::{Error, Result};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);

/// An open socket.
pub(crate) struct Socket(WebSocketStream<MaybeTlsStream<TcpStream>>);

impl Socket {
    /// Opens a socket offering [`SUBPROTOCOL`], sending the token as `Authorization: Bearer`.
    /// A refused upgrade decodes into [`Error::Api`].
    pub(crate) async fn connect(url: Url, token: Option<&str>) -> Result<Self> {
        let transport = |e: String| Error::Transport(e);
        let mut req = url
            .as_str()
            .into_client_request()
            .map_err(|e| transport(e.to_string()))?;
        let headers = req.headers_mut();
        headers.insert("sec-websocket-protocol", HeaderValue::from_static(SUBPROTOCOL));
        if let Some(token) = token {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|e| transport(e.to_string()))?;
            headers.insert("authorization", value);
        }
        let connected = tokio::time::timeout(CONNECT_TIMEOUT, tokio_tungstenite::connect_async(req))
            .await
            .map_err(|_| transport("websocket connect timed out".into()))?;
        match connected {
            Ok((socket, _)) => Ok(Self(socket)),
            Err(tungstenite::Error::Http(resp)) => Err(Error::from_body(
                resp.status().as_u16(),
                resp.body().as_deref().unwrap_or_default(),
            )),
            Err(e) => Err(transport(e.to_string())),
        }
    }

    pub(crate) async fn next(&mut self) -> Option<Frame> {
        Some(match self.0.next().await? {
            Ok(Message::Text(t)) => Frame::Text(t.as_str().to_owned()),
            Ok(Message::Close(Some(f))) => Frame::Closed {
                code: Some(f.code.into()),
                reason: f.reason.as_str().to_owned(),
            },
            Ok(Message::Close(None)) => Frame::Closed {
                code: None,
                reason: "closed".into(),
            },
            Ok(_) => Frame::Other,
            Err(e) => Frame::Closed {
                code: None,
                reason: e.to_string(),
            },
        })
    }

    pub(crate) async fn send(&mut self, text: String) -> Result<()> {
        self.0
            .send(Message::Text(text.into()))
            .await
            .map_err(|e| Error::Transport(e.to_string()))
    }
}
