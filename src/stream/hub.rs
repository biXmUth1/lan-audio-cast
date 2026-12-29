use anyhow::{anyhow, Result};
use bytes::Bytes;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{
    atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering},
    Arc, Mutex, RwLock,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::{broadcast, oneshot, watch};
use tracing::{info, warn};
use uuid::Uuid;

use crate::audio::capture::{start_capture, CaptureHandle, CaptureMode, PcmChunk};
use crate::audio::chirp::ChirpScheduleEvent;
use crate::audio::delay::GlideSpeed;
use crate::audio::devices::list_audio_devices;
use crate::audio::monitor::{start_local_monitor, LocalMonitorHandle};
use crate::audio::policy::DefaultEndpointGuard;
use crate::audio::{
    preferred_virtual_sink, AudioControls, AudioDeviceInfo, AudioVizFrame, DeviceKind,
    SharedAudioControls, DEFAULT_SYNC_DELAY_MS, MAX_SYNC_DELAY_MS, MIN_SYNC_DELAY_MS,
    TARGET_CHANNELS, TARGET_SAMPLE_RATE,
};
use crate::server::auth::{PairingManager, PairingSnapshot};
use crate::stream::mp3_encoder::{is_ffmpeg_available, spawn_mp3_encoder, Mp3EncoderHandle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KickReason {
    KickedByHost,
    PairingReset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClientMode {
    PocketMp3,
    LowLatencyWs,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ClientTelemetry {
    pub client_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_name: Option<String>,
    pub output_route: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_name: Option<String>,
    pub hw_latency_ms: f32,
    pub sync_error_ms: f32,
    pub rtt_ms: f32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    pub id: Uuid,
    pub ip: String,
    pub device_label: String,
    pub mode: ClientMode,
    pub connected_at_unix: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub telemetry: Option<ClientTelemetry>,
}

struct ClientEntry {
    info: ClientInfo,
    device_id: Option<String>,
    kick_tx: Option<oneshot::Sender<KickReason>>,
    last_telemetry_broadcast: Option<Instant>,
    udp_token: Option<u64>,
    udp_addr: Option<SocketAddr>,
    udp_last_seen: Option<Instant>,
    udp_fallback: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StartBroadcastRequest {
    pub silent_mode: bool,
    pub capture_device_id: Option<String>,
    pub virtual_sink_id: Option<String>,
    /// When true (default in non-silent mode), auto-follows Windows default output (Headphones <-> Speakers).
    #[serde(default = "default_true")]
    pub follow_default: bool,
    /// When true in Silent Mode (virtual sink), plays audio back to the laptop's real speakers
    /// delayed by `sync_delay_ms` for exact 0.0 ms laptop + phone acoustic sync!
    #[serde(default)]
    pub local_monitor: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize)]
pub struct BroadcastStatusSnapshot {
    pub live: bool,
    pub silent_mode: bool,
    pub local_monitor: bool,
    pub follow_default: bool,
    pub active_device_id: Option<String>,
    pub active_device_name: Option<String>,
    pub restored_device_name: Option<String>,
    pub gain: f32,
    pub muted: bool,
    pub master_delay_ms: u32,
    pub current_delay_ms: f32,
    pub tape_rate: f32,
    pub glide_speed: GlideSpeed,
    pub sync_delay_ms: u32,
    pub auto_sync_delay: bool,
    pub close_to_tray: bool,
    pub sample_rate: u32,
    pub channels: u16,
    pub mp3_available: bool,
    pub client_count: usize,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AdminEvent {
    Viz(AudioVizFrame),
    Status(BroadcastStatusSnapshot),
    Clients { clients: Vec<ClientInfo> },
    Pairing(PairingSnapshot),
}

struct ActiveSession {
    _capture: CaptureHandle,
    _local_monitor: Option<LocalMonitorHandle>,
    _mp3_encoder: Option<Mp3EncoderHandle>,
    endpoint_guard: Option<DefaultEndpointGuard>,
    silent_mode: bool,
    local_monitor: bool,
    follow_default: bool,
    active_device_id: String,
    active_device_name: String,
    restored_device_name: Option<String>,
}

pub struct AppState {
    pub port: u16,
    pub desktop_token: String,
    pub pairing: PairingManager,
    pub pcm_tx: broadcast::Sender<PcmChunk>,
    pub mp3_tx: broadcast::Sender<Bytes>,
    pub admin_tx: broadcast::Sender<AdminEvent>,
    pub chirp_tx: broadcast::Sender<ChirpScheduleEvent>,
    pub controls: SharedAudioControls,
    pub ffmpeg_available: bool,
    udp_audio_port: AtomicU16,
    sync_delay_ms: Arc<AtomicU32>,
    manual_sync_delay_ms: AtomicU32,
    auto_sync_delay: AtomicBool,
    last_sync_step_down: Mutex<Option<Instant>>,
    sync_config_tx: watch::Sender<u32>,
    close_to_tray: AtomicBool,
    seq_counter: Arc<AtomicU32>,
    session: Mutex<Option<ActiveSession>>,
    clients: RwLock<HashMap<Uuid, ClientEntry>>,
    shutdown_tx: watch::Sender<bool>,
    #[cfg(test)]
    test_live: AtomicBool,
    #[cfg(test)]
    test_ffmpeg_override: AtomicBool,
}

impl AppState {
    #[cfg(test)]
    pub fn new(port: u16) -> Arc<Self> {
        Self::build(port, PairingManager::new_in_memory())
    }

    pub fn new_persistent(port: u16) -> Arc<Self> {
        Self::build(port, PairingManager::load_default())
    }

    fn build(port: u16, pairing: PairingManager) -> Arc<Self> {
        let (pcm_tx, _) = broadcast::channel(128);
        let (mp3_tx, _) = broadcast::channel(128);
        let (admin_tx, _) = broadcast::channel(96);
        let (chirp_tx, _) = broadcast::channel(16);
        let (shutdown_tx, _) = watch::channel(false);
        let (sync_config_tx, _) = watch::channel(DEFAULT_SYNC_DELAY_MS);
        let ffmpeg_available = is_ffmpeg_available();

        if ffmpeg_available {
            info!("FFmpeg detected on PATH — MP3 Radio fallback enabled");
        } else {
            warn!("FFmpeg not found on PATH — only Synced WebSocket Mode will work");
        }

        Arc::new(Self {
            port,
            desktop_token: Uuid::new_v4().to_string(),
            pairing,
            pcm_tx,
            mp3_tx,
            admin_tx,
            chirp_tx,
            controls: Arc::new(AudioControls::default()),
            ffmpeg_available,
            udp_audio_port: AtomicU16::new(0),
            sync_delay_ms: Arc::new(AtomicU32::new(DEFAULT_SYNC_DELAY_MS)),
            manual_sync_delay_ms: AtomicU32::new(DEFAULT_SYNC_DELAY_MS),
            auto_sync_delay: AtomicBool::new(true),
            last_sync_step_down: Mutex::new(None),
            sync_config_tx,
            close_to_tray: AtomicBool::new(true),
            seq_counter: Arc::new(AtomicU32::new(1)),
            session: Mutex::new(None),
            clients: RwLock::new(HashMap::new()),
            shutdown_tx,
            #[cfg(test)]
            test_live: AtomicBool::new(false),
            #[cfg(test)]
            test_ffmpeg_override: AtomicBool::new(false),
        })
    }

    #[cfg(test)]
    pub fn enable_test_mp3_stream(&self, enabled: bool) {
        self.test_live.store(enabled, Ordering::Relaxed);
        self.test_ffmpeg_override.store(enabled, Ordering::Relaxed);
    }

    pub fn is_mp3_available(&self) -> bool {
        #[cfg(test)]
        if self.test_ffmpeg_override.load(Ordering::Relaxed) {
            return true;
        }
        self.ffmpeg_available
    }

    pub fn set_udp_audio_port(&self, port: u16) {
        self.udp_audio_port.store(port, Ordering::Relaxed);
    }

    pub fn udp_audio_port(&self) -> Option<u16> {
        let port = self.udp_audio_port.load(Ordering::Relaxed);
        (port > 0).then_some(port)
    }

    pub fn sync_delay_ms(&self) -> u32 {
        self.sync_delay_ms.load(Ordering::Relaxed)
    }

    pub fn is_auto_sync_delay(&self) -> bool {
        self.auto_sync_delay.load(Ordering::Relaxed)
    }

    pub fn subscribe_sync_delay(&self) -> watch::Receiver<u32> {
        self.sync_config_tx.subscribe()
    }

    pub fn subscribe_chirps(&self) -> broadcast::Receiver<ChirpScheduleEvent> {
        self.chirp_tx.subscribe()
    }

    pub fn request_acoustic_chirp(&self) -> bool {
        self.is_live() && self.controls.chirp.request_chirp().is_some()
    }

    pub fn set_sync_delay_config(
        &self,
        sync_delay_ms: Option<u32>,
        auto_sync_delay: Option<bool>,
    ) -> BroadcastStatusSnapshot {
        if let Some(auto) = auto_sync_delay {
            self.auto_sync_delay.store(auto, Ordering::Relaxed);
        }
        if let Some(ms) = sync_delay_ms {
            let clamped = ms.clamp(MIN_SYNC_DELAY_MS, MAX_SYNC_DELAY_MS);
            self.manual_sync_delay_ms.store(clamped, Ordering::Relaxed);
            if !self.is_auto_sync_delay() {
                self.apply_effective_sync_delay(clamped);
            }
        }
        if self.is_auto_sync_delay() {
            self.recompute_fleet_sync_delay();
        }
        let snapshot = self.status_snapshot();
        let _ = self.admin_tx.send(AdminEvent::Status(snapshot.clone()));
        snapshot
    }

    fn apply_effective_sync_delay(&self, ms: u32) {
        let clamped = ms.clamp(MIN_SYNC_DELAY_MS, MAX_SYNC_DELAY_MS);
        let prev = self.sync_delay_ms.swap(clamped, Ordering::Relaxed);
        if prev != clamped {
            let _ = self.sync_config_tx.send(clamped);
        }
    }

    /// Computes fleet-optimal `sync_delay_ms` so the slowest connected phone (Bluetooth or high-HAL
    /// Android) never clamps ahead of faster phones — keeping every phone locked at 0 ms spread.
    fn recompute_fleet_sync_delay(&self) {
        if !self.is_auto_sync_delay() {
            return;
        }
        let floor_ms = self.manual_sync_delay_ms.load(Ordering::Relaxed);
        let fleet_req = {
            let map = self.clients.read().unwrap();
            let mut max_req = floor_ms as f32;
            for entry in map.values() {
                if entry.info.mode != ClientMode::LowLatencyWs {
                    continue;
                }
                if let Some(ref tel) = entry.info.telemetry {
                    // 10 ms chunkization + 35 ms Wi-Fi/5G coexistence jitter cushion
                    let needed = tel.hw_latency_ms + (tel.rtt_ms * 0.5) + 45.0;
                    if needed.is_finite() && needed > max_req {
                        max_req = needed;
                    }
                }
            }
            (max_req.ceil() as u32).clamp(MIN_SYNC_DELAY_MS, MAX_SYNC_DELAY_MS)
        };

        let cur = self.sync_delay_ms();
        if fleet_req > cur {
            // Immediate step-up so zero phones clamp or echo
            if let Ok(mut ts) = self.last_sync_step_down.lock() {
                *ts = None;
            }
            self.apply_effective_sync_delay(fleet_req);
            let _ = self.admin_tx.send(AdminEvent::Status(self.status_snapshot()));
        } else if cur.saturating_sub(fleet_req) >= 10 {
            // Asymmetric 3s hold + 10ms deadband before stepping down so target stays rock-steady
            let can_step_down = self
                .last_sync_step_down
                .lock()
                .ok()
                .map(|mut slot| {
                    let now = Instant::now();
                    match *slot {
                        None => {
                            *slot = Some(now);
                            false
                        }
                        Some(started) if now.duration_since(started) >= Duration::from_secs(3) => {
                            *slot = None;
                            true
                        }
                        _ => false,
                    }
                })
                .unwrap_or(false);
            if can_step_down {
                self.apply_effective_sync_delay(fleet_req);
                let _ = self.admin_tx.send(AdminEvent::Status(self.status_snapshot()));
            }
        } else if let Ok(mut ts) = self.last_sync_step_down.lock() {
            *ts = None;
        }
    }

    pub fn set_master_delay(
        &self,
        delay_ms: Option<u32>,
        glide_speed: Option<GlideSpeed>,
    ) -> BroadcastStatusSnapshot {
        if let Some(ms) = delay_ms {
            self.controls.set_target_delay_ms(ms);
            if !self.is_live() {
                self.controls
                    .store_delay_telemetry(self.controls.target_delay_ms() as f32, 1.0);
            }
        }
        if let Some(speed) = glide_speed {
            self.controls.set_glide_speed(speed);
        }
        let snapshot = self.status_snapshot();
        let _ = self.admin_tx.send(AdminEvent::Status(snapshot.clone()));
        snapshot
    }

    pub fn close_to_tray(&self) -> bool {
        self.close_to_tray.load(Ordering::Relaxed)
    }

    pub fn set_close_to_tray(&self, close_to_tray: bool) -> BroadcastStatusSnapshot {
        self.close_to_tray.store(close_to_tray, Ordering::Relaxed);
        let snapshot = self.status_snapshot();
        let _ = self.admin_tx.send(AdminEvent::Status(snapshot.clone()));
        snapshot
    }

    pub fn set_window_visible(&self, visible: bool) {
        self.controls.set_window_visible(visible);
    }

    pub fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
    }

    pub fn trigger_shutdown(&self) {
        self.stop_broadcast();
        let _ = self.shutdown_tx.send(true);
    }

    pub fn is_live(&self) -> bool {
        #[cfg(test)]
        if self.test_live.load(Ordering::Relaxed) {
            return true;
        }
        self.session.lock().map(|g| g.is_some()).unwrap_or(false)
    }

    pub fn status_snapshot(&self) -> BroadcastStatusSnapshot {
        let client_count = self.clients.read().map(|c| c.len()).unwrap_or(0);
        let session = self.session.lock().ok();
        let (
            live,
            silent_mode,
            local_monitor,
            follow_default,
            active_device_id,
            active_device_name,
            restored_device_name,
        ) = match session.as_deref().and_then(|s| s.as_ref()) {
            Some(s) => (
                true,
                s.silent_mode,
                s.local_monitor,
                s.follow_default,
                Some(s.active_device_id.clone()),
                Some(s.active_device_name.clone()),
                s.restored_device_name.clone(),
            ),
            None => (false, false, false, false, None, None, None),
        };

        BroadcastStatusSnapshot {
            live,
            silent_mode,
            local_monitor,
            follow_default,
            active_device_id,
            active_device_name,
            restored_device_name,
            gain: self.controls.gain(),
            muted: self.controls.is_muted(),
            master_delay_ms: self.controls.target_delay_ms(),
            current_delay_ms: self.controls.current_delay_ms(),
            tape_rate: self.controls.current_tape_rate(),
            glide_speed: self.controls.glide_speed(),
            sync_delay_ms: self.sync_delay_ms(),
            auto_sync_delay: self.is_auto_sync_delay(),
            close_to_tray: self.close_to_tray(),
            sample_rate: TARGET_SAMPLE_RATE,
            channels: TARGET_CHANNELS,
            mp3_available: self.ffmpeg_available,
            client_count,
        }
    }

    pub fn start_broadcast(
        self: &Arc<Self>,
        req: StartBroadcastRequest,
    ) -> Result<BroadcastStatusSnapshot> {
        // Stop any existing broadcast cleanly before starting a new one.
        self.stop_broadcast();

        let devices = list_audio_devices()?;
        if devices.is_empty() {
            return Err(anyhow!("No active Windows audio devices found"));
        }

        let mut endpoint_guard: Option<DefaultEndpointGuard> = None;
        let mut restored_device_name: Option<String> = None;
        let mut previous_physical_id: Option<String> = None;
        let mut follow_default = false;

        let (capture_mode, target_device): (CaptureMode, AudioDeviceInfo) = if req.silent_mode {
            let sink_id = req
                .virtual_sink_id
                .filter(|id| !id.is_empty())
                .or_else(|| preferred_virtual_sink(&devices))
                .ok_or_else(|| {
                    anyhow!(
                        "Silent Laptop Mode requires a virtual audio output device (e.g. Virtual Speakers for AudioRelay or VB-Audio Voicemeeter VAIO)"
                    )
                })?;

            let sink_dev = devices
                .iter()
                .find(|d| d.id == sink_id && d.kind == DeviceKind::Render)
                .cloned()
                .ok_or_else(|| anyhow!("Selected virtual sink device was not found"))?;

            let guard = DefaultEndpointGuard::switch_to(&sink_dev.id)?;
            if let Some(prev_id) = guard.previous_device_id() {
                previous_physical_id = Some(prev_id.to_string());
                restored_device_name = devices
                    .iter()
                    .find(|d| d.id == prev_id)
                    .map(|d| d.name.clone());
            }
            endpoint_guard = Some(guard);
            (
                CaptureMode::Fixed {
                    device_id: sink_dev.id.clone(),
                    kind: sink_dev.kind,
                },
                sink_dev,
            )
        } else {
            let explicit_id = req
                .capture_device_id
                .as_deref()
                .filter(|id| !id.is_empty() && *id != "__default__");

            if explicit_id.is_none() || req.follow_default && explicit_id.is_none() {
                follow_default = true;
                let def_render = devices
                    .iter()
                    .find(|d| d.kind == DeviceKind::Render && d.is_default)
                    .cloned()
                    .or_else(|| devices.iter().find(|d| d.kind == DeviceKind::Render).cloned())
                    .ok_or_else(|| anyhow!("No active Windows playback output device found"))?;
                (CaptureMode::FollowDefaultRender, def_render)
            } else {
                let chosen = devices
                    .iter()
                    .find(|d| Some(d.id.as_str()) == explicit_id)
                    .cloned()
                    .or_else(|| {
                        devices
                            .iter()
                            .find(|d| d.kind == DeviceKind::Render && d.is_default)
                            .cloned()
                    })
                    .or_else(|| devices.first().cloned())
                    .ok_or_else(|| anyhow!("Could not select an audio device to capture"))?;
                (
                    CaptureMode::Fixed {
                        device_id: chosen.id.clone(),
                        kind: chosen.kind,
                    },
                    chosen,
                )
            }
        };

        let pcm_tx = self.pcm_tx.clone();
        let admin_tx_viz = self.admin_tx.clone();
        let controls = Arc::clone(&self.controls);
        let weak_change = Arc::downgrade(self);
        let weak_end = Arc::downgrade(self);
        let chirp_tx = self.chirp_tx.clone();

        let capture_res = start_capture(
            capture_mode,
            controls,
            Arc::clone(&self.seq_counter),
            move |chunk| {
                let _ = pcm_tx.send(chunk);
            },
            move |viz| {
                let _ = admin_tx_viz.send(AdminEvent::Viz(viz));
            },
            move |new_id, new_name| {
                if let Some(st) = weak_change.upgrade() {
                    if let Ok(mut slot) = st.session.lock() {
                        if let Some(ref mut sess) = *slot {
                            sess.active_device_id = new_id;
                            sess.active_device_name = new_name;
                        }
                    }
                    let snap = st.status_snapshot();
                    let _ = st.admin_tx.send(AdminEvent::Status(snap));
                }
            },
            move || {
                if let Some(st) = weak_end.upgrade() {
                    warn!("Capture thread exited unexpectedly — clearing active session");
                    let prev = st.session.lock().ok().and_then(|mut s| s.take());
                    if let Some(mut active) = prev {
                        drop(active._local_monitor);
                        drop(active._mp3_encoder);
                        if let Some(guard) = active.endpoint_guard.take() {
                            guard.restore();
                        }
                    }
                    let snap = st.status_snapshot();
                    let _ = st.admin_tx.send(AdminEvent::Status(snap));
                }
            },
            move |ev| {
                let _ = chirp_tx.send(ev);
            },
        );

        let capture = match capture_res {
            Ok(c) => c,
            Err(err) => {
                // Ensure Windows speakers are immediately restored if WASAPI init failed.
                if let Some(g) = endpoint_guard {
                    g.restore();
                }
                return Err(err);
            }
        };

        // Optional 0.0 ms synced local laptop speaker monitor when using a virtual sink
        let mut local_monitor_active = false;
        let local_monitor_handle = if req.silent_mode && req.local_monitor {
            let physical_id = previous_physical_id.or_else(|| {
                devices
                    .iter()
                    .find(|d| {
                        d.kind == DeviceKind::Render
                            && d.id != target_device.id
                            && !d.is_virtual_sink
                    })
                    .map(|d| d.id.clone())
            });
            if let Some(phys_id) = physical_id {
                match start_local_monitor(
                    phys_id,
                    target_device.id.clone(),
                    self.pcm_tx.subscribe(),
                    Arc::clone(&self.sync_delay_ms),
                    Arc::clone(&self.controls),
                ) {
                    Ok(handle) => {
                        local_monitor_active = true;
                        Some(handle)
                    }
                    Err(err) => {
                        warn!("Could not start synced laptop speaker monitor: {err:#}");
                        None
                    }
                }
            } else {
                warn!("No physical speaker device available for synced local monitor");
                None
            }
        } else {
            None
        };

        let mp3_encoder = if self.ffmpeg_available {
            Some(spawn_mp3_encoder(self.pcm_tx.clone(), self.mp3_tx.clone()))
        } else {
            None
        };

        {
            let mut slot = self.session.lock().unwrap();
            *slot = Some(ActiveSession {
                _capture: capture,
                _local_monitor: local_monitor_handle,
                _mp3_encoder: mp3_encoder,
                endpoint_guard,
                silent_mode: req.silent_mode,
                local_monitor: local_monitor_active,
                follow_default,
                active_device_id: target_device.id.clone(),
                active_device_name: target_device.name.clone(),
                restored_device_name,
            });
        }

        info!(
            "Broadcast started on '{}' (silent_mode={}, follow_default={}, local_monitor={})",
            target_device.name, req.silent_mode, follow_default, local_monitor_active
        );

        let snapshot = self.status_snapshot();
        let _ = self.admin_tx.send(AdminEvent::Status(snapshot.clone()));
        Ok(snapshot)
    }

    pub fn stop_broadcast(&self) -> BroadcastStatusSnapshot {
        let prev = {
            let mut slot = self.session.lock().unwrap();
            slot.take()
        };

        if let Some(mut active) = prev {
            drop(active._local_monitor);
            drop(active._mp3_encoder);
            drop(active._capture);
            if let Some(guard) = active.endpoint_guard.take() {
                guard.restore();
            }
            info!("Broadcast stopped cleanly");
        }

        let snapshot = self.status_snapshot();
        let mut idle_viz = AudioVizFrame::default();
        idle_viz.target_delay_ms = self.controls.target_delay_ms();
        idle_viz.current_delay_ms = idle_viz.target_delay_ms as f32;
        let _ = self.admin_tx.send(AdminEvent::Viz(idle_viz));
        let _ = self.admin_tx.send(AdminEvent::Status(snapshot.clone()));
        snapshot
    }

    pub fn set_gain_and_mute(
        &self,
        gain: Option<f32>,
        muted: Option<bool>,
    ) -> BroadcastStatusSnapshot {
        if let Some(g) = gain {
            self.controls.set_gain(g);
        }
        if let Some(m) = muted {
            self.controls.set_muted(m);
        }
        let snapshot = self.status_snapshot();
        let _ = self.admin_tx.send(AdminEvent::Status(snapshot.clone()));
        snapshot
    }

    pub fn register_client(
        &self,
        ip: IpAddr,
        user_agent: Option<&str>,
        mode: ClientMode,
        device_id: Option<String>,
    ) -> (Uuid, oneshot::Receiver<KickReason>) {
        let id = Uuid::new_v4();
        let (kick_tx, kick_rx) = oneshot::channel();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let udp_token = if mode == ClientMode::LowLatencyWs {
            Some((Uuid::new_v4().as_u128() as u64) | 1)
        } else {
            None
        };

        let info = ClientInfo {
            id,
            ip: ip.to_canonical().to_string(),
            device_label: parse_user_agent(user_agent.unwrap_or("")),
            mode,
            connected_at_unix: now,
            telemetry: None,
        };

        {
            let mut map = self.clients.write().unwrap();
            map.insert(
                id,
                ClientEntry {
                    info,
                    device_id,
                    kick_tx: Some(kick_tx),
                    last_telemetry_broadcast: None,
                    udp_token,
                    udp_addr: None,
                    udp_last_seen: None,
                    udp_fallback: false,
                },
            );
        }

        self.broadcast_clients();
        (id, kick_rx)
    }

    pub fn client_udp_token(&self, id: Uuid) -> Option<u64> {
        self.clients
            .read()
            .ok()
            .and_then(|m| m.get(&id).and_then(|e| e.udp_token))
    }

    pub fn refresh_udp_peer(&self, token: u64, peer: SocketAddr) -> bool {
        let peer_ip = peer.ip().to_canonical();
        if let Ok(mut map) = self.clients.write() {
            for entry in map.values_mut() {
                if entry.udp_token == Some(token) && !entry.udp_fallback {
                    if self.pairing.is_blocked(peer_ip, entry.device_id.as_deref()) {
                        return false;
                    }
                    let ip_matches = entry
                        .info
                        .ip
                        .parse::<IpAddr>()
                        .map(|ws_ip| ws_ip.to_canonical() == peer_ip)
                        .unwrap_or(false);
                    if !ip_matches {
                        warn!(
                            "Rejected UDP token from mismatched IP {} (expected {})",
                            peer_ip, entry.info.ip
                        );
                        return false;
                    }
                    entry.udp_addr = Some(peer);
                    entry.udp_last_seen = Some(Instant::now());
                    return true;
                }
            }
        }
        false
    }

    pub fn mark_udp_fallback(&self, id: Uuid) {
        if let Ok(mut map) = self.clients.write() {
            if let Some(entry) = map.get_mut(&id) {
                entry.udp_fallback = true;
                entry.udp_addr = None;
                entry.udp_last_seen = None;
            }
        }
    }

    pub fn active_udp_peers(&self) -> Vec<SocketAddr> {
        let now = Instant::now();
        self.clients
            .read()
            .ok()
            .map(|map| {
                map.values()
                    .filter_map(|e| {
                        if e.udp_fallback {
                            return None;
                        }
                        let addr = e.udp_addr?;
                        let seen = e.udp_last_seen?;
                        if now.duration_since(seen) <= Duration::from_secs(5) {
                            Some(addr)
                        } else {
                            None
                        }
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_client_using_udp(&self, id: Uuid) -> bool {
        let now = Instant::now();
        self.clients
            .read()
            .ok()
            .and_then(|map| {
                let e = map.get(&id)?;
                if e.udp_fallback {
                    return Some(false);
                }
                let _ = e.udp_addr?;
                let seen = e.udp_last_seen?;
                Some(now.duration_since(seen) <= Duration::from_secs(5))
            })
            .unwrap_or(false)
    }

    pub fn unregister_client(&self, id: Uuid) {
        let removed = {
            let mut map = self.clients.write().unwrap();
            map.remove(&id).is_some()
        };
        if removed {
            self.recompute_fleet_sync_delay();
            self.broadcast_clients();
        }
    }

    pub fn update_client_telemetry(&self, id: Uuid, telemetry: ClientTelemetry) {
        let should_broadcast = {
            let mut map = self.clients.write().unwrap();
            if let Some(entry) = map.get_mut(&id) {
                if let Some(ref name) = telemetry.device_name {
                    let trimmed = name.trim();
                    if !trimmed.is_empty() {
                        entry.info.device_label = trimmed.chars().take(48).collect();
                    }
                }
                entry.info.telemetry = Some(telemetry);
                let now = Instant::now();
                let due = entry
                    .last_telemetry_broadcast
                    .map(|prev| now.duration_since(prev) >= Duration::from_millis(450))
                    .unwrap_or(true);
                if due {
                    entry.last_telemetry_broadcast = Some(now);
                }
                due
            } else {
                false
            }
        };

        self.recompute_fleet_sync_delay();
        if should_broadcast {
            let clients = self.list_clients();
            let _ = self.admin_tx.send(AdminEvent::Clients { clients });
        }
    }

    pub fn kick_client(&self, id: Uuid) -> bool {
        let mut to_disconnect: Vec<ClientEntry> = Vec::new();
        let target_meta = {
            let mut map = self.clients.write().unwrap();
            let Some(primary) = map.remove(&id) else {
                return false;
            };
            let target_ip = primary
                .info
                .ip
                .parse::<IpAddr>()
                .ok()
                .map(|ip| ip.to_canonical());
            let target_dev = primary.device_id.clone();
            let target_label = primary.info.device_label.clone();
            to_disconnect.push(primary);

            // Also disconnect any sibling sessions from the same device_id or IP.
            let sibling_ids: Vec<Uuid> = map
                .iter()
                .filter_map(|(&cid, e)| {
                    let same_dev = target_dev
                        .as_deref()
                        .map(|d| e.device_id.as_deref() == Some(d))
                        .unwrap_or(false);
                    let same_ip = target_ip
                        .zip(
                            e.info
                                .ip
                                .parse::<IpAddr>()
                                .ok()
                                .map(|ip| ip.to_canonical()),
                        )
                        .map(|(a, b)| a == b)
                        .unwrap_or(false);
                    (same_dev || same_ip).then_some(cid)
                })
                .collect();
            for sid in sibling_ids {
                if let Some(sib) = map.remove(&sid) {
                    to_disconnect.push(sib);
                }
            }

            (target_ip, target_dev, target_label)
        };

        if let Some(ip) = target_meta.0 {
            let snap = self
                .pairing
                .block_device(target_meta.1.as_deref(), ip, &target_meta.2);
            let _ = self.admin_tx.send(AdminEvent::Pairing(snap));
        }

        for mut entry in to_disconnect {
            if let Some(tx) = entry.kick_tx.take() {
                let _ = tx.send(KickReason::KickedByHost);
            }
        }
        self.recompute_fleet_sync_delay();
        self.broadcast_clients();
        true
    }

    pub fn set_pin_required(&self, required: bool) -> PairingSnapshot {
        let snap = self.pairing.set_pin_required(required);
        let _ = self.admin_tx.send(AdminEvent::Pairing(snap.clone()));
        snap
    }

    pub fn regenerate_pin(&self) -> PairingSnapshot {
        let snap = self.pairing.regenerate_pin();
        let _ = self.admin_tx.send(AdminEvent::Pairing(snap.clone()));
        snap
    }

    pub fn allow_blocked_device(&self, block_id: Uuid) -> Option<PairingSnapshot> {
        let snap = self.pairing.allow_blocked_device(block_id)?;
        let _ = self.admin_tx.send(AdminEvent::Pairing(snap.clone()));
        Some(snap)
    }

    pub fn forget_all_devices(&self) -> PairingSnapshot {
        let snap = self.pairing.forget_all_devices();
        let drained: Vec<ClientEntry> = {
            let mut map = self.clients.write().unwrap();
            map.drain().map(|(_, v)| v).collect()
        };
        for mut entry in drained {
            if let Some(tx) = entry.kick_tx.take() {
                let _ = tx.send(KickReason::PairingReset);
            }
        }
        self.recompute_fleet_sync_delay();
        self.broadcast_clients();
        let _ = self.admin_tx.send(AdminEvent::Pairing(snap.clone()));
        snap
    }

    pub fn notify_pairing_updated(&self, snap: PairingSnapshot) {
        let _ = self.admin_tx.send(AdminEvent::Pairing(snap));
    }

    pub fn list_clients(&self) -> Vec<ClientInfo> {
        let map = self.clients.read().unwrap();
        let mut list: Vec<ClientInfo> = map.values().map(|e| e.info.clone()).collect();
        list.sort_by_key(|c| c.connected_at_unix);
        list
    }

    fn broadcast_clients(&self) {
        let clients = self.list_clients();
        let _ = self.admin_tx.send(AdminEvent::Clients { clients });
        let _ = self.admin_tx.send(AdminEvent::Status(self.status_snapshot()));
    }
}

pub fn parse_user_agent(ua: &str) -> String {
    let lower = ua.to_ascii_lowercase();
    if lower.contains("lanaudiocast-android") {
        return "Android App".to_string();
    }
    if lower.contains("lanaudiocast-ios") {
        return "iOS App".to_string();
    }
    let os = if lower.contains("iphone") {
        "iPhone"
    } else if lower.contains("ipad") {
        "iPad"
    } else if lower.contains("android") {
        "Android"
    } else if lower.contains("windows") {
        "Windows"
    } else if lower.contains("mac os x") || lower.contains("macintosh") {
        "macOS"
    } else if lower.contains("linux") {
        "Linux"
    } else {
        "Device"
    };

    let browser = if lower.contains("edg/") || lower.contains("edga/") || lower.contains("edgios/")
    {
        "Edge"
    } else if lower.contains("firefox") || lower.contains("fxios") {
        "Firefox"
    } else if lower.contains("crios") || lower.contains("chrome") {
        "Chrome"
    } else if lower.contains("safari") {
        "Safari"
    } else if lower.contains("vlc") {
        "VLC"
    } else {
        "Browser"
    };

    format!("{os} · {browser}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr};

    #[tokio::test]
    async fn client_registry_tracks_and_kicks_clients() {
        let state = AppState::new(8080);
        let (id1, mut kick1) = state.register_client(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)),
            Some("Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15 Safari/604.1"),
            ClientMode::PocketMp3,
            Some("iphone-dev-1".into()),
        );
        let (id2, _kick2) = state.register_client(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 11)),
            Some("Mozilla/5.0 (Linux; Android 14; Pixel 8) Chrome/120.0.0.0 Mobile Safari/537.36"),
            ClientMode::LowLatencyWs,
            Some("android-dev-2".into()),
        );

        let clients = state.list_clients();
        assert_eq!(clients.len(), 2);
        assert!(clients
            .iter()
            .any(|c| c.id == id1 && c.device_label == "iPhone · Safari"));
        assert!(clients
            .iter()
            .any(|c| c.id == id2 && c.device_label == "Android · Chrome"));

        assert!(state.kick_client(id1));
        assert_eq!(kick1.try_recv(), Ok(KickReason::KickedByHost));
        assert_eq!(state.list_clients().len(), 1);
        assert!(state
            .pairing
            .is_blocked(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10)), Some("iphone-dev-1")));

        state.unregister_client(id2);
        assert_eq!(state.list_clients().len(), 0);
    }

    #[tokio::test]
    async fn client_telemetry_updates_label_and_hardware_metrics() {
        let state = AppState::new(8080);
        let (id, _kick) = state.register_client(
            IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)),
            Some("LanAudioCast-Android/0.4.0"),
            ClientMode::LowLatencyWs,
            Some("pixel-8-pro".into()),
        );
        assert_eq!(state.list_clients()[0].device_label, "Android App");

        state.update_client_telemetry(
            id,
            ClientTelemetry {
                client_kind: "android_native".to_string(),
                device_name: Some("Pixel 8 Pro".to_string()),
                output_route: "bluetooth".to_string(),
                output_name: Some("Sony WH-1000XM5".to_string()),
                hw_latency_ms: 184.5,
                sync_error_ms: -0.7,
                rtt_ms: 2.9,
            },
        );

        let clients = state.list_clients();
        assert_eq!(clients[0].device_label, "Pixel 8 Pro");
        let tel = clients[0].telemetry.as_ref().expect("telemetry attached");
        assert_eq!(tel.output_route, "bluetooth");
        assert!((tel.hw_latency_ms - 184.5).abs() < 0.01);
        // Fleet Auto Sync Coordinator should immediately raise sync_delay_ms above 184.5 + 1.45 + 45 = 231ms
        assert!(
            state.sync_delay_ms() >= 231,
            "Auto fleet sync should expand with 45ms Wi-Fi jitter cushion, got {}",
            state.sync_delay_ms()
        );
    }

    #[tokio::test]
    async fn kick_blocks_client_until_explicitly_allowed_on_desktop() {
        let state = AppState::new(8080);
        let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
        let (id, _kick) = state.register_client(
            ip,
            Some("Android"),
            ClientMode::PocketMp3,
            Some("dev-77".into()),
        );
        assert!(state.kick_client(id));
        assert!(state.pairing.is_blocked(ip, Some("dev-77")));

        let block_id = state.pairing.snapshot().blocked_devices[0].id;
        assert!(state.allow_blocked_device(block_id).is_some());
        assert!(!state.pairing.is_blocked(ip, Some("dev-77")));
    }

    #[tokio::test]
    async fn udp_peer_refresh_rejects_mismatched_ip_and_accepts_owner_ip() {
        let state = AppState::new(8080);
        let owner_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
        let spoof_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99));
        let (id, _kick) = state.register_client(
            owner_ip,
            Some("LanAudioCast-Android/0.4.0"),
            ClientMode::LowLatencyWs,
            Some("owner-dev".into()),
        );
        let token = state.client_udp_token(id).expect("ws client gets udp token");

        assert!(
            !state.refresh_udp_peer(token, SocketAddr::new(spoof_ip, 55_555)),
            "UDP heartbeat from mismatched LAN IP must be rejected"
        );
        assert!(!state.is_client_using_udp(id));

        assert!(
            state.refresh_udp_peer(token, SocketAddr::new(owner_ip, 55_555)),
            "UDP heartbeat from registered WS IP should activate UDP fast-path"
        );
        assert!(state.is_client_using_udp(id));
        assert_eq!(state.active_udp_peers(), vec![SocketAddr::new(owner_ip, 55_555)]);

        // Kicking the client immediately revokes its UDP token and drops it from active_udp_peers.
        assert!(state.kick_client(id));
        assert!(!state.refresh_udp_peer(token, SocketAddr::new(owner_ip, 55_555)));
        assert!(state.active_udp_peers().is_empty());
    }
}
