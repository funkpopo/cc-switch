//! Axum HTTP/SSE 局域网伴侣服务与路由装配。

use axum::{
    extract::State,
    http::StatusCode,
    middleware,
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
    Json, Router,
};
use futures::stream::Stream;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::watch;

use crate::settings::get_settings;

use super::{
    config::now_millis, discovery, guard, pairing::PinVerifyError, routes_auth, routes_usage,
    LanCompanionManager, LanPushEvent,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PingResponse {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub app_version: String,
    pub http_port: u16,
    pub pairing_open: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairRequest {
    pub pin: String,
    pub client_id: String,
    pub client_name: String,
    #[serde(default)]
    pub platform: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairResponse {
    pub token: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub app_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfoResponse {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub app_version: String,
    pub server_time: i64,
    pub quota_display: String,
    pub show_quota_pace: bool,
}

pub fn build_router(manager: LanCompanionManager) -> Router {
    let public = Router::new()
        .route("/api/v1/ping", get(handle_ping))
        .route("/api/v1/pair", post(handle_pair));

    let protected = Router::new()
        .route("/api/v1/info", get(handle_info))
        .route("/api/v1/auth/overview", get(routes_auth::get_auth_overview))
        .route("/api/v1/auth/refresh", post(routes_auth::post_auth_refresh))
        .route("/api/v1/auth/avatar", get(routes_auth::get_auth_avatar))
        .route(
            "/api/v1/usage/overview",
            get(routes_usage::get_usage_overview),
        )
        .route("/api/v1/events", get(handle_events))
        .route_layer(middleware::from_fn_with_state(
            manager.clone(),
            guard::auth_middleware,
        ));

    Router::new()
        .merge(public)
        .merge(protected)
        .layer(middleware::from_fn(guard::lan_only_middleware))
        .with_state(manager)
}

async fn handle_ping(State(manager): State<LanCompanionManager>) -> Json<PingResponse> {
    Json(manager.ping_info().await)
}

async fn handle_pair(
    State(manager): State<LanCompanionManager>,
    Json(body): Json<PairRequest>,
) -> Result<Json<PairResponse>, (StatusCode, String)> {
    if body.client_id.trim().is_empty() {
        return Err((StatusCode::BAD_REQUEST, "clientId is required".to_string()));
    }
    match manager.pair_device(&body).await {
        Ok(resp) => Ok(Json(resp)),
        Err(PinVerifyError::NotOpen) => Err((
            StatusCode::FORBIDDEN,
            "Pairing window is not open on desktop".to_string(),
        )),
        Err(PinVerifyError::WrongPin) => {
            Err((StatusCode::UNAUTHORIZED, "Invalid pairing code".to_string()))
        }
        Err(PinVerifyError::LockedOut) => Err((
            StatusCode::TOO_MANY_REQUESTS,
            "Too many failed attempts; pairing code invalidated".to_string(),
        )),
    }
}

async fn handle_info(State(manager): State<LanCompanionManager>) -> Json<InfoResponse> {
    let ping = manager.ping_info().await;
    let settings = get_settings();
    let quota_display = settings
        .quota_display
        .unwrap_or_else(|| "left".to_string());
    let show_quota_pace = settings.quota_pace_display.as_deref() != Some("off")
        && settings.quota_pace_display.as_deref() != Some("tray");
    Json(InfoResponse {
        device_id: ping.device_id,
        device_name: ping.device_name,
        platform: ping.platform,
        app_version: ping.app_version,
        server_time: now_millis(),
        quota_display,
        show_quota_pace,
    })
}

async fn handle_events(
    State(manager): State<LanCompanionManager>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut rx = manager.subscribe_events();
    let stream = async_stream::stream! {
        loop {
            match rx.recv().await {
                Ok(LanPushEvent { kind, ts }) => {
                    if let Ok(data) = serde_json::to_string(&serde_json::json!({
                        "kind": kind,
                        "ts": ts,
                    })) {
                        yield Ok(Event::default().event("update").data(data));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20)))
}

pub struct ServerHandle {
    shutdown_tx: watch::Sender<bool>,
}

impl ServerHandle {
    pub fn stop(&self) {
        let _ = self.shutdown_tx.send(true);
    }
}

pub async fn start_servers(
    port: u16,
    manager: LanCompanionManager,
) -> Result<ServerHandle, String> {
    let bind_addr = format!("0.0.0.0:{port}");
    let listener = TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| format!("Failed to bind HTTP {bind_addr}: {e}"))?;

    let udp_socket = UdpSocket::bind(&bind_addr)
        .await
        .map_err(|e| format!("Failed to bind UDP {bind_addr}: {e}"))?;
    let _ = udp_socket.set_broadcast(true);

    let (shutdown_tx, shutdown_rx_http) = watch::channel(false);
    let shutdown_rx_udp = shutdown_tx.subscribe();

    let app = build_router(manager.clone());
    let mgr_udp = manager.clone();

    tokio::spawn(async move {
        let mut rx = shutdown_rx_http;
        let server = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = rx.changed().await;
        });
        if let Err(err) = server.await {
            log::warn!("[lan-companion] HTTP server exited with error: {err}");
        }
    });

    tokio::spawn(discovery::run_udp_responder(
        udp_socket,
        mgr_udp,
        shutdown_rx_udp,
    ));

    log::info!("[lan-companion] 服务已启动于 {bind_addr} (HTTP/SSE + UDP discovery)");
    Ok(ServerHandle { shutdown_tx })
}
