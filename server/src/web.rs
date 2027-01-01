use crate::assets::lookup_asset;
use crate::runtime::AppRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use protocol::{decode, encode, ClientMessage, ServerMessage};
use qrcode::{Color, QrCode};
use serde::Deserialize;
use std::net::SocketAddr;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

pub fn build_router(runtime: AppRuntime) -> Router {
    Router::new()
        .route("/", get(serve_index))
        .route("/tv", get(serve_tv_page))
        .route("/health", get(serve_health))
        .route("/api/qr.svg", get(serve_qr_svg))
        .route("/api/tracks.json", get(serve_tracks_json))
        .route("/ws", get(ws_controller_upgrade))
        .route("/ws/tv", get(ws_tv_upgrade))
        .route("/{*path}", get(serve_static))
        .with_state(runtime)
}

/// Starts the Axum server with `TCP_NODELAY` enabled on every accepted client
/// socket to minimize WebSocket input latency on LAN Wi-Fi.
pub async fn serve(bind_addr: SocketAddr, runtime: AppRuntime) -> Result<(), std::io::Error> {
    let listener = TcpListener::bind(bind_addr).await?;
    let router = build_router(runtime);

    // Axum 0.8 `serve` uses tokio TcpListener directly; enable TCP_NODELAY via
    // socket2 listener option so accepted sockets inherit low-latency behavior.
    let sock_ref = socket2::SockRef::from(&listener);
    let _ = sock_ref.set_tcp_nodelay(true);

    axum::serve(listener, router).await
}

async fn serve_index() -> Response {
    asset_response("index.html")
}

async fn serve_tv_page() -> Response {
    asset_response("tv.html")
}

async fn serve_static(Path(path): Path<String>) -> Response {
    asset_response(&path)
}

fn asset_response(path: &str) -> Response {
    match lookup_asset(path) {
        Some((bytes, mime)) => {
            let mut resp = (StatusCode::OK, bytes).into_response();
            if let Ok(hv) = HeaderValue::from_str(&mime) {
                resp.headers_mut().insert(header::CONTENT_TYPE, hv);
            }
            resp.headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
            resp
        }
        None => (StatusCode::NOT_FOUND, "Not Found").into_response(),
    }
}

async fn serve_health(State(runtime): State<AppRuntime>) -> impl IntoResponse {
    let tv = runtime.current_tv_snapshot();
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "phase": format!("{:?}", tv.lobby.phase),
        "players": tv.lobby.players.len(),
        "selected_game": tv.lobby.selected_game.display_name(),
    }))
}

async fn serve_tracks_json() -> impl IntoResponse {
    Json(protocol::tracks::all_tracks())
}

#[derive(Deserialize)]
struct QrQuery {
    data: String,
}

async fn serve_qr_svg(Query(query): Query<QrQuery>) -> Response {
    let Ok(code) = QrCode::new(query.data.as_bytes()) else {
        return (StatusCode::BAD_REQUEST, "Invalid QR payload").into_response();
    };
    let width = code.width();
    let quiet = 4;
    let total = width + quiet * 2;
    let mut svg = format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" viewBox=\"0 0 {0} {0}\" shape-rendering=\"crispEdges\">\
         <rect width=\"100%\" height=\"100%\" fill=\"#f8fafc\"/>",
        total
    );
    for y in 0..width {
        for x in 0..width {
            if code[(x, y)] == Color::Dark {
                svg.push_str(&format!(
                    "<rect x=\"{}\" y=\"{}\" width=\"1\" height=\"1\" fill=\"#090d16\"/>",
                    x + quiet,
                    y + quiet
                ));
            }
        }
    }
    svg.push_str("</svg>");

    let mut resp = (StatusCode::OK, svg).into_response();
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("image/svg+xml"),
    );
    resp
}

async fn ws_controller_upgrade(
    ws: WebSocketUpgrade,
    State(runtime): State<AppRuntime>,
) -> Response {
    ws.on_upgrade(move |socket| handle_controller_ws(socket, runtime))
}

async fn handle_controller_ws(socket: WebSocket, runtime: AppRuntime) {
    let (mut ws_tx, mut ws_rx) = socket.split();
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<ServerMessage>();

    let writer = tokio::spawn(async move {
        while let Some(msg) = out_rx.recv().await {
            if let Ok(bytes) = encode(&msg) {
                if ws_tx.send(Message::Binary(bytes.into())).await.is_err() {
                    break;
                }
            }
        }
    });

    let mut player_id = None;

    while let Some(Ok(frame)) = ws_rx.next().await {
        match frame {
            Message::Binary(bytes) => match decode::<ClientMessage>(&bytes) {
                Ok(ClientMessage::Hello {
                    protocol_version,
                    token,
                    reconnect_id,
                }) => {
                    if player_id.is_some() {
                        continue;
                    }
                    match runtime
                        .handle_hello(
                            protocol_version,
                            &token,
                            reconnect_id.as_deref(),
                            out_tx.clone(),
                        )
                        .await
                    {
                        Ok(pid) => player_id = Some(pid),
                        Err(message) => {
                            let _ = out_tx.send(ServerMessage::Error { message });
                            break;
                        }
                    }
                }
                Ok(other) => {
                    if let Some(pid) = player_id {
                        runtime.handle_message(pid, other).await;
                    } else {
                        let _ = out_tx.send(ServerMessage::Error {
                            message: "Must send Hello before other messages.".into(),
                        });
                    }
                }
                Err(err) => {
                    tracing::debug!("Malformed binary WS message: {}", err);
                }
            },
            Message::Close(_) => break,
            _ => {}
        }
    }

    if let Some(pid) = player_id {
        runtime.handle_disconnect(pid).await;
    }
    writer.abort();
}

async fn ws_tv_upgrade(ws: WebSocketUpgrade, State(runtime): State<AppRuntime>) -> Response {
    ws.on_upgrade(move |socket| handle_tv_ws(socket, runtime))
}

async fn handle_tv_ws(mut socket: WebSocket, runtime: AppRuntime) {
    // Immediately send current TV snapshot on connect.
    if let Ok(initial) = serde_json::to_string(&runtime.current_tv_snapshot()) {
        if socket.send(Message::Text(initial.into())).await.is_err() {
            return;
        }
    }

    let mut rx = runtime.subscribe_tv();
    loop {
        tokio::select! {
            msg = rx.recv() => {
                match msg {
                    Ok(json) => {
                        if socket.send(Message::Text(json.into())).await.is_err() {
                            break;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                }
            }
            incoming = socket.recv() => {
                if incoming.is_none() || matches!(incoming, Some(Ok(Message::Close(_)))) {
                    break;
                }
            }
        }
    }
}
