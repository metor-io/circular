//! The browser transport: `web_sys::WebSocket`, with the token in the subprotocol list.
//!
//! Browsers can't set `Authorization` on a WebSocket, so the socket offers
//! `["circular.v1", "bearer.<token>"]`. A refused upgrade is only a failed connection here, so it
//! surfaces as [`Frame::Closed`] before any frame; the watch then asks `GET /api/v1/me` to tell a
//! bad token from a network failure. Not covered by the native tests.

use std::cell::Cell;
use std::rc::Rc;

use circular_types::api::SUBPROTOCOL;
use futures_channel::mpsc;
use futures_util::StreamExt;
use url::Url;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{CloseEvent, MessageEvent, WebSocket};

use super::Frame;
use crate::{Error, Result};

/// An open browser socket. Dropping it closes the socket.
pub(crate) struct Socket {
    ws: WebSocket,
    rx: mpsc::UnboundedReceiver<Frame>,
    open: Rc<Cell<bool>>,
    // Kept alive for as long as the socket may call them.
    _on_open: Closure<dyn FnMut()>,
    _on_message: Closure<dyn FnMut(MessageEvent)>,
    _on_close: Closure<dyn FnMut(CloseEvent)>,
}

impl Socket {
    pub(crate) async fn connect(url: Url, token: Option<&str>) -> Result<Self> {
        let protocols = js_sys::Array::of1(&SUBPROTOCOL.into());
        if let Some(t) = token {
            // `=` isn't allowed in a subprotocol, and the constructor throws on it; the server
            // pads the token again.
            protocols.push(&format!("bearer.{}", t.trim_end_matches('=')).into());
        }
        let ws = WebSocket::new_with_str_sequence(url.as_str(), &protocols)
            .map_err(|e| Error::Transport(format!("cannot open {url}: {e:?}")))?;
        let (tx, rx) = mpsc::unbounded();
        let open = Rc::new(Cell::new(false));
        let on_open = {
            let open = open.clone();
            Closure::<dyn FnMut()>::new(move || open.set(true))
        };
        let on_message = {
            let tx = tx.clone();
            Closure::<dyn FnMut(MessageEvent)>::new(move |e: MessageEvent| {
                let frame = e.data().as_string().map_or(Frame::Other, Frame::Text);
                let _ = tx.unbounded_send(frame);
            })
        };
        // A failed connection fires `error` and then `close` (1006), so `close` alone is enough.
        let on_close = Closure::<dyn FnMut(CloseEvent)>::new(move |e: CloseEvent| {
            let _ = tx.unbounded_send(Frame::Closed {
                code: Some(e.code()),
                reason: e.reason(),
            });
            tx.close_channel();
        });
        ws.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        ws.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        ws.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        Ok(Self {
            ws,
            rx,
            open,
            _on_open: on_open,
            _on_message: on_message,
            _on_close: on_close,
        })
    }

    pub(crate) async fn next(&mut self) -> Option<Frame> {
        self.rx.next().await
    }

    /// Sends `text`. Before the socket opens the frame is dropped; the watch re-sends its open
    /// set when the first server frame arrives.
    pub(crate) async fn send(&mut self, text: String) -> Result<()> {
        if !self.open.get() {
            return Ok(());
        }
        self.ws
            .send_with_str(&text)
            .map_err(|e| Error::Transport(format!("{e:?}")))
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        self.ws.set_onopen(None);
        self.ws.set_onmessage(None);
        self.ws.set_onclose(None);
        let _ = self.ws.close();
    }
}
