//! WebSocket `/ws/events` real-time AuditEvent stream with catchup replay.

use axum::{Router, extract::{Query, State, WebSocketUpgrade, ws::{Message, WebSocket}}, response::IntoResponse, routing::get};
use serde::Deserialize;
use tokio::sync::broadcast;

use lokiro_core::AuditEvent;
use crate::state::AppState;

const WS_CATCHUP_BATCH_SIZE: usize = 500;

/// Registers the `/ws/events` WebSocket route.
pub fn router() -> Router<AppState> { Router::new().route("/ws/events", get(ws_events_handler)) }

#[derive(Debug, Deserialize)]
struct WsEventsQuery { workspace_id: Option<String>, run_id: Option<String>, after_seq: Option<i64> }

async fn ws_events_handler(ws: WebSocketUpgrade, State(state): State<AppState>, Query(query): Query<WsEventsQuery>) -> impl IntoResponse {
    ws.on_upgrade(move |socket| handle_socket(socket, state, query))
}

async fn catchup_and_send(socket: &mut WebSocket, state: &AppState, q: &WsEventsQuery, last_seq: &mut i64) -> Result<(), ()> {
    loop {
        let batch = if let Some(ref ws_id) = q.workspace_id {
            match state.store.list_timeline(ws_id, q.run_id.as_deref(), Some(*last_seq), None, Some(WS_CATCHUP_BATCH_SIZE)).await {
                Ok(mut evs) => { crate::orchestrator::enrich_audit_events(&state.store, ws_id, &mut evs).await; evs }
                Err(err) => { tracing::warn!(error = %err, workspace_id = %ws_id, last_sent_seq = *last_seq, "ws catchup query failed"); break; }
            }
        } else {
            match state.store.list_timeline_all(q.run_id.as_deref(), Some(*last_seq), Some(WS_CATCHUP_BATCH_SIZE)).await {
                Ok(mut evs) => { for ev in &mut evs { crate::orchestrator::enrich_audit_event(&state.store, ev).await; } evs }
                Err(err) => { tracing::warn!(error = %err, last_sent_seq = *last_seq, "ws global catchup query failed"); break; }
            }
        };
        let (fetched, prev_seq) = (batch.len(), *last_seq);
        if fetched == 0 { break; }
        for ev in batch { if ev.seq > *last_seq { *last_seq = ev.seq; send_audit_frame(socket, &ev).await?; } }
        if fetched < WS_CATCHUP_BATCH_SIZE || *last_seq == prev_seq { break; }
    }
    Ok(())
}

async fn handle_socket(mut socket: WebSocket, state: AppState, query: WsEventsQuery) {
    let (mut rx, mut last_sent_seq) = (state.store.subscribe_audit(), query.after_seq.unwrap_or(0));
    if catchup_and_send(&mut socket, &state, &query, &mut last_sent_seq).await.is_err() { return; }
    loop {
        tokio::select! {
            ev_res = rx.recv() => match ev_res {
                Ok(mut ev) => {
                    if ev.seq <= last_sent_seq || query.workspace_id.as_deref().is_some_and(|w| ev.workspace_id != w) || query.run_id.as_deref().is_some_and(|r| ev.run_id.as_deref() != Some(r)) { continue; }
                    crate::orchestrator::enrich_audit_event(&state.store, &mut ev).await;
                    last_sent_seq = ev.seq;
                    if send_audit_frame(&mut socket, &ev).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Lagged(skipped)) => {
                    tracing::warn!(skipped, last_sent_seq, workspace_id = ?query.workspace_id, "ws audit stream lagged; catching up from sqlite");
                    if catchup_and_send(&mut socket, &state, &query, &mut last_sent_seq).await.is_err() { break; }
                }
                Err(broadcast::error::RecvError::Closed) => break,
            },
            ws_msg = socket.recv() => match ws_msg {
                Some(Ok(Message::Ping(payload))) => if socket.send(Message::Pong(payload)).await.is_err() { break; },
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => break,
                Some(Ok(_)) => {}
            },
        }
    }
}

async fn send_audit_frame(socket: &mut WebSocket, ev: &AuditEvent) -> Result<(), ()> {
    let Ok(payload) = serde_json::to_string(ev) else { return Ok(()); };
    socket.send(Message::Text(payload.into())).await.map_err(|_| ())
}
