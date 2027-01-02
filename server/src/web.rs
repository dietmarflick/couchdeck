use crate::admin::{AdminAuth, LoginError, ADMIN_COOKIE_NAME};
use crate::assets::lookup_asset;
use crate::engine::EngineController;
use crate::runtime::AppRuntime;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::{SinkExt, StreamExt};
use protocol::{decode, encode, ClientMessage, ServerMessage};
use qrcode::{Color, QrCode};
use serde::Deserialize;
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use tokio::net::TcpListener;
use tokio::sync::mpsc;

#[derive(Clone)]
pub struct WebState {
    pub runtime: AppRuntime,
    pub engine: Arc<EngineController>,
    pub admin: Arc<AdminAuth>,
}

pub fn build_router(state: WebState) -> Router {
    Router::new()
        .route("/", get(serve_root))
        .route("/admin", get(serve_admin_page))
        .route("/tv", get(serve_tv_page))
        .route("/health", get(serve_health))
        .route("/api/qr.svg", get(serve_qr_svg))
        .route("/api/tracks.json", get(serve_tracks_json))
        .route("/api/admin/status", get(serve_admin_status))
        .route("/api/admin/login", post(serve_admin_login))
        .route("/api/admin/logout", post(serve_admin_logout))
        .route("/api/admin/start", post(serve_admin_start))
        .route("/api/admin/stop", post(serve_admin_stop))
        .route("/api/admin/abort", post(serve_admin_abort))
        .route("/ws", get(ws_controller_upgrade))
        .route("/ws/tv", get(ws_tv_upgrade))
        .route("/{*path}", get(serve_static))
        .with_state(state)
}

/// Starts the Axum server with `TCP_NODELAY` enabled on every accepted client
/// socket to minimize WebSocket input latency on LAN Wi-Fi.
pub async fn serve(bind_addr: SocketAddr, state: WebState) -> Result<(), std::io::Error> {
    let listener = TcpListener::bind(bind_addr).await?;
    let router = build_router(state);

    let sock_ref = socket2::SockRef::from(&listener);
    let _ = sock_ref.set_tcp_nodelay(true);

    axum::serve(listener, router).await
}

/// `/?token=...` (scanned from TV QR) serves the mobile WASM controller (`index.html`).
/// Opening `http://<pi-ip>:8811/` directly serves the Admin standby/control portal (`admin.html`).
async fn serve_root(Query(params): Query<HashMap<String, String>>) -> Response {
    if params
        .get("token")
        .map(|t| !t.trim().is_empty())
        .unwrap_or(false)
    {
        asset_response("index.html")
    } else {
        asset_response("admin.html")
    }
}

async fn serve_admin_page() -> Response {
    asset_response("admin.html")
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

async fn serve_health(State(state): State<WebState>) -> impl IntoResponse {
    let tv = state.runtime.current_tv_snapshot();
    Json(serde_json::json!({
        "status": "ok",
        "version": env!("CARGO_PKG_VERSION"),
        "engine_running": tv.engine_running,
        "phase": format!("{:?}", tv.lobby.phase),
        "players": tv.lobby.players.len(),
        "selected_game": tv.lobby.selected_game.display_name(),
    }))
}

async fn serve_tracks_json() -> impl IntoResponse {
    Json(protocol::tracks::all_tracks())
}

fn cookie_header_str(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::COOKIE).and_then(|v| v.to_str().ok())
}

async fn build_admin_status_json(state: &WebState, authenticated: bool) -> serde_json::Value {
    let tv = state.runtime.current_tv_snapshot();
    let host_url = if authenticated && tv.engine_running {
        let (h_url, _) = state.runtime.tokens_and_urls().await;
        Some(h_url)
    } else {
        None
    };

    serde_json::json!({
        "authenticated": authenticated,
        "password_configured": state.admin.is_configured(),
        "engine_running": tv.engine_running,
        "version": env!("CARGO_PKG_VERSION"),
        "phase": format!("{:?}", tv.lobby.phase),
        "selected_game": tv.lobby.selected_game.display_name(),
        "players": tv.lobby.players.len(),
        "host_url": host_url,
    })
}

async fn serve_admin_status(State(state): State<WebState>, headers: HeaderMap) -> Response {
    let authed = state
        .admin
        .is_authenticated_cookie(cookie_header_str(&headers));
    let body = build_admin_status_json(&state, authed).await;
    (StatusCode::OK, Json(body)).into_response()
}

#[derive(Deserialize)]
struct LoginRequest {
    password: String,
}

async fn serve_admin_login(
    State(state): State<WebState>,
    Json(req): Json<LoginRequest>,
) -> Response {
    match state.admin.login(&req.password) {
        Ok(token) => {
            let cookie = format!(
                "{}={}; HttpOnly; SameSite=Strict; Path=/; Max-Age=86400",
                ADMIN_COOKIE_NAME, token
            );
            let mut resp =
                (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
            if let Ok(hv) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, hv);
            }
            resp
        }
        Err(LoginError::NotConfigured) => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "Master password is not configured." })),
        )
            .into_response(),
        Err(LoginError::RateLimited) => (
            StatusCode::TOO_MANY_REQUESTS,
            Json(
                serde_json::json!({ "error": "Too many failed attempts. Please wait 30 seconds." }),
            ),
        )
            .into_response(),
        Err(LoginError::InvalidPassword) => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Invalid master password." })),
        )
            .into_response(),
    }
}

async fn serve_admin_logout(State(state): State<WebState>, headers: HeaderMap) -> Response {
    state.admin.logout_cookie(cookie_header_str(&headers));
    let clear_cookie = format!(
        "{}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0",
        ADMIN_COOKIE_NAME
    );
    let mut resp = (StatusCode::OK, Json(serde_json::json!({ "ok": true }))).into_response();
    if let Ok(hv) = HeaderValue::from_str(&clear_cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, hv);
    }
    resp
}

async fn serve_admin_start(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if !state
        .admin
        .is_authenticated_cookie(cookie_header_str(&headers))
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Authentication required." })),
        )
            .into_response();
    }
    state.engine.start().await;
    let body = build_admin_status_json(&state, true).await;
    (StatusCode::OK, Json(body)).into_response()
}

async fn serve_admin_stop(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if !state
        .admin
        .is_authenticated_cookie(cookie_header_str(&headers))
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Authentication required." })),
        )
            .into_response();
    }
    state.engine.stop(true).await;
    let body = build_admin_status_json(&state, true).await;
    (StatusCode::OK, Json(body)).into_response()
}

async fn serve_admin_abort(State(state): State<WebState>, headers: HeaderMap) -> Response {
    if !state
        .admin
        .is_authenticated_cookie(cookie_header_str(&headers))
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({ "error": "Authentication required." })),
        )
            .into_response();
    }
    state.runtime.admin_abort_game().await;
    let body = build_admin_status_json(&state, true).await;
    (StatusCode::OK, Json(body)).into_response()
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

async fn ws_controller_upgrade(ws: WebSocketUpgrade, State(state): State<WebState>) -> Response {
    ws.on_upgrade(move |socket| handle_controller_ws(socket, state.runtime))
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
        let _ = ws_tx.send(Message::Close(None)).await;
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
    drop(out_tx);
    let _ = writer.await;
}

async fn ws_tv_upgrade(ws: WebSocketUpgrade, State(state): State<WebState>) -> Response {
    ws.on_upgrade(move |socket| handle_tv_ws(socket, state.runtime))
}

async fn handle_tv_ws(mut socket: WebSocket, runtime: AppRuntime) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioHandle;
    use crate::engine::EngineOptions;

    fn test_state() -> WebState {
        let audio = AudioHandle::detached();
        let (runtime, tv_scene, tv_wakeup) =
            AppRuntime::new("http://127.0.0.1:8811".into(), audio.clone());
        let engine = EngineController::new(
            runtime.clone(),
            tv_scene,
            tv_wakeup,
            audio,
            EngineOptions {
                headless: true,
                drm_device: None,
                no_audio: true,
            },
        );
        let admin = Arc::new(AdminAuth::from_config(None, Some("secret123")).unwrap());
        WebState {
            runtime,
            engine,
            admin,
        }
    }

    #[tokio::test]
    async fn admin_endpoints_require_login_and_control_engine() {
        let state = test_state();

        // Unauthenticated start -> 401
        let resp = serve_admin_start(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
        assert!(!state.engine.is_running());

        // Login with wrong password -> 401
        let bad = serve_admin_login(
            State(state.clone()),
            Json(LoginRequest {
                password: "wrong".into(),
            }),
        )
        .await;
        assert_eq!(bad.status(), StatusCode::UNAUTHORIZED);

        // Login with right password -> 200 + Set-Cookie
        let ok = serve_admin_login(
            State(state.clone()),
            Json(LoginRequest {
                password: "secret123".into(),
            }),
        )
        .await;
        assert_eq!(ok.status(), StatusCode::OK);
        let set_cookie = ok
            .headers()
            .get(header::SET_COOKIE)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        let cookie_pair = set_cookie.split(';').next().unwrap();

        let mut authed_headers = HeaderMap::new();
        authed_headers.insert(header::COOKIE, HeaderValue::from_str(cookie_pair).unwrap());

        // Start engine -> 200 & running
        let started = serve_admin_start(State(state.clone()), authed_headers.clone()).await;
        assert_eq!(started.status(), StatusCode::OK);
        assert!(state.engine.is_running());

        // Start a 1P Top-Down Racer match and abort it via authenticated admin endpoint
        let (_host_url, join_url) = state.runtime.tokens_and_urls().await;
        let join_token = join_url.split("token=").nth(1).unwrap().to_string();
        let (tx, _rx) = mpsc::unbounded_channel();
        let pid = state
            .runtime
            .handle_hello(protocol::PROTOCOL_VERSION, &join_token, None, tx)
            .await
            .unwrap();
        state
            .runtime
            .handle_message(
                pid,
                ClientMessage::SetName {
                    name: "Solo".into(),
                },
            )
            .await;
        state
            .runtime
            .handle_message(
                pid,
                ClientMessage::SelectGame {
                    game_id: protocol::GameId::TopDownRacer,
                },
            )
            .await;
        state
            .runtime
            .handle_message(pid, ClientMessage::StartGame)
            .await;
        assert_eq!(
            state.runtime.current_tv_snapshot().lobby.phase,
            protocol::LobbyPhase::Playing
        );

        // Unauthenticated abort -> 401 (match stays running)
        let unauth_abort = serve_admin_abort(State(state.clone()), HeaderMap::new()).await;
        assert_eq!(unauth_abort.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            state.runtime.current_tv_snapshot().lobby.phase,
            protocol::LobbyPhase::Playing
        );

        // Authenticated abort -> 200 & returns match to Lobby
        let auth_abort = serve_admin_abort(State(state.clone()), authed_headers.clone()).await;
        assert_eq!(auth_abort.status(), StatusCode::OK);
        assert_eq!(
            state.runtime.current_tv_snapshot().lobby.phase,
            protocol::LobbyPhase::Lobby
        );

        // Stop engine -> 200 & standby
        let stopped = serve_admin_stop(State(state.clone()), authed_headers.clone()).await;
        assert_eq!(stopped.status(), StatusCode::OK);
        assert!(!state.engine.is_running());
    }
}
