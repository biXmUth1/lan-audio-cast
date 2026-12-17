use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::UdpSocket;
use tracing::{debug, info, warn};

use crate::server::network::{list_lan_interfaces, primary_lan_ip};
use crate::stream::hub::AppState;

/// UDP port used for zero-config LAN host discovery by native Android/iOS apps.
pub const DISCOVERY_PORT: u16 = 48_291;
/// Probe payload sent by mobile clients requesting an immediate unicast beacon reply.
pub const DISCOVERY_PROBE_MAGIC: &str = "LAN_AUDIO_CAST_DISCOVER";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DiscoveryBeacon {
    pub app: String,
    pub version: String,
    pub host_name: String,
    pub ip: String,
    pub port: u16,
    pub live: bool,
    pub sample_rate: u32,
    pub channels: u16,
}

fn local_host_name() -> String {
    std::env::var("COMPUTERNAME")
        .or_else(|_| std::env::var("HOSTNAME"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "LAN Audio Cast Host".to_string())
}

pub fn build_beacon(state: &AppState) -> DiscoveryBeacon {
    let snap = state.status_snapshot();
    DiscoveryBeacon {
        app: "lan-audio-cast".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        host_name: local_host_name(),
        ip: primary_lan_ip(),
        port: state.port,
        live: snap.live,
        sample_rate: snap.sample_rate,
        channels: snap.channels,
    }
}

pub fn build_beacon_json(state: &AppState) -> String {
    serde_json::to_string(&build_beacon(state)).unwrap_or_default()
}

/// Computes unique UDP broadcast destinations: global broadcast plus /24 directed
/// broadcast for each active LAN interface so multi-homed Windows PCs reliably
/// reach physical phones on Wi-Fi routers.
fn broadcast_targets() -> Vec<SocketAddr> {
    let mut addrs: HashSet<Ipv4Addr> = HashSet::new();
    addrs.insert(Ipv4Addr::BROADCAST);

    for iface in list_lan_interfaces() {
        if let Ok(ip) = iface.ip.parse::<Ipv4Addr>() {
            if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                let [a, b, c, _] = ip.octets();
                addrs.insert(Ipv4Addr::new(a, b, c, 255));
            }
        }
    }

    addrs
        .into_iter()
        .map(|ip| SocketAddr::V4(SocketAddrV4::new(ip, DISCOVERY_PORT)))
        .collect()
}

/// Spawns a non-blocking UDP discovery beacon + probe responder that stops cleanly on shutdown.
pub fn spawn_discovery_service(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let socket = match UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], DISCOVERY_PORT))).await {
            Ok(s) => {
                info!("LAN UDP discovery listening on port {DISCOVERY_PORT}");
                s
            }
            Err(err) => {
                warn!(
                    "Could not bind UDP discovery port {DISCOVERY_PORT} ({err}); falling back to outbound-only beacons"
                );
                match UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], 0))).await {
                    Ok(s) => s,
                    Err(e) => {
                        warn!("LAN UDP discovery disabled ({e})");
                        return;
                    }
                }
            }
        };

        if let Err(err) = socket.set_broadcast(true) {
            warn!("Failed to enable SO_BROADCAST on discovery socket: {err}");
        }

        let mut shutdown_rx = state.subscribe_shutdown();
        let mut ticker = tokio::time::interval(Duration::from_millis(1500));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut buf = [0u8; 512];

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                _ = ticker.tick() => {
                    let payload = build_beacon_json(&state);
                    for target in broadcast_targets() {
                        if let Err(err) = socket.send_to(payload.as_bytes(), target).await {
                            debug!("UDP beacon send to {target} skipped: {err}");
                        }
                    }
                }
                recv = socket.recv_from(&mut buf) => {
                    if let Ok((len, peer)) = recv {
                        if let Ok(text) = std::str::from_utf8(&buf[..len]) {
                            if text.trim() == DISCOVERY_PROBE_MAGIC {
                                let payload = build_beacon_json(&state);
                                let _ = socket.send_to(payload.as_bytes(), peer).await;
                            }
                        }
                    }
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beacon_json_contains_expected_fields() {
        let state = AppState::new(8080);
        let json_str = build_beacon_json(&state);
        let parsed: DiscoveryBeacon = serde_json::from_str(&json_str).expect("valid beacon json");
        assert_eq!(parsed.app, "lan-audio-cast");
        assert_eq!(parsed.port, 8080);
        assert_eq!(parsed.sample_rate, 48_000);
        assert_eq!(parsed.channels, 2);
        assert!(!parsed.live);
        assert!(!parsed.host_name.is_empty());
    }

    #[tokio::test]
    async fn udp_probe_receives_immediate_beacon_reply() {
        let state = AppState::new(18090);
        let server_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server_sock.local_addr().unwrap();

        let state_clone = Arc::clone(&state);
        let responder = tokio::spawn(async move {
            let mut buf = [0u8; 256];
            let (len, peer) = server_sock.recv_from(&mut buf).await.unwrap();
            let text = std::str::from_utf8(&buf[..len]).unwrap();
            if text.trim() == DISCOVERY_PROBE_MAGIC {
                let reply = build_beacon_json(&state_clone);
                server_sock.send_to(reply.as_bytes(), peer).await.unwrap();
            }
        });

        let client_sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock
            .send_to(DISCOVERY_PROBE_MAGIC.as_bytes(), server_addr)
            .await
            .unwrap();

        let mut reply_buf = [0u8; 512];
        let (n, _) = tokio::time::timeout(
            Duration::from_secs(2),
            client_sock.recv_from(&mut reply_buf),
        )
        .await
        .expect("timed out waiting for discovery reply")
        .unwrap();

        let beacon: DiscoveryBeacon = serde_json::from_slice(&reply_buf[..n]).unwrap();
        assert_eq!(beacon.app, "lan-audio-cast");
        assert_eq!(beacon.port, 18090);
        responder.await.unwrap();
    }
}
