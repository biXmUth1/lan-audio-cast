pub mod auth;
pub mod discovery;
pub mod network;
pub mod udp_audio;

use axum::{
    body::Body,
    extract::{
        ws::{rejection::WebSocketUpgradeRejection, CloseFrame, Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path, Query, Request, State,
    },
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use bytes::{BufMut, Bytes, BytesMut};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, warn};
use uuid::Uuid;

use crate::audio::delay::GlideSpeed;
use crate::audio::devices::list_audio_devices;
use crate::audio::{preferred_virtual_sink, server_now_us, AudioDeviceInfo};
use crate::server::auth::{
    extract_device_id_header, extract_header_token, extract_session_cookie,
    is_legacy_mobile_user_agent, verify_cookie_http_origin, verify_cookie_ws_origin,
    verify_pair_request_origin, PairOutcome, PairingSnapshot, TokenCheck,
    ACCESS_CONTROL_ONLY_NOTICE, MIN_CLIENT_VERSION, PROTOCOL_VERSION, SESSION_COOKIE_NAME,
};
use crate::server::discovery::DISCOVERY_PORT;
use crate::server::network::{generate_qr_svg, list_lan_interfaces, NetworkInterfaceInfo};
use crate::server::udp_audio::UDP_AUDIO_PORT;
use crate::stream::hub::{
    AppState, BroadcastStatusSnapshot, ClientInfo, ClientMode, ClientTelemetry, KickReason,
    StartBroadcastRequest,
};

const LISTENER_HTML: &str = include_str!("../../web/listener.html");
const ADMIN_HTML: &str = include_str!("../../web/admin.html");

const DESKTOP_ONLY_NOTICE_HTML: &str = r#"<!DOCTYPE html>
<html lang="en"><head><meta charset="utf-8"><title>LAN Audio Cast</title>
<style>
  body { margin:0; min-height:100vh; display:grid; place-items:center; background:#000000; color:#f4f4f5;
         font-family:-apple-system,BlinkMacSystemFont,'Segoe UI',Roboto,sans-serif; padding:24px; }
  .box { max-width:440px; text-align:center; background:#0e0e10; border:1px solid rgba(255,255,255,0.35);
         border-radius:6px; padding:24px 22px; }
  h1 { margin:0 0 10px; font-size:1.15rem; color:#ffffff; }
  p { margin:0; color:#9ca3af; line-height:1.55; font-size:0.9rem; }
</style></head>
<body><div class="box">
  <h1>Desktop App Only</h1>
  <p>LAN Audio Cast host controls run inside the standalone Windows desktop window, not in a web browser. Open the window from your taskbar or System Tray.</p>
</div></body></html>"#;

pub fn build_router(state: Arc<AppState>) -> Router {
    let admin_routes = Router::new()
        .route("/admin", get(serve_admin_html))
        .route("/api/admin/state", get(admin_get_state))
        .route("/api/admin/start", post(admin_start_broadcast))
        .route("/api/admin/stop", post(admin_stop_broadcast))
        .route("/api/admin/gain", post(admin_set_gain))
        .route("/api/admin/delay", post(admin_set_delay))
        .route("/api/admin/sync-delay", post(admin_set_sync_delay))
        .route("/api/admin/window-prefs", post(admin_set_window_prefs))
        .route("/api/admin/kick/{id}", post(admin_kick_client))
        .route("/api/admin/pairing/config", post(admin_pairing_config))
        .route("/api/admin/pairing/forget-all", post(admin_pairing_forget_all))
        .route("/api/admin/pairing/allow/{id}", post(admin_pairing_allow))
        .route("/api/admin/qr", get(admin_get_qr))
        .route("/ws/admin", get(admin_ws_handler))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            desktop_only_middleware,
        ));

    Router::new()
        .route("/", get(serve_listener_html))
        .route("/api/status", get(public_status))
        .route("/api/pair", post(pair_handler))
        .route("/stream.mp3", get(stream_mp3_handler))
        .route("/ws/audio", get(ws_audio_handler))
        .merge(admin_routes)
        .with_state(state)
}

async fn desktop_only_middleware(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    req: Request,
    next: Next,
) -> Response {
    let ip = addr.ip().to_canonical();
    if !ip.is_loopback() {
        warn!("Blocked non-local admin request from {addr}");
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "Host controls are restricted to the local desktop application."
            })),
        )
            .into_response();
    }

    let header_token = req
        .headers()
        .get("x-desktop-token")
        .and_then(|v| v.to_str().ok());
    let query_token = req.uri().query().and_then(extract_token_query);

    let provided = header_token.or(query_token);
    if provided != Some(state.desktop_token.as_str()) {
        if req.uri().path() == "/admin" {
            return (StatusCode::FORBIDDEN, Html(DESKTOP_ONLY_NOTICE_HTML)).into_response();
        }
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "Host API requires the native LAN Audio Cast desktop window."
            })),
        )
            .into_response();
    }

    next.run(req).await
}

fn extract_token_query(query: &str) -> Option<&str> {
    for pair in query.split('&') {
        if let Some(val) = pair.strip_prefix("token=") {
            return Some(val);
        }
    }
    None
}

async fn serve_listener_html() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")],
        Html(LISTENER_HTML),
    )
        .into_response()
}

async fn serve_admin_html() -> Response {
    (
        [(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")],
        Html(ADMIN_HTML),
    )
        .into_response()
}

#[derive(Deserialize, Default)]
struct StatusQuery {
    #[allow(dead_code)]
    check_kick: Option<u8>,
}

#[derive(Serialize)]
struct PublicStatusResponse {
    version: &'static str,
    protocol_version: u32,
    host_id: String,
    pin_required: bool,
    paired: bool,
    blocked: bool,
    live: bool,
    sample_rate: u32,
    channels: u16,
    sync_delay_ms: u32,
    auto_sync_delay: bool,
    master_delay_ms: u32,
    mp3_available: bool,
    client_count: usize,
    kicked: bool,
}

async fn public_status(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(_query): Query<StatusQuery>,
    headers: HeaderMap,
) -> Json<PublicStatusResponse> {
    let snap = state.status_snapshot();
    let header_dev = extract_device_id_header(&headers);
    let mut blocked = state.pairing.is_blocked(addr.ip(), header_dev.as_deref());
    let pin_required = state.pairing.pin_required();
    let paired = if blocked {
        false
    } else if !pin_required {
        true
    } else if let Some(tok) = extract_header_token(&headers) {
        match state
            .pairing
            .validate_token(&tok, addr.ip(), header_dev.as_deref())
        {
            TokenCheck::Valid { .. } => true,
            TokenCheck::Blocked => {
                blocked = true;
                false
            }
            TokenCheck::InvalidOrRevoked => false,
        }
    } else if let Some(cookie_tok) = extract_session_cookie(&headers) {
        if verify_pair_request_origin(&headers) {
            match state
                .pairing
                .validate_token(&cookie_tok, addr.ip(), header_dev.as_deref())
            {
                TokenCheck::Valid { .. } => true,
                TokenCheck::Blocked => {
                    blocked = true;
                    false
                }
                TokenCheck::InvalidOrRevoked => false,
            }
        } else {
            false
        }
    } else {
        false
    };
    Json(PublicStatusResponse {
        version: env!("CARGO_PKG_VERSION"),
        protocol_version: PROTOCOL_VERSION,
        host_id: state.pairing.host_id(),
        pin_required,
        paired,
        blocked,
        live: snap.live,
        sample_rate: snap.sample_rate,
        channels: snap.channels,
        sync_delay_ms: snap.sync_delay_ms,
        auto_sync_delay: snap.auto_sync_delay,
        master_delay_ms: snap.master_delay_ms,
        mp3_available: snap.mp3_available,
        client_count: snap.client_count,
        kicked: blocked,
    })
}

#[derive(Deserialize)]
struct PairRequest {
    pin: String,
    #[serde(default)]
    device_id: Option<String>,
    #[serde(default)]
    device_name: Option<String>,
}

async fn pair_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(req): Json<PairRequest>,
) -> Response {
    if !verify_pair_request_origin(&headers) {
        warn!("Blocked cross-origin /api/pair attempt from {addr}");
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "Cross-origin pairing request rejected.",
                "code": "origin_forbidden"
            })),
        )
            .into_response();
    }

    let dev_id_from_header = extract_device_id_header(&headers);
    let effective_dev_id = req.device_id.as_deref().or(dev_id_from_header.as_deref());
    let ua_fallback = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(crate::stream::hub::parse_user_agent);
    let effective_name = req.device_name.as_deref().or(ua_fallback.as_deref());

    match state
        .pairing
        .try_pair(addr.ip(), &req.pin, effective_dev_id, effective_name)
    {
        PairOutcome::Paired {
            token,
            host_id,
            device_id,
            snapshot,
        } => {
            state.notify_pairing_updated(snapshot);
            let cookie = format!(
                "{SESSION_COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age=31536000"
            );
            let mut resp = (
                StatusCode::OK,
                Json(serde_json::json!({
                    "paired": true,
                    "token": token,
                    "host_id": host_id,
                    "device_id": device_id,
                    "protocol_version": PROTOCOL_VERSION,
                    "notice": ACCESS_CONTROL_ONLY_NOTICE
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&cookie) {
                resp.headers_mut().insert(header::SET_COOKIE, val);
            }
            resp
        }
        PairOutcome::Blocked => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": "This device was blocked by the host. Allow it on the desktop app first.",
                "code": "blocked",
                "kicked": true
            })),
        )
            .into_response(),
        PairOutcome::RateLimited {
            retry_after_secs,
            scope,
        } => {
            let msg = if scope == "global" {
                format!(
                    "Too many failed pairing attempts across the network. Wait {retry_after_secs}s and try again."
                )
            } else {
                format!(
                    "Too many incorrect PIN attempts from this device. Wait {retry_after_secs}s and try again."
                )
            };
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": msg,
                    "code": "rate_limited",
                    "scope": scope,
                    "retry_after_secs": retry_after_secs
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            resp
        }
        PairOutcome::InvalidPin => (
            StatusCode::UNAUTHORIZED,
            Json(serde_json::json!({
                "error": "Incorrect pairing PIN.",
                "code": "invalid_pin"
            })),
        )
            .into_response(),
    }
}

enum ListenerAuthResult {
    Allowed { device_id: Option<String> },
    Blocked,
    OriginForbidden,
    LegacyUpdateRequired,
    Unauthorized,
}

fn authenticate_listener_request(
    state: &AppState,
    addr: SocketAddr,
    headers: &HeaderMap,
    is_ws: bool,
) -> ListenerAuthResult {
    let header_dev_id = extract_device_id_header(headers);
    if state
        .pairing
        .is_blocked(addr.ip(), header_dev_id.as_deref())
    {
        return ListenerAuthResult::Blocked;
    }

    if !state.pairing.pin_required() {
        return ListenerAuthResult::Allowed {
            device_id: header_dev_id,
        };
    }

    if let Some(tok) = extract_header_token(headers) {
        return match state
            .pairing
            .validate_token(&tok, addr.ip(), header_dev_id.as_deref())
        {
            TokenCheck::Valid { device_id, .. } => ListenerAuthResult::Allowed {
                device_id: Some(device_id),
            },
            TokenCheck::Blocked => ListenerAuthResult::Blocked,
            TokenCheck::InvalidOrRevoked => ListenerAuthResult::Unauthorized,
        };
    }

    if let Some(cookie_tok) = extract_session_cookie(headers) {
        let origin_ok = if is_ws {
            verify_cookie_ws_origin(headers)
        } else {
            verify_cookie_http_origin(headers)
        };
        if !origin_ok {
            warn!(
                "Rejected cookie-authenticated listener request from {addr} due to invalid/missing Origin"
            );
            return ListenerAuthResult::OriginForbidden;
        }
        return match state
            .pairing
            .validate_token(&cookie_tok, addr.ip(), header_dev_id.as_deref())
        {
            TokenCheck::Valid { device_id, .. } => ListenerAuthResult::Allowed {
                device_id: Some(device_id),
            },
            TokenCheck::Blocked => ListenerAuthResult::Blocked,
            TokenCheck::InvalidOrRevoked => ListenerAuthResult::Unauthorized,
        };
    }

    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    if is_ws && is_legacy_mobile_user_agent(ua) {
        return ListenerAuthResult::LegacyUpdateRequired;
    }

    ListenerAuthResult::Unauthorized
}

fn auth_error_response(result: ListenerAuthResult, ua: Option<&str>) -> Response {
    match result {
        ListenerAuthResult::Blocked => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "kicked": true,
                "blocked": true,
                "code": "blocked",
                "error": "This device was blocked by the host. Allow it on the desktop app to reconnect."
            })),
        )
            .into_response(),
        ListenerAuthResult::OriginForbidden => (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "code": "origin_forbidden",
                "error": "Cross-origin cookie request rejected."
            })),
        )
            .into_response(),
        ListenerAuthResult::Unauthorized | ListenerAuthResult::LegacyUpdateRequired => {
            let legacy = is_legacy_mobile_user_agent(ua);
            let msg = if legacy {
                format!(
                    "This host requires a pairing PIN. Please update LAN Audio Cast to v{MIN_CLIENT_VERSION}+."
                )
            } else {
                format!(
                    "Pairing PIN required. Pair with the desktop PIN or update LAN Audio Cast to v{MIN_CLIENT_VERSION}+."
                )
            };
            let code = if legacy {
                "update_required"
            } else {
                "auth_required"
            };
            let mut resp = (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({
                    "code": code,
                    "error": msg,
                    "min_client_version": MIN_CLIENT_VERSION,
                    "protocol_version": PROTOCOL_VERSION
                })),
            )
                .into_response();
            resp.headers_mut().insert(
                "x-lanaudiocast-min-version",
                HeaderValue::from_static(MIN_CLIENT_VERSION),
            );
            resp
        }
        ListenerAuthResult::Allowed { .. } => StatusCode::OK.into_response(),
    }
}

#[derive(Deserialize, Default)]
struct StreamMp3Query {
    #[allow(dead_code)]
    manual: Option<u8>,
}

async fn stream_mp3_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(_query): Query<StreamMp3Query>,
    headers: HeaderMap,
) -> Response {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());

    let device_id = match authenticate_listener_request(&state, addr, &headers, false) {
        ListenerAuthResult::Allowed { device_id } => device_id,
        err => return auth_error_response(err, ua),
    };

    if !state.is_mp3_available() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "MP3 Radio Mode unavailable: ffmpeg not found on host PATH.",
        )
            .into_response();
    }
    if !state.is_live() {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            "Host is not currently broadcasting.",
        )
            .into_response();
    }

    let (client_id, mut kick_rx) =
        state.register_client(addr.ip(), ua, ClientMode::PocketMp3, device_id);
    let mut mp3_rx = state.mp3_tx.subscribe();
    let mut shutdown_rx = state.subscribe_shutdown();

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let state_clone = Arc::clone(&state);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;

                _ = &mut kick_rx => {
                    debug!("MP3 client {client_id} disconnected by host");
                    break;
                }
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                chunk = mp3_rx.recv() => {
                    match chunk {
                        Ok(bytes) => {
                            let sent = tokio::time::timeout(
                                Duration::from_secs(6),
                                tx.send(Ok(bytes)),
                            )
                            .await;
                            if !matches!(sent, Ok(Ok(()))) {
                                debug!("MP3 client {client_id} write stalled or closed");
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            debug!("MP3 client {client_id} lagged by {n} chunks");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }

            if !state_clone.is_live() {
                break;
            }
        }
        state_clone.unregister_client(client_id);
    });

    let body = Body::from_stream(ReceiverStream::new(rx));
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "audio/mpeg")
        .header(header::CACHE_CONTROL, "no-store, no-cache, must-revalidate")
        .header(header::PRAGMA, "no-cache")
        .header("X-Accel-Buffering", "no")
        .body(body)
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

async fn ws_audio_handler(
    ws: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    match authenticate_listener_request(&state, addr, &headers, true) {
        ListenerAuthResult::Allowed { device_id } => match ws {
            Ok(upgrade) => {
                upgrade.on_upgrade(move |socket| handle_ws_audio(socket, state, addr, ua, device_id))
            }
            Err(rejection) => rejection.into_response(),
        },
        ListenerAuthResult::LegacyUpdateRequired => match ws {
            Ok(upgrade) => upgrade.on_upgrade(handle_legacy_ws_update_notice),
            Err(_) => auth_error_response(ListenerAuthResult::LegacyUpdateRequired, ua.as_deref()),
        },
        err => auth_error_response(err, ua.as_deref()),
    }
}

/// Legacy pre-0.4.0 mobile apps do not understand HTTP 401 PIN flows, but do display `kicked`
/// reasons cleanly and stop auto-reconnecting. Send a single update notice and close immediately
/// without registering the client or exposing any audio/UDP tokens.
async fn handle_legacy_ws_update_notice(mut socket: WebSocket) {
    let notice = serde_json::json!({
        "type": "kicked",
        "code": "update_required",
        "min_client_version": MIN_CLIENT_VERSION,
        "reason": format!(
            "This host requires a pairing PIN. Please update LAN Audio Cast to v{MIN_CLIENT_VERSION}+."
        ),
    })
    .to_string();
    let _ = ws_send_timeout(&mut socket, Message::Text(notice.into())).await;
    let _ = ws_send_timeout(
        &mut socket,
        Message::Close(Some(CloseFrame {
            code: 4000,
            reason: "update_required".into(),
        })),
    )
    .await;
}

#[derive(Deserialize)]
struct SyncPingMessage {
    #[serde(rename = "type")]
    msg_type: String,
    t1: f64,
}

#[derive(Deserialize)]
struct ClientTelemetryMessage {
    #[serde(rename = "type")]
    msg_type: String,
    client_kind: String,
    #[serde(default)]
    device_name: Option<String>,
    output_route: String,
    #[serde(default)]
    output_name: Option<String>,
    hw_latency_ms: f32,
    sync_error_ms: f32,
    rtt_ms: f32,
}

fn handle_client_telemetry_text(text: &str) -> Option<ClientTelemetry> {
    let msg: ClientTelemetryMessage = serde_json::from_str(text).ok()?;
    if msg.msg_type != "client_telemetry" {
        return None;
    }
    let clean_f32 = |v: f32, lo: f32, hi: f32| {
        if v.is_finite() {
            v.clamp(lo, hi)
        } else {
            0.0
        }
    };
    Some(ClientTelemetry {
        client_kind: msg.client_kind.chars().take(24).collect(),
        device_name: msg
            .device_name
            .map(|s| s.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty()),
        output_route: msg.output_route.chars().take(24).collect(),
        output_name: msg
            .output_name
            .map(|s| s.trim().chars().take(48).collect::<String>())
            .filter(|s| !s.is_empty()),
        hw_latency_ms: clean_f32(msg.hw_latency_ms, 0.0, 2000.0),
        sync_error_ms: clean_f32(msg.sync_error_ms, -2000.0, 2000.0),
        rtt_ms: clean_f32(msg.rtt_ms, 0.0, 5000.0),
    })
}

fn encode_audio_ws_frame(seq: u32, sample_rate: u32, capture_ts_us: i64, pcm_bytes: &[u8]) -> Bytes {
    let mut frame = BytesMut::with_capacity(16 + pcm_bytes.len());
    frame.put_u32_le(seq);
    frame.put_u32_le(sample_rate);
    frame.put_i64_le(capture_ts_us);
    frame.put_slice(pcm_bytes);
    frame.freeze()
}

fn handle_sync_ping_text(text: &str, t2_us: i64, sync_delay_ms: u32) -> Option<String> {
    let ping: SyncPingMessage = serde_json::from_str(text).ok()?;
    if ping.msg_type != "sync_ping" {
        return None;
    }
    let t3_us = server_now_us();
    Some(
        serde_json::json!({
            "type": "sync_pong",
            "t1": ping.t1,
            "t2": t2_us as f64 / 1000.0,
            "t3": t3_us as f64 / 1000.0,
            "sync_delay_ms": sync_delay_ms,
        })
        .to_string(),
    )
}

async fn ws_send_timeout(socket: &mut WebSocket, msg: Message) -> bool {
    matches!(
        tokio::time::timeout(Duration::from_secs(4), socket.send(msg)).await,
        Ok(Ok(()))
    )
}

async fn handle_ws_audio(
    mut socket: WebSocket,
    state: Arc<AppState>,
    addr: SocketAddr,
    ua: Option<String>,
    device_id: Option<String>,
) {
    let (client_id, mut kick_rx) = state.register_client(
        addr.ip(),
        ua.as_deref(),
        ClientMode::LowLatencyWs,
        device_id,
    );
    let mut pcm_rx = state.pcm_tx.subscribe();
    let mut shutdown_rx = state.subscribe_shutdown();
    let mut sync_delay_rx = state.subscribe_sync_delay();
    let mut chirp_rx = state.subscribe_chirps();
    let bound_udp_port = state.udp_audio_port();
    let udp_token_hex = if bound_udp_port.is_some() {
        state
            .client_udp_token(client_id)
            .map(|t| format!("{t:016x}"))
    } else {
        None
    };

    let mut cfg_obj = serde_json::json!({
        "type": "sync_config",
        "sync_delay_ms": *sync_delay_rx.borrow_and_update(),
        "auto_sync_delay": state.is_auto_sync_delay(),
    });
    if let (Some(udp_port), Some(token_hex)) = (bound_udp_port, udp_token_hex) {
        cfg_obj["udp_audio_port"] = serde_json::json!(udp_port);
        cfg_obj["udp_token"] = serde_json::json!(token_hex);
    }
    let initial_cfg = cfg_obj.to_string();
    if !ws_send_timeout(&mut socket, Message::Text(initial_cfg.into())).await {
        state.unregister_client(client_id);
        return;
    }

    let mut keepalive_tick = tokio::time::interval(Duration::from_secs(10));
    keepalive_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    keepalive_tick.tick().await;
    let mut last_client_rx = Instant::now();

    loop {
        tokio::select! {
            biased;

            reason = &mut kick_rx => {
                let (msg_type, text_reason, close_code, close_reason) = match reason {
                    Ok(KickReason::PairingReset) => (
                        "pairing_reset",
                        "Host forgot all paired devices — enter the new pairing PIN.",
                        4001u16,
                        "pairing_reset",
                    ),
                    _ => (
                        "kicked",
                        "Blocked by host — allow this device on the desktop app to reconnect.",
                        4000u16,
                        "kicked_by_host",
                    ),
                };
                let kick_msg = serde_json::json!({
                    "type": msg_type,
                    "reason": text_reason,
                })
                .to_string();
                let _ = ws_send_timeout(&mut socket, Message::Text(kick_msg.into())).await;
                let _ = ws_send_timeout(
                    &mut socket,
                    Message::Close(Some(CloseFrame {
                        code: close_code,
                        reason: close_reason.into(),
                    })),
                )
                .await;
                break;
            }
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    let _ = ws_send_timeout(&mut socket, Message::Close(None)).await;
                    break;
                }
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(msg)) => {
                        last_client_rx = Instant::now();
                        match msg {
                            Message::Text(txt) => {
                                let t2_us = server_now_us();
                                if let Some(pong) = handle_sync_ping_text(&txt, t2_us, state.sync_delay_ms()) {
                                    if !ws_send_timeout(&mut socket, Message::Text(pong.into())).await {
                                        break;
                                    }
                                } else if let Some(telemetry) = handle_client_telemetry_text(&txt) {
                                    state.update_client_telemetry(client_id, telemetry);
                                } else if let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) {
                                    match v["type"].as_str() {
                                        Some("udp_fallback") => state.mark_udp_fallback(client_id),
                                        Some("request_acoustic_chirp") if !state.request_acoustic_chirp() => {
                                            let busy = serde_json::json!({
                                                "type": "acoustic_chirp_busy",
                                            })
                                            .to_string();
                                            if !ws_send_timeout(&mut socket, Message::Text(busy.into())).await {
                                                break;
                                            }
                                        }
                                        _ => {}
                                    }
                                }
                            }
                            Message::Close(_) => break,
                            Message::Ping(payload) => {
                                if !ws_send_timeout(&mut socket, Message::Pong(payload)).await {
                                    break;
                                }
                            }
                            _ => {}
                        }
                    }
                    Some(Err(_)) | None => break,
                }
            }
            _ = keepalive_tick.tick() => {
                if last_client_rx.elapsed() > Duration::from_secs(35) {
                    debug!("Evicting unresponsive half-open WS client {client_id}");
                    break;
                }
                if !ws_send_timeout(&mut socket, Message::Ping(Bytes::new())).await {
                    break;
                }
            }
            Ok(ev) = chirp_rx.recv() => {
                let msg = serde_json::json!({
                    "type": "acoustic_chirp_schedule",
                    "request_id": ev.request_id,
                    "chirp_ts_us": ev.chirp_ts_us,
                    "sample_rate": ev.sample_rate,
                    "duration_ms": ev.duration_ms,
                    "f0_hz": ev.f0_hz,
                    "f1_hz": ev.f1_hz,
                })
                .to_string();
                if !ws_send_timeout(&mut socket, Message::Text(msg.into())).await {
                    break;
                }
            }
            Ok(()) = sync_delay_rx.changed() => {
                let delay_ms = *sync_delay_rx.borrow_and_update();
                let msg = serde_json::json!({
                    "type": "sync_config",
                    "sync_delay_ms": delay_ms,
                    "auto_sync_delay": state.is_auto_sync_delay(),
                })
                .to_string();
                if !ws_send_timeout(&mut socket, Message::Text(msg.into())).await {
                    break;
                }
            }
            chunk = pcm_rx.recv() => {
                match chunk {
                    Ok(pcm) => {
                        if state.is_client_using_udp(client_id) {
                            continue;
                        }
                        let frame = encode_audio_ws_frame(
                            pcm.seq,
                            pcm.sample_rate,
                            pcm.capture_ts_us,
                            &pcm.pcm_bytes,
                        );
                        if !ws_send_timeout(&mut socket, Message::Binary(frame)).await {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        debug!("WS client {client_id} lagged by {n} PCM frames");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }

    state.unregister_client(client_id);
}

#[derive(Serialize)]
struct AdminStateResponse {
    status: BroadcastStatusSnapshot,
    pairing: PairingSnapshot,
    devices: Vec<AudioDeviceInfo>,
    preferred_virtual_sink_id: Option<String>,
    interfaces: Vec<NetworkInterfaceInfo>,
    selected_ip: String,
    listener_url: String,
    qr_url: String,
    qr_svg: String,
    clients: Vec<ClientInfo>,
    firewall_command: String,
}

fn build_qr_url(base_url: &str, pairing: &PairingSnapshot) -> String {
    if pairing.pin_required {
        format!("{base_url}/#pin={}", pairing.current_pin)
    } else {
        base_url.to_string()
    }
}

async fn admin_get_state(State(state): State<Arc<AppState>>) -> Response {
    let devices = match tokio::task::spawn_blocking(list_audio_devices).await {
        Ok(Ok(d)) => d,
        Ok(Err(e)) => {
            warn!("Failed to enumerate audio devices: {e:#}");
            Vec::new()
        }
        Err(_) => Vec::new(),
    };

    let preferred_virtual_sink_id = preferred_virtual_sink(&devices);
    let interfaces = list_lan_interfaces();
    let selected_ip = interfaces
        .first()
        .map(|i| i.ip.clone())
        .unwrap_or_else(|| "127.0.0.1".to_string());
    let listener_url = format!("http://{}:{}", selected_ip, state.port);
    let pairing = state.pairing.snapshot();
    let qr_url = build_qr_url(&listener_url, &pairing);
    let qr_svg = generate_qr_svg(&qr_url);

    let effective_udp_port = state.udp_audio_port().unwrap_or(UDP_AUDIO_PORT);
    let firewall_command = format!(
        "New-NetFirewallRule -DisplayName \"LAN Audio Cast TCP {}\" -Direction Inbound -Action Allow -Protocol TCP -LocalPort {} -Profile Private; New-NetFirewallRule -DisplayName \"LAN Audio Cast UDP\" -Direction Inbound -Action Allow -Protocol UDP -LocalPort {},{} -Profile Private",
        state.port, state.port, DISCOVERY_PORT, effective_udp_port
    );

    Json(AdminStateResponse {
        status: state.status_snapshot(),
        pairing,
        devices,
        preferred_virtual_sink_id,
        interfaces,
        selected_ip,
        listener_url,
        qr_url,
        qr_svg,
        clients: state.list_clients(),
        firewall_command,
    })
    .into_response()
}

async fn admin_start_broadcast(
    State(state): State<Arc<AppState>>,
    Json(req): Json<StartBroadcastRequest>,
) -> Response {
    let state_clone = Arc::clone(&state);
    match tokio::task::spawn_blocking(move || state_clone.start_broadcast(req)).await {
        Ok(Ok(snapshot)) => Json(snapshot).into_response(),
        Ok(Err(err)) => (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": format!("{err:#}") })),
        )
            .into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Task panic: {err}") })),
        )
            .into_response(),
    }
}

async fn admin_stop_broadcast(State(state): State<Arc<AppState>>) -> Response {
    let state_clone = Arc::clone(&state);
    match tokio::task::spawn_blocking(move || state_clone.stop_broadcast()).await {
        Ok(snapshot) => Json(snapshot).into_response(),
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": format!("Task panic: {err}") })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct GainRequest {
    gain: Option<f32>,
    muted: Option<bool>,
}

async fn admin_set_gain(
    State(state): State<Arc<AppState>>,
    Json(req): Json<GainRequest>,
) -> Json<BroadcastStatusSnapshot> {
    Json(state.set_gain_and_mute(req.gain, req.muted))
}

#[derive(Deserialize)]
struct DelayRequest {
    master_delay_ms: Option<u32>,
    glide_speed: Option<GlideSpeed>,
}

async fn admin_set_delay(
    State(state): State<Arc<AppState>>,
    Json(req): Json<DelayRequest>,
) -> Json<BroadcastStatusSnapshot> {
    Json(state.set_master_delay(req.master_delay_ms, req.glide_speed))
}

#[derive(Deserialize)]
struct SyncDelayRequest {
    sync_delay_ms: Option<u32>,
    auto_sync_delay: Option<bool>,
}

async fn admin_set_sync_delay(
    State(state): State<Arc<AppState>>,
    Json(req): Json<SyncDelayRequest>,
) -> Json<BroadcastStatusSnapshot> {
    Json(state.set_sync_delay_config(req.sync_delay_ms, req.auto_sync_delay))
}

#[derive(Deserialize)]
struct WindowPrefsRequest {
    close_to_tray: bool,
}

async fn admin_set_window_prefs(
    State(state): State<Arc<AppState>>,
    Json(req): Json<WindowPrefsRequest>,
) -> Json<BroadcastStatusSnapshot> {
    Json(state.set_close_to_tray(req.close_to_tray))
}

async fn admin_kick_client(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Response {
    if state.kick_client(id) {
        Json(serde_json::json!({
            "kicked": true,
            "id": id,
            "pairing": state.pairing.snapshot()
        }))
        .into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "kicked": false, "error": "Client not found" })),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
struct PairingConfigRequest {
    #[serde(default)]
    pin_required: Option<bool>,
    #[serde(default)]
    regenerate_pin: Option<bool>,
}

async fn admin_pairing_config(
    State(state): State<Arc<AppState>>,
    Json(req): Json<PairingConfigRequest>,
) -> Json<PairingSnapshot> {
    if let Some(required) = req.pin_required {
        state.set_pin_required(required);
    }
    if req.regenerate_pin == Some(true) {
        state.regenerate_pin();
    }
    Json(state.pairing.snapshot())
}

async fn admin_pairing_forget_all(State(state): State<Arc<AppState>>) -> Json<PairingSnapshot> {
    Json(state.forget_all_devices())
}

async fn admin_pairing_allow(
    State(state): State<Arc<AppState>>,
    Path(id): Path<Uuid>,
) -> Response {
    if let Some(snap) = state.allow_blocked_device(id) {
        Json(serde_json::json!({ "allowed": true, "pairing": snap })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "allowed": false, "error": "Blocked device not found" })),
        )
            .into_response()
    }
}

#[derive(Deserialize)]
struct QrQuery {
    ip: String,
}

fn format_validated_qr_listener_url(raw_host: &str, port: u16) -> Option<String> {
    let trimmed = raw_host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return None;
    }
    if let Ok(ip) = trimmed.parse::<std::net::IpAddr>() {
        return Some(match ip {
            std::net::IpAddr::V4(v4) => format!("http://{v4}:{port}"),
            std::net::IpAddr::V6(v6) => format!("http://[{v6}]:{port}"),
        });
    }
    let valid_hostname = !trimmed.starts_with('.')
        && !trimmed.ends_with('.')
        && !trimmed.starts_with('-')
        && !trimmed.ends_with('-')
        && !trimmed.contains("..")
        && trimmed.chars().any(|c| c.is_ascii_alphabetic())
        && trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'));
    valid_hostname.then(|| format!("http://{trimmed}:{port}"))
}

async fn admin_get_qr(
    State(state): State<Arc<AppState>>,
    Query(query): Query<QrQuery>,
) -> Response {
    let Some(listener_url) = format_validated_qr_listener_url(&query.ip, state.port) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Invalid IP address or hostname" })),
        )
            .into_response();
    };
    let pairing = state.pairing.snapshot();
    let qr_url = build_qr_url(&listener_url, &pairing);
    let qr_svg = generate_qr_svg(&qr_url);
    Json(serde_json::json!({
        "listener_url": listener_url,
        "qr_url": qr_url,
        "qr_svg": qr_svg,
    }))
    .into_response()
}

async fn admin_ws_handler(
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
) -> Response {
    ws.on_upgrade(move |socket| handle_admin_ws(socket, state))
}

async fn handle_admin_ws(mut socket: WebSocket, state: Arc<AppState>) {
    let mut rx = state.admin_tx.subscribe();
    let mut shutdown_rx = state.subscribe_shutdown();

    loop {
        tokio::select! {
            _ = shutdown_rx.changed() => {
                if *shutdown_rx.borrow() {
                    break;
                }
            }
            incoming = socket.next() => {
                match incoming {
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(Message::Ping(p))) => {
                        if !ws_send_timeout(&mut socket, Message::Pong(p)).await {
                            break;
                        }
                    }
                    _ => {}
                }
            }
            event = rx.recv() => {
                match event {
                    Ok(ev) => {
                        if let Ok(json) = serde_json::to_string(&ev) {
                            if !ws_send_timeout(&mut socket, Message::Text(json.into())).await {
                                break;
                            }
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request as HttpRequest;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    #[tokio::test]
    async fn admin_routes_require_loopback_and_desktop_token() {
        let state = AppState::new(8080);
        let token = state.desktop_token.clone();
        let app = build_router(state);

        // 1. Non-loopback IP blocked even with token
        let mut req_lan = HttpRequest::builder()
            .uri("/api/admin/state")
            .header("x-desktop-token", &token)
            .body(Body::empty())
            .unwrap();
        req_lan
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 55], 54321))));
        let resp_lan = app.clone().oneshot(req_lan).await.unwrap();
        assert_eq!(resp_lan.status(), StatusCode::FORBIDDEN);

        // 2. Localhost browser WITHOUT desktop token is blocked
        let mut req_browser = HttpRequest::builder()
            .uri("/admin")
            .body(Body::empty())
            .unwrap();
        req_browser
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54322))));
        let resp_browser = app.clone().oneshot(req_browser).await.unwrap();
        assert_eq!(resp_browser.status(), StatusCode::FORBIDDEN);

        // 3. Localhost native desktop window WITH token succeeds
        let mut req_desktop = HttpRequest::builder()
            .uri("/api/admin/state")
            .header("x-desktop-token", &token)
            .body(Body::empty())
            .unwrap();
        req_desktop
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54323))));
        let resp_desktop = app.oneshot(req_desktop).await.unwrap();
        assert_eq!(resp_desktop.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn admin_delay_endpoint_updates_master_delay_and_glide_speed() {
        let state = AppState::new(8080);
        let token = state.desktop_token.clone();
        let app = build_router(Arc::clone(&state));

        let mut req = HttpRequest::builder()
            .method("POST")
            .uri("/api/admin/delay")
            .header("content-type", "application/json")
            .header("x-desktop-token", &token)
            .body(Body::from(
                r#"{"master_delay_ms":1750,"glide_speed":"slow"}"#,
            ))
            .unwrap();
        req.extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54324))));

        let resp = app.oneshot(req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json["master_delay_ms"], 1750);
        assert_eq!(json["glide_speed"], "slow");
        assert_eq!(state.controls.target_delay_ms(), 1750);
        assert_eq!(state.controls.glide_speed(), GlideSpeed::Slow);
    }

    #[tokio::test]
    async fn public_status_allows_lan_clients() {
        let state = AppState::new(8080);
        let app = build_router(state);

        let mut req_lan = HttpRequest::builder()
            .uri("/api/status")
            .body(Body::empty())
            .unwrap();
        req_lan
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 55], 54321))));

        let resp = app.oneshot(req_lan).await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
    }

    #[test]
    fn encodes_16_byte_synced_audio_header_and_handles_ntp_ping() {
        let frame = encode_audio_ws_frame(42, 48_000, 12_345_678, &[1, 2, 3, 4]);
        assert_eq!(frame.len(), 20);
        assert_eq!(u32::from_le_bytes(frame[0..4].try_into().unwrap()), 42);
        assert_eq!(u32::from_le_bytes(frame[4..8].try_into().unwrap()), 48_000);
        assert_eq!(i64::from_le_bytes(frame[8..16].try_into().unwrap()), 12_345_678);
        assert_eq!(&frame[16..], &[1, 2, 3, 4]);

        let pong_str =
            handle_sync_ping_text(r#"{"type":"sync_ping","t1":1050.25}"#, 5_000_000, 280)
                .expect("Expected valid sync_pong JSON");
        let pong: serde_json::Value = serde_json::from_str(&pong_str).unwrap();
        assert_eq!(pong["type"], "sync_pong");
        assert_eq!(pong["t1"], 1050.25);
        assert_eq!(pong["t2"], 5000.0);
        assert_eq!(pong["sync_delay_ms"], 280);
    }

    #[test]
    fn parses_optional_client_telemetry_text_frame() {
        let raw = r#"{"type":"client_telemetry","client_kind":"android_native","device_name":"Pixel 8","output_route":"bluetooth","output_name":"AirPods Pro","hw_latency_ms":176.4,"sync_error_ms":0.6,"rtt_ms":3.2}"#;
        let tel = handle_client_telemetry_text(raw).expect("expected telemetry");
        assert_eq!(tel.client_kind, "android_native");
        assert_eq!(tel.device_name.as_deref(), Some("Pixel 8"));
        assert_eq!(tel.output_route, "bluetooth");
        assert_eq!(tel.output_name.as_deref(), Some("AirPods Pro"));
        assert!((tel.hw_latency_ms - 176.4).abs() < 0.01);
        assert!(handle_client_telemetry_text(r#"{"type":"sync_ping","t1":1.0}"#).is_none());
    }

    #[tokio::test]
    async fn admin_qr_validates_host_and_rejects_malformed_input() {
        let state = AppState::new(8080);
        let token = state.desktop_token.clone();
        let app = build_router(state);

        let mut valid_req = HttpRequest::builder()
            .uri("/api/admin/qr?ip=192.168.1.42")
            .header("x-desktop-token", &token)
            .body(Body::empty())
            .unwrap();
        valid_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54325))));
        let ok_resp = app.clone().oneshot(valid_req).await.unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);

        let mut invalid_req = HttpRequest::builder()
            .uri("/api/admin/qr?ip=bad%20host%2Fevil")
            .header("x-desktop-token", &token)
            .body(Body::empty())
            .unwrap();
        invalid_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 54326))));
        let bad_resp = app.oneshot(invalid_req).await.unwrap();
        assert_eq!(bad_resp.status(), StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn mp3_stream_auth_and_kick_block_lifecycle() {
        let state = AppState::new(8080);
        state.enable_test_mp3_stream(true);
        let pin = state.pairing.current_pin();
        let desktop_token = state.desktop_token.clone();
        let client_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 88));
        let app = build_router(Arc::clone(&state));

        // 1. Missing token -> 401
        let mut missing_req = HttpRequest::builder()
            .uri("/stream.mp3")
            .body(Body::empty())
            .unwrap();
        missing_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55000)));
        assert_eq!(
            app.clone().oneshot(missing_req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // 2. Wrong token -> 401
        let mut wrong_req = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("x-listener-token", "not-a-valid-token")
            .body(Body::empty())
            .unwrap();
        wrong_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55001)));
        assert_eq!(
            app.clone().oneshot(wrong_req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // 3. Pair with PIN -> receives token + HttpOnly SameSite=Strict cookie
        let mut pair_req = HttpRequest::builder()
            .method("POST")
            .uri("/api/pair")
            .header("content-type", "application/json")
            .header("host", "192.168.1.10:8080")
            .header("origin", "http://192.168.1.10:8080")
            .body(Body::from(format!(
                r#"{{"pin":"{pin}","device_id":"phone-88","device_name":"Phone 88"}}"#
            )))
            .unwrap();
        pair_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55002)));
        let pair_resp = app.clone().oneshot(pair_req).await.unwrap();
        assert_eq!(pair_resp.status(), StatusCode::OK);
        let set_cookie = pair_resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("Set-Cookie present")
            .to_str()
            .unwrap()
            .to_string();
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        let pair_bytes = pair_resp.into_body().collect().await.unwrap().to_bytes();
        let pair_json: serde_json::Value = serde_json::from_slice(&pair_bytes).unwrap();
        let listener_token = pair_json["token"].as_str().unwrap().to_string();

        // 4. Valid header token -> 200 OK audio/mpeg
        let mut valid_hdr_req = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("x-listener-token", &listener_token)
            .header("x-device-id", "phone-88")
            .body(Body::empty())
            .unwrap();
        valid_hdr_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55003)));
        let ok_resp = app.clone().oneshot(valid_hdr_req).await.unwrap();
        assert_eq!(ok_resp.status(), StatusCode::OK);
        assert_eq!(
            ok_resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "audio/mpeg"
        );
        drop(ok_resp);

        // 5. Cookie auth with mismatched Origin -> 403 Forbidden
        let mut bad_origin_cookie = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("host", "192.168.1.10:8080")
            .header("origin", "http://evil.example")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={listener_token}"))
            .body(Body::empty())
            .unwrap();
        bad_origin_cookie
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55004)));
        assert_eq!(
            app.clone().oneshot(bad_origin_cookie).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // 6. Cookie auth with matching Origin -> 200 OK
        let mut good_origin_cookie = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("host", "192.168.1.10:8080")
            .header("origin", "http://192.168.1.10:8080")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={listener_token}"))
            .body(Body::empty())
            .unwrap();
        good_origin_cookie
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55005)));
        let cookie_ok = app.clone().oneshot(good_origin_cookie).await.unwrap();
        assert_eq!(cookie_ok.status(), StatusCode::OK);

        // 7. Kick active MP3 client -> blocked even with ?manual=1 AND cannot re-pair until allowed!
        let active_id = state.list_clients()[0].id;
        assert!(state.kick_client(active_id));
        drop(cookie_ok);

        let mut manual_retry = HttpRequest::builder()
            .uri("/stream.mp3?manual=1")
            .header("x-listener-token", &listener_token)
            .header("x-device-id", "phone-88")
            .body(Body::empty())
            .unwrap();
        manual_retry
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55006)));
        assert_eq!(
            app.clone().oneshot(manual_retry).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Re-pair attempt while blocked -> 403 Forbidden
        let mut blocked_pair = HttpRequest::builder()
            .method("POST")
            .uri("/api/pair")
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"pin":"{pin}","device_id":"phone-88"}}"#
            )))
            .unwrap();
        blocked_pair
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55007)));
        assert_eq!(
            app.clone().oneshot(blocked_pair).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Desktop explicitly allows the blocked device -> old token stays revoked (401), new pair succeeds (200)
        let block_id = state.pairing.snapshot().blocked_devices[0].id;
        let mut allow_req = HttpRequest::builder()
            .method("POST")
            .uri(format!("/api/admin/pairing/allow/{block_id}"))
            .header("x-desktop-token", &desktop_token)
            .body(Body::empty())
            .unwrap();
        allow_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 55008))));
        assert_eq!(
            app.clone().oneshot(allow_req).await.unwrap().status(),
            StatusCode::OK
        );

        // Old token was revoked on kick -> 401
        let mut revoked_req = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("x-listener-token", &listener_token)
            .header("x-device-id", "phone-88")
            .body(Body::empty())
            .unwrap();
        revoked_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55009)));
        assert_eq!(
            app.clone().oneshot(revoked_req).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );

        // Re-pairing now succeeds -> 200
        let mut repair_req = HttpRequest::builder()
            .method("POST")
            .uri("/api/pair")
            .header("content-type", "application/json")
            .body(Body::from(format!(
                r#"{{"pin":"{pin}","device_id":"phone-88"}}"#
            )))
            .unwrap();
        repair_req
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55010)));
        assert_eq!(
            app.oneshot(repair_req).await.unwrap().status(),
            StatusCode::OK
        );
    }

    async fn spawn_test_server(state: Arc<AppState>) -> (SocketAddr, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let router = build_router(state);
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        (addr, handle)
    }

    async fn raw_ws_handshake(
        addr: SocketAddr,
        extra_headers: &str,
    ) -> (u16, String, tokio::net::TcpStream, Vec<u8>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        let req = format!(
            "GET /ws/audio HTTP/1.1\r\n\
             Host: {addr}\r\n\
             Upgrade: websocket\r\n\
             Connection: Upgrade\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Sec-WebSocket-Version: 13\r\n\
             {extra_headers}\r\n"
        );
        stream.write_all(req.as_bytes()).await.unwrap();

        let mut buf = Vec::new();
        let mut tmp = [0u8; 2048];
        let header_end = loop {
            let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
                .await
                .expect("timed out reading WS response headers")
                .unwrap();
            assert!(n > 0, "unexpected EOF before HTTP header end");
            buf.extend_from_slice(&tmp[..n]);
            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let head_str = String::from_utf8_lossy(&buf[..header_end]).to_string();
        let status_code = head_str
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(0);
        let leftover = buf[header_end..].to_vec();
        (status_code, head_str, stream, leftover)
    }

    async fn read_first_ws_text_frame(
        stream: &mut tokio::net::TcpStream,
        leftover: &mut Vec<u8>,
    ) -> String {
        use tokio::io::AsyncReadExt;
        let mut tmp = [0u8; 2048];
        loop {
            if leftover.len() >= 2 {
                let opcode = leftover[0] & 0x0F;
                let len7 = (leftover[1] & 0x7F) as usize;
                let (hdr_len, payload_len) = if len7 < 126 {
                    (2, len7)
                } else if len7 == 126 && leftover.len() >= 4 {
                    (4, u16::from_be_bytes([leftover[2], leftover[3]]) as usize)
                } else {
                    (usize::MAX, 0)
                };
                if hdr_len != usize::MAX && leftover.len() >= hdr_len + payload_len {
                    let payload = leftover[hdr_len..hdr_len + payload_len].to_vec();
                    leftover.drain(0..hdr_len + payload_len);
                    if opcode == 0x1 {
                        return String::from_utf8(payload).unwrap();
                    }
                    continue;
                }
            }
            let n = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut tmp))
                .await
                .expect("timed out reading WS text frame")
                .unwrap();
            assert!(n > 0, "EOF waiting for WS text frame");
            leftover.extend_from_slice(&tmp[..n]);
        }
    }

    #[tokio::test]
    async fn ws_audio_and_udp_fast_path_enforce_missing_wrong_valid_revoked_and_origin() {
        let state = AppState::new(0);
        let udp_sock = crate::server::udp_audio::bind_udp_audio_socket(&state)
            .await
            .expect("bind test UDP audio socket");
        let udp_port = udp_sock.local_addr().unwrap().port();
        let _udp_task =
            crate::server::udp_audio::spawn_udp_audio_service(Arc::clone(&state), Some(udp_sock));
        let (addr, server_handle) = spawn_test_server(Arc::clone(&state)).await;

        let pin = state.pairing.current_pin();

        // 1. Missing token (current v0.4.0 UA) -> 401 before WS upgrade
        let (st_missing, head_missing, _, _) =
            raw_ws_handshake(addr, "User-Agent: LanAudioCast-Android/0.4.0\r\n").await;
        assert_eq!(st_missing, 401);
        assert!(head_missing
            .to_ascii_lowercase()
            .contains("x-lanaudiocast-min-version: 0.4.0"));

        // 2. Missing token (legacy v0.3.0 UA) -> 101 ONLY to send update_required notice, zero clients registered
        let (st_legacy, _, mut legacy_stream, mut legacy_left) =
            raw_ws_handshake(addr, "User-Agent: LanAudioCast-Android/0.3.0 (Pixel 8)\r\n").await;
        assert_eq!(st_legacy, 101);
        let notice_txt = read_first_ws_text_frame(&mut legacy_stream, &mut legacy_left).await;
        let notice: serde_json::Value = serde_json::from_str(&notice_txt).unwrap();
        assert_eq!(notice["type"], "kicked");
        assert_eq!(notice["code"], "update_required");
        assert!(notice["reason"].as_str().unwrap().contains("update"));
        assert!(state.list_clients().is_empty());
        drop(legacy_stream);

        // 3. Wrong token -> 401 even with legacy UA
        let (st_wrong, _, _, _) = raw_ws_handshake(
            addr,
            "User-Agent: LanAudioCast-Android/0.3.0\r\nX-Listener-Token: deadbeef\r\n",
        )
        .await;
        assert_eq!(st_wrong, 401);

        // Pair a valid device via PairingManager (loopback IP 127.0.0.1)
        let valid_token = match state.pairing.try_pair(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            &pin,
            Some("ws-phone-1"),
            Some("Pixel 9"),
        ) {
            crate::server::auth::PairOutcome::Paired { token, .. } => token,
            other => panic!("expected Paired, got {other:?}"),
        };

        // 4. Cookie auth WITHOUT Origin -> 403 Forbidden
        let (st_no_origin, _, _, _) = raw_ws_handshake(
            addr,
            &format!("Cookie: {SESSION_COOKIE_NAME}={valid_token}\r\n"),
        )
        .await;
        assert_eq!(st_no_origin, 403);

        // 5. Cookie auth WITH mismatched Origin -> 403 Forbidden
        let (st_bad_origin, _, _, _) = raw_ws_handshake(
            addr,
            &format!(
                "Origin: http://evil.example\r\nCookie: {SESSION_COOKIE_NAME}={valid_token}\r\n"
            ),
        )
        .await;
        assert_eq!(st_bad_origin, 403);

        // 6. Cookie auth WITH matching Origin -> 101 + sync_config
        let (st_cookie_ok, _, mut cookie_ws, mut cookie_left) = raw_ws_handshake(
            addr,
            &format!("Origin: http://{addr}\r\nCookie: {SESSION_COOKIE_NAME}={valid_token}\r\n"),
        )
        .await;
        assert_eq!(st_cookie_ok, 101);
        let cfg_cookie: serde_json::Value =
            serde_json::from_str(&read_first_ws_text_frame(&mut cookie_ws, &mut cookie_left).await)
                .unwrap();
        assert_eq!(cfg_cookie["type"], "sync_config");
        drop(cookie_ws);

        // 7. Valid header token -> 101 + sync_config containing real udp_token
        let (st_hdr_ok, _, mut hdr_ws, mut hdr_left) = raw_ws_handshake(
            addr,
            &format!(
                "User-Agent: LanAudioCast-Android/0.4.0\r\nX-Listener-Token: {valid_token}\r\nX-Device-Id: ws-phone-1\r\n"
            ),
        )
        .await;
        assert_eq!(st_hdr_ok, 101);
        let cfg_hdr: serde_json::Value =
            serde_json::from_str(&read_first_ws_text_frame(&mut hdr_ws, &mut hdr_left).await)
                .unwrap();
        assert_eq!(cfg_hdr["type"], "sync_config");
        let udp_token_hex = cfg_hdr["udp_token"].as_str().expect("udp_token present");
        let udp_token = u64::from_str_radix(udp_token_hex, 16).unwrap();

        // 8. UDP :48292 tests: missing/malformed, wrong token, valid token, then revoked token!
        let udp_client = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let udp_target = SocketAddr::from(([127, 0, 0, 1], udp_port));
        let mut rbuf = [0u8; 1500];

        // 8a. Missing/malformed UDP heartbeat -> no ACK
        udp_client.send_to(b"NOPE", udp_target).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(120), udp_client.recv_from(&mut rbuf))
                .await
                .is_err()
        );

        // 8b. Wrong UDP token -> no ACK
        let mut bad_hb = [0u8; 12];
        bad_hb[..4].copy_from_slice(b"LACU");
        bad_hb[4..12].copy_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_le_bytes());
        udp_client.send_to(&bad_hb, udp_target).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(120), udp_client.recv_from(&mut rbuf))
                .await
                .is_err()
        );

        // 8c. Valid UDP token -> receives 12-byte LACA ACK AND receives broadcasted 5ms PCM datagrams!
        let mut good_hb = [0u8; 12];
        good_hb[..4].copy_from_slice(b"LACU");
        good_hb[4..12].copy_from_slice(&udp_token.to_le_bytes());
        udp_client.send_to(&good_hb, udp_target).await.unwrap();
        let (ack_len, _) =
            tokio::time::timeout(Duration::from_secs(2), udp_client.recv_from(&mut rbuf))
                .await
                .expect("valid UDP token should receive LACA ACK")
                .unwrap();
        assert_eq!(ack_len, 12);
        assert_eq!(&rbuf[..4], b"LACA");
        assert_eq!(
            u64::from_le_bytes(rbuf[4..12].try_into().unwrap()),
            udp_token
        );

        // Push a synthetic 10ms PCM chunk and confirm UDP client receives two 976-byte 5ms sub-packets
        let _ = state.pcm_tx.send(crate::audio::capture::PcmChunk {
            seq: 7,
            sample_rate: 48_000,
            capture_ts_us: 123_456,
            pcm_bytes: Bytes::from(vec![0x11u8; 1920]),
        });
        let (p0_len, _) =
            tokio::time::timeout(Duration::from_secs(2), udp_client.recv_from(&mut rbuf))
                .await
                .expect("UDP client should receive PCM packet 0")
                .unwrap();
        assert_eq!(p0_len, 976);
        let (p1_len, _) =
            tokio::time::timeout(Duration::from_secs(2), udp_client.recv_from(&mut rbuf))
                .await
                .expect("UDP client should receive PCM packet 1")
                .unwrap();
        assert_eq!(p1_len, 976);

        // 9. Forget all devices -> active WS gets pairing_reset, UDP token is immediately revoked,
        //    and reconnecting WS with the revoked token gets 401 Unauthorized!
        state.forget_all_devices();
        let reset_txt = read_first_ws_text_frame(&mut hdr_ws, &mut hdr_left).await;
        let reset_msg: serde_json::Value = serde_json::from_str(&reset_txt).unwrap();
        assert_eq!(reset_msg["type"], "pairing_reset");
        drop(hdr_ws);

        // Revoked UDP token must NOT receive LACA ACK
        udp_client.send_to(&good_hb, udp_target).await.unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(150), udp_client.recv_from(&mut rbuf))
                .await
                .is_err(),
            "Revoked UDP token must not receive ACK after forget_all_devices"
        );

        // Revoked WS token -> 401 Unauthorized
        let (st_revoked, _, _, _) = raw_ws_handshake(
            addr,
            &format!(
                "User-Agent: LanAudioCast-Android/0.4.0\r\nX-Listener-Token: {valid_token}\r\n"
            ),
        )
        .await;
        assert_eq!(st_revoked, 401);

        state.trigger_shutdown();
        server_handle.abort();
    }

    #[tokio::test]
    async fn pair_endpoint_enforces_origin_and_per_ip_plus_global_rate_limits_and_qr_pin() {
        let state = AppState::new(8080);
        let desktop_token = state.desktop_token.clone();
        let pin = state.pairing.current_pin();
        let wrong_pin = if pin == "000000" { "999999" } else { "000000" };
        let app = build_router(Arc::clone(&state));

        // 1. Cross-origin POST /api/pair -> 403 Forbidden
        let mut xorigin = HttpRequest::builder()
            .method("POST")
            .uri("/api/pair")
            .header("content-type", "application/json")
            .header("host", "192.168.1.10:8080")
            .header("origin", "http://evil.example")
            .body(Body::from(format!(r#"{{"pin":"{pin}"}}"#)))
            .unwrap();
        xorigin
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 20], 41000))));
        assert_eq!(
            app.clone().oneshot(xorigin).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // 2. Per-IP limit (5 wrong attempts -> 6th returns 429 + Retry-After)
        for i in 0..5u16 {
            let mut bad = HttpRequest::builder()
                .method("POST")
                .uri("/api/pair")
                .header("content-type", "application/json")
                .body(Body::from(format!(r#"{{"pin":"{wrong_pin}"}}"#)))
                .unwrap();
            bad.extensions_mut()
                .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 21], 41001 + i))));
            assert_eq!(
                app.clone().oneshot(bad).await.unwrap().status(),
                StatusCode::UNAUTHORIZED
            );
        }
        let mut ip_limited = HttpRequest::builder()
            .method("POST")
            .uri("/api/pair")
            .header("content-type", "application/json")
            .body(Body::from(format!(r#"{{"pin":"{pin}"}}"#)))
            .unwrap();
        ip_limited
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 21], 41010))));
        let resp_ip = app.clone().oneshot(ip_limited).await.unwrap();
        assert_eq!(resp_ip.status(), StatusCode::TOO_MANY_REQUESTS);
        assert!(resp_ip.headers().contains_key(header::RETRY_AFTER));

        // 3. Global limit (15 more wrong attempts across 3 other IPs -> 20 total -> fresh IP gets 429)
        for octet in 22..25u8 {
            for i in 0..5u16 {
                let mut bad = HttpRequest::builder()
                    .method("POST")
                    .uri("/api/pair")
                    .header("content-type", "application/json")
                    .body(Body::from(format!(r#"{{"pin":"{wrong_pin}"}}"#)))
                    .unwrap();
                bad.extensions_mut().insert(ConnectInfo(SocketAddr::from((
                    [192, 168, 1, octet],
                    42000 + i,
                ))));
                assert_eq!(
                    app.clone().oneshot(bad).await.unwrap().status(),
                    StatusCode::UNAUTHORIZED
                );
            }
        }
        let mut global_limited = HttpRequest::builder()
            .method("POST")
            .uri("/api/pair")
            .header("content-type", "application/json")
            .body(Body::from(format!(r#"{{"pin":"{pin}"}}"#)))
            .unwrap();
        global_limited
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 168, 1, 99], 42100))));
        let resp_global = app.clone().oneshot(global_limited).await.unwrap();
        assert_eq!(resp_global.status(), StatusCode::TOO_MANY_REQUESTS);
        let gbody = resp_global.into_body().collect().await.unwrap().to_bytes();
        let gjson: serde_json::Value = serde_json::from_slice(&gbody).unwrap();
        assert_eq!(gjson["scope"], "global");

        // 4. QR URL includes #pin= when pin_required=true and omits it when disabled
        let mut qr_on = HttpRequest::builder()
            .uri("/api/admin/qr?ip=192.168.1.42")
            .header("x-desktop-token", &desktop_token)
            .body(Body::empty())
            .unwrap();
        qr_on
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42200))));
        let qr_on_body = app
            .clone()
            .oneshot(qr_on)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let qr_on_json: serde_json::Value = serde_json::from_slice(&qr_on_body).unwrap();
        assert_eq!(qr_on_json["listener_url"], "http://192.168.1.42:8080");
        assert_eq!(
            qr_on_json["qr_url"],
            format!("http://192.168.1.42:8080/#pin={pin}")
        );

        let mut disable_pin = HttpRequest::builder()
            .method("POST")
            .uri("/api/admin/pairing/config")
            .header("content-type", "application/json")
            .header("x-desktop-token", &desktop_token)
            .body(Body::from(r#"{"pin_required":false}"#))
            .unwrap();
        disable_pin
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42201))));
        assert_eq!(
            app.clone().oneshot(disable_pin).await.unwrap().status(),
            StatusCode::OK
        );

        let mut qr_off = HttpRequest::builder()
            .uri("/api/admin/qr?ip=192.168.1.42")
            .header("x-desktop-token", &desktop_token)
            .body(Body::empty())
            .unwrap();
        qr_off
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42202))));
        let qr_off_body = app
            .oneshot(qr_off)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let qr_off_json: serde_json::Value = serde_json::from_slice(&qr_off_body).unwrap();
        assert_eq!(qr_off_json["qr_url"], "http://192.168.1.42:8080");
    }

    #[tokio::test]
    async fn mp3_cookie_auth_rejects_missing_origin_and_cross_site_fetch_metadata() {
        let state = AppState::new(8080);
        state.enable_test_mp3_stream(true);
        let pin = state.pairing.current_pin();
        let ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 61));
        let token = match state.pairing.try_pair(ip, &pin, Some("web-61"), Some("Chrome")) {
            crate::server::auth::PairOutcome::Paired { token, .. } => token,
            other => panic!("expected Paired, got {other:?}"),
        };
        let app = build_router(Arc::clone(&state));

        // Missing Origin, Referer, and Sec-Fetch-Site on cookie auth -> 403
        let mut bare_cookie = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("host", "192.168.1.10:8080")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={token}"))
            .body(Body::empty())
            .unwrap();
        bare_cookie
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 56001)));
        assert_eq!(
            app.clone().oneshot(bare_cookie).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Sec-Fetch-Site: cross-site on cookie auth -> 403
        let mut cross_site = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("host", "192.168.1.10:8080")
            .header("sec-fetch-site", "cross-site")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={token}"))
            .body(Body::empty())
            .unwrap();
        cross_site
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 56002)));
        assert_eq!(
            app.clone().oneshot(cross_site).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );

        // Same-origin Referer on cookie auth -> 200 OK
        let mut same_referer = HttpRequest::builder()
            .uri("/stream.mp3")
            .header("host", "192.168.1.10:8080")
            .header("referer", "http://192.168.1.10:8080/")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={token}"))
            .body(Body::empty())
            .unwrap();
        same_referer
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 56003)));
        assert_eq!(
            app.clone().oneshot(same_referer).await.unwrap().status(),
            StatusCode::OK
        );

        // /api/status reports paired=true for valid cookie on same-origin and paired=false on cross-origin
        let mut st_same = HttpRequest::builder()
            .uri("/api/status")
            .header("host", "192.168.1.10:8080")
            .header("origin", "http://192.168.1.10:8080")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={token}"))
            .body(Body::empty())
            .unwrap();
        st_same
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 56004)));
        let st_same_body = app
            .clone()
            .oneshot(st_same)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let st_same_json: serde_json::Value = serde_json::from_slice(&st_same_body).unwrap();
        assert_eq!(st_same_json["paired"], true);

        let mut st_xorig = HttpRequest::builder()
            .uri("/api/status")
            .header("host", "192.168.1.10:8080")
            .header("origin", "http://evil.example")
            .header("cookie", format!("{SESSION_COOKIE_NAME}={token}"))
            .body(Body::empty())
            .unwrap();
        st_xorig
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(ip, 56005)));
        let st_xorig_body = app
            .oneshot(st_xorig)
            .await
            .unwrap()
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes();
        let st_xorig_json: serde_json::Value = serde_json::from_slice(&st_xorig_body).unwrap();
        assert_eq!(st_xorig_json["paired"], false);
    }
}
