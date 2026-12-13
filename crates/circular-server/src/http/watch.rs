//! `GET /api/v1/workspaces/{ws}/watch`: the workspace stream over a WebSocket (plan 04 §5.2).

use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::response::Response;
use circular_auth::Operation;
use circular_types::api::{ClientFrame, SUBPROTOCOL, WatchParams};
use circular_types::{Workspace, WorkspaceId};
use futures_util::{SinkExt, StreamExt};

use super::AppState;
use super::extract::{Caller, Path, Query};
use crate::error::{Result, ServerError};
use crate::hub::{Out, Stream};
use crate::sync::store;

pub(super) async fn watch(
    State(s): State<AppState>,
    caller: Caller,
    Path(ws): Path<WorkspaceId>,
    Query(p): Query<WatchParams>,
    upgrade: WebSocketUpgrade,
) -> Result<Response> {
    caller.check(&s, Operation::Watch, &ws)?;
    {
        let mut conn = s.pool.acquire().await?;
        if store::find::<Workspace>(&mut conn, &ws).await?.is_none() {
            return Err(ServerError::NotFound {
                what: format!("workspace {ws}"),
            });
        }
    }
    let access = crate::live::Access { auth: s.auth.clone(), github: s.sync.github().clone() };
    let stream = s.hub.subscribe(ws, caller.0, p.since, access).await?;
    Ok(upgrade
        .protocols([SUBPROTOCOL])
        .on_upgrade(move |socket| pump(socket, stream)))
}

/// Forwards the stream's frames to the socket and the client's frames to the stream.
async fn pump(socket: WebSocket, stream: Stream) {
    let (mut sink, mut source) = socket.split();
    let Stream { mut out, control } = stream;
    loop {
        tokio::select! {
            o = out.recv() => match o {
                Some(Out::Text(t)) => {
                    if sink.send(Message::Text(t.into())).await.is_err() {
                        return;
                    }
                }
                Some(Out::Close(code, reason)) => {
                    let _ = sink
                        .send(Message::Close(Some(CloseFrame { code, reason: reason.into() })))
                        .await;
                    return;
                }
                None => return,
            },
            m = source.next() => match m {
                Some(Ok(Message::Text(t))) => match serde_json::from_str::<ClientFrame>(&t) {
                    Ok(f) => {
                        if control.send(f).await.is_err() {
                            return;
                        }
                    }
                    Err(e) => tracing::debug!(error = %e, "ignoring a malformed client frame"),
                },
                Some(Ok(Message::Close(_)) | Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
        }
    }
}
