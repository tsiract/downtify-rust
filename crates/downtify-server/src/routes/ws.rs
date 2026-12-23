//! The `/api/ws` live channel (`API-30`).
//!
//! A client connects with a `client_id`; the auth middleware has already
//! resolved its principal onto the request extensions (it skips rule
//! enforcement for this path so the refusal can be a WebSocket close rather
//! than an HTTP error). A `public` principal is closed with code **4401**
//! before any event is sent; a resolved one is registered in the hub and its
//! queued events are written to the socket until either side goes away.

use axum::Router;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Extension, Query, State};
use axum::response::Response;
use axum::routing::get;
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::mpsc;

use downtify_core::config;
use downtify_core::scopes::Scope;

use crate::auth::{Principal, random_token};
use crate::state::AppState;
use crate::ws::Client;

/// The application close code for a refused handshake (`auth/core.py`).
const WS_UNAUTHORIZED: u16 = 4401;

/// The live-channel route.
pub fn router() -> Router<AppState> {
    Router::new().route(config::server::WS_PATH, get(handler))
}

/// The query string a client connects with.
#[derive(Debug, Deserialize)]
struct WsQuery {
    /// The browser-chosen connection id; generated when omitted.
    #[serde(default)]
    client_id: Option<String>,
    /// A human label for the Activity view.
    #[serde(default)]
    label: Option<String>,
}

/// Upgrade the request to a WebSocket, refusing an anonymous caller.
async fn handler(
    State(state): State<AppState>,
    Extension(principal): Extension<Principal>,
    Query(query): Query<WsQuery>,
    upgrade: WebSocketUpgrade,
) -> Response {
    if principal.scope == Scope::Public {
        // Refuse by closing the socket, not by failing the handshake: the app
        // learns it is unauthenticated from the close code.
        return upgrade.on_upgrade(|mut socket| async move {
            let _ = socket
                .send(Message::Close(Some(CloseFrame {
                    code: WS_UNAUTHORIZED,
                    reason: "Authentication required".to_string().into(),
                })))
                .await;
        });
    }
    upgrade.on_upgrade(move |socket| serve(state, principal, query, socket))
}

/// Register the connection and pump events until it ends.
async fn serve(state: AppState, principal: Principal, query: WsQuery, socket: WebSocket) {
    let client_id = query.client_id.unwrap_or_else(|| random_token(12));
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();

    state.hub.connect(Client {
        client_id: client_id.clone(),
        device_id: principal.device_id.clone(),
        user_id: principal.user_id,
        is_admin: principal.is_admin(),
        label: query.label.unwrap_or_default(),
        name: String::new(),
        tx,
    });
    tracing::info!("ws: {client_id} connected ({} live)", state.hub.count());

    let (mut sink, mut stream) = socket.split();

    let mut send_task = tokio::spawn(async move {
        while let Some(text) = rx.recv().await {
            if sink.send(Message::Text(text.into())).await.is_err() {
                break;
            }
        }
    });

    let recv_state = state.clone();
    let recv_client_id = client_id.clone();
    let user_id = principal.user_id;
    let mut recv_task = tokio::spawn(async move {
        // Each text frame is playback-sync signalling (clock, presence, the
        // leader's state); anything malformed is ignored by the dispatcher.
        while let Some(Ok(message)) = stream.next().await {
            match message {
                Message::Text(text) => {
                    recv_state
                        .playback_sync
                        .handle_message(&recv_client_id, user_id, text.as_str())
                        .await;
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    });

    tokio::select! {
        _ = &mut send_task => recv_task.abort(),
        _ = &mut recv_task => send_task.abort(),
    }

    state.hub.disconnect(&client_id);
    state.playback_sync.socket_closed(&client_id, user_id).await;
    tracing::info!("ws: {client_id} disconnected ({} live)", state.hub.count());
}
