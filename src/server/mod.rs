pub mod discovery;
pub mod network;
pub mod udp_audio;

use axum::{
    body::Body,
    extract::{
        ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade},
        ConnectInfo, Path, Query, Request, State,
    },
    http::{header, HeaderMap, StatusCode},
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
use crate::server::discovery::DISCOVERY_PORT;
use crate::server::network::{generate_qr_svg, list_lan_interfaces, NetworkInterfaceInfo};
use crate::server::udp_audio::UDP_AUDIO_PORT;
use crate::stream::hub::{
    AppState, BroadcastStatusSnapshot, ClientInfo, ClientMode, ClientTelemetry,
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
        .route("/api/admin/qr", get(admin_get_qr))
        .route("/ws/admin", get(admin_ws_handler))
        .route_layer(middleware::from_fn_with_state(
            Arc::clone(&state),
            desktop_only_middleware,
        ));

    Router::new()
        .route("/", get(serve_listener_html))
        .route("/api/status", get(public_status))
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
    check_kick: Option<u8>,
}

#[derive(Serialize)]
struct PublicStatusResponse {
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
    Query(query): Query<StatusQuery>,
) -> Json<PublicStatusResponse> {
    let snap = state.status_snapshot();
    let kicked = query.check_kick == Some(1) && state.is_mp3_kicked(addr.ip());
    Json(PublicStatusResponse {
        live: snap.live,
        sample_rate: snap.sample_rate,
        channels: snap.channels,
        sync_delay_ms: snap.sync_delay_ms,
        auto_sync_delay: snap.auto_sync_delay,
        master_delay_ms: snap.master_delay_ms,
        mp3_available: snap.mp3_available,
        client_count: snap.client_count,
        kicked,
    })
}

#[derive(Deserialize, Default)]
struct StreamMp3Query {
    manual: Option<u8>,
}

async fn stream_mp3_handler(
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    Query(query): Query<StreamMp3Query>,
    headers: HeaderMap,
) -> Response {
    if query.manual == Some(1) {
        state.clear_mp3_kick(addr.ip());
    } else if state.is_mp3_kicked(addr.ip()) {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "kicked": true, "error": "Disconnected by host" })),
        )
            .into_response();
    }
    if !state.ffmpeg_available {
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

    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok());
    let (client_id, mut kick_rx) = state.register_client(addr.ip(), ua, ClientMode::PocketMp3);
    let mut mp3_rx = state.mp3_tx.subscribe();
    let mut shutdown_rx = state.subscribe_shutdown();

    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(32);
    let state_clone = Arc::clone(&state);

    tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;

                _ = &mut kick_rx => {
                    debug!("MP3 client {client_id} kicked");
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
    ws: WebSocketUpgrade,
    State(state): State<Arc<AppState>>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
) -> Response {
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);

    ws.on_upgrade(move |socket| handle_ws_audio(socket, state, addr, ua))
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
) {
    let (client_id, mut kick_rx) =
        state.register_client(addr.ip(), ua.as_deref(), ClientMode::LowLatencyWs);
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

            _ = &mut kick_rx => {
                let kick_msg = serde_json::json!({
                    "type": "kicked",
                    "reason": "Disconnected by host",
                })
                .to_string();
                let _ = ws_send_timeout(&mut socket, Message::Text(kick_msg.into())).await;
                let _ = ws_send_timeout(
                    &mut socket,
                    Message::Close(Some(CloseFrame {
                        code: 4000,
                        reason: "kicked_by_host".into(),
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
    devices: Vec<AudioDeviceInfo>,
    preferred_virtual_sink_id: Option<String>,
    interfaces: Vec<NetworkInterfaceInfo>,
    selected_ip: String,
    listener_url: String,
    qr_svg: String,
    clients: Vec<ClientInfo>,
    firewall_command: String,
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
    let qr_svg = generate_qr_svg(&listener_url);

    let effective_udp_port = state.udp_audio_port().unwrap_or(UDP_AUDIO_PORT);
    let firewall_command = format!(
        "New-NetFirewallRule -DisplayName \"LAN Audio Cast TCP {}\" -Direction Inbound -Action Allow -Protocol TCP -LocalPort {} -Profile Private; New-NetFirewallRule -DisplayName \"LAN Audio Cast UDP\" -Direction Inbound -Action Allow -Protocol UDP -LocalPort {},{} -Profile Private",
        state.port, state.port, DISCOVERY_PORT, effective_udp_port
    );

    Json(AdminStateResponse {
        status: state.status_snapshot(),
        devices,
        preferred_virtual_sink_id,
        interfaces,
        selected_ip,
        listener_url,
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
        Json(serde_json::json!({ "kicked": true, "id": id })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(serde_json::json!({ "kicked": false, "error": "Client not found" })),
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
    let Some(url) = format_validated_qr_listener_url(&query.ip, state.port) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "Invalid IP address or hostname" })),
        )
            .into_response();
    };
    let qr_svg = generate_qr_svg(&url);
    Json(serde_json::json!({
        "listener_url": url,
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
    async fn mp3_stream_enforces_kick_cooldown_until_manual_reconnect() {
        let state = AppState::new(8080);
        let client_ip = std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 168, 1, 88));
        let (id, _kick) = state.register_client(client_ip, Some("Android"), ClientMode::PocketMp3);
        assert!(state.kick_client(id));

        let app = build_router(Arc::clone(&state));
        let mut auto_retry = HttpRequest::builder()
            .uri("/stream.mp3")
            .body(Body::empty())
            .unwrap();
        auto_retry
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55001)));
        let blocked = app.clone().oneshot(auto_retry).await.unwrap();
        assert_eq!(blocked.status(), StatusCode::FORBIDDEN);

        let mut manual_retry = HttpRequest::builder()
            .uri("/stream.mp3?manual=1")
            .body(Body::empty())
            .unwrap();
        manual_retry
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::new(client_ip, 55002)));
        let cleared = app.oneshot(manual_retry).await.unwrap();
        // Kick cleared -> now fails only with 503 because host broadcast is idle in unit test
        assert_eq!(cleared.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert!(!state.is_mp3_kicked(client_ip));
    }
}
