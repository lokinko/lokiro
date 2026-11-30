//! WebSocket `/ws/events` real-time AuditEvent stream with catchup replay.

use axum::Router;
use axum::extract::ws::{Message, WebSocket};
use axum::extract::{Query, State, WebSocketUpgrade};
use axum::response::IntoResponse;
use axum::routing::get;
use serde::Deserialize;
use tokio::sync::broadcast;

use lokiro_core::AuditEvent;

use crate::state::AppState;

/// Registers the `/ws/events` WebSocket route.
pub fn router() -> Router<AppState> {
    Router::new().route("/ws/events", get(ws_events_handler))
}

#[derive(Debug, Deserialize)]
struct WsEventsQuery {
    workspace_id: Option<String>,
    run_id: Option<String>,
    after_seq: Option<i64>,
}

async fn ws_events_handler(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Query(query): Query<WsEventsQuery>,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state, query))
}

async fn handle_socket(mut socket: WebSocket, state: AppState, query: WsEventsQuery) {
    // Subscribe before loading catchup rows so no events are lost between catchup and live stream.
    let mut rx = state.store.subscribe_audit();
    let mut last_sent_seq = query.after_seq.unwrap_or(0);

    // Replay historical events after `after_seq` when `workspace_id` is supplied (or across all workspaces).
    let catchup_result = if let Some(ref ws_id) = query.workspace_id {
        state
            .store
            .list_timeline(
                ws_id,
                query.run_id.as_deref(),
                Some(last_sent_seq),
                None,
                Some(500),
            )
            .await
    } else if let Ok(workspaces) = state.store.list_workspaces().await {
        let mut combined = Vec::new();
        for ws in workspaces {
            if let Ok(mut evs) = state
                .store
                .list_timeline(
                    &ws.id,
                    query.run_id.as_deref(),
                    Some(last_sent_seq),
                    None,
                    Some(200),
                )
                .await
            {
                combined.append(&mut evs);
            }
        }
        combined.sort_by_key(|e| e.seq);
        Ok(combined)
    } else {
        Ok(Vec::new())
    };

    if let Ok(events) = catchup_result {
        for ev in events {
            if ev.seq > last_sent_seq {
                last_sent_seq = ev.seq;
                if send_audit_frame(&mut socket, &ev).await.is_err() {
                    return;
                }
            }
        }
    }

    loop {
        tokio::select! {
            ev_res = rx.recv() => {
                match ev_res {
                    Ok(ev) => {
                        if ev.seq <= last_sent_seq {
                            continue;
                        }
                        if let Some(ref ws_id) = query.workspace_id
                            && &ev.workspace_id != ws_id
                        {
                            continue;
                        }
                        if let Some(ref rid) = query.run_id
                            && ev.run_id.as_deref() != Some(rid.as_str())
                        {
                            continue;
                        }
                        last_sent_seq = ev.seq;
                        if send_audit_frame(&mut socket, &ev).await.is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            ws_msg = socket.recv() => {
                match ws_msg {
                    Some(Ok(Message::Ping(payload))) => {
                        if socket.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(_)) => {}
                    Some(Err(_)) => break,
                }
            }
        }
    }
}

async fn send_audit_frame(socket: &mut WebSocket, ev: &AuditEvent) -> Result<(), ()> {
    let Ok(payload) = serde_json::to_string(ev) else {
        return Ok(());
    };
    socket
        .send(Message::Text(payload.into()))
        .await
        .map_err(|_| ())
}
