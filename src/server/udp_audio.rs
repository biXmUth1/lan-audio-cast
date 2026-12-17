use bytes::{BufMut, BytesMut};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use tokio::net::UdpSocket;
use tokio::sync::broadcast;
use tracing::{debug, info, warn};

use crate::stream::hub::AppState;

/// UDP fast-path audio port streaming MTU-safe 5ms PCM packets to native mobile clients.
pub const UDP_AUDIO_PORT: u16 = 48_292;
const MAGIC_HEARTBEAT: &[u8; 4] = b"LACU";
const MAGIC_ACK: &[u8; 4] = b"LACA";

fn build_sub_packet(sub_seq: u32, sample_rate: u32, capture_ts_us: i64, pcm_slice: &[u8]) -> Vec<u8> {
    let mut pkt = BytesMut::with_capacity(16 + pcm_slice.len());
    pkt.put_u32_le(sub_seq);
    pkt.put_u32_le(sample_rate);
    pkt.put_i64_le(capture_ts_us);
    pkt.put_slice(pcm_slice);
    pkt.to_vec()
}

pub fn parse_udp_heartbeat(buf: &[u8]) -> Option<u64> {
    if buf.len() < 12 || &buf[..4] != MAGIC_HEARTBEAT {
        return None;
    }
    let token_bytes: [u8; 8] = buf[4..12].try_into().ok()?;
    Some(u64::from_le_bytes(token_bytes))
}

/// Spawns non-blocking UDP `:48292` audio transport:
/// - Accepts 12-byte token heartbeats from authenticated `/ws/audio` peers
/// - Replies with 12-byte `LACA` ACK so clients verify UDP reachability immediately
/// - Splits each 10ms `PcmChunk` (1920B) into two 5ms MTU-safe UDP datagrams (976B total)
pub fn spawn_udp_audio_service(state: Arc<AppState>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let socket = match UdpSocket::bind(SocketAddr::from(([0, 0, 0, 0], UDP_AUDIO_PORT))).await {
            Ok(s) => {
                info!("UDP low-latency audio fast-path listening on port {UDP_AUDIO_PORT}");
                s
            }
            Err(err) => {
                warn!("Could not bind UDP audio port {UDP_AUDIO_PORT} ({err}); using WebSocket TCP only");
                return;
            }
        };

        let mut shutdown_rx = state.subscribe_shutdown();
        let mut pcm_rx = state.pcm_tx.subscribe();
        let mut recv_buf = [0u8; 128];

        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => {
                    if *shutdown_rx.borrow() {
                        break;
                    }
                }
                recv = socket.recv_from(&mut recv_buf) => {
                    if let Ok((len, peer)) = recv {
                        if let Some(token) = parse_udp_heartbeat(&recv_buf[..len]) {
                            if state.refresh_udp_peer(token, peer) {
                                let mut ack = [0u8; 12];
                                ack[..4].copy_from_slice(MAGIC_ACK);
                                ack[4..12].copy_from_slice(&token.to_le_bytes());
                                let _ = socket.send_to(&ack, peer).await;
                            }
                        }
                    }
                }
                chunk = pcm_rx.recv() => {
                    match chunk {
                        Ok(pcm) => {
                            let peers = state.active_udp_peers();
                            if peers.is_empty() {
                                continue;
                            }
                            let pcm_len = pcm.pcm_bytes.len();
                            let mid = (pcm_len / 2) & !3;
                            if mid == 0 || mid >= pcm_len {
                                let pkt = build_sub_packet(pcm.seq.wrapping_mul(2), pcm.sample_rate, pcm.capture_ts_us, &pcm.pcm_bytes);
                                for addr in &peers {
                                    let _ = socket.send_to(&pkt, addr).await;
                                }
                            } else {
                                let first_frames = mid / 4;
                                let half_us = (first_frames as i64 * 1_000_000) / pcm.sample_rate.max(1) as i64;
                                let pkt0 = build_sub_packet(
                                    pcm.seq.wrapping_mul(2),
                                    pcm.sample_rate,
                                    pcm.capture_ts_us,
                                    &pcm.pcm_bytes[..mid],
                                );
                                let pkt1 = build_sub_packet(
                                    pcm.seq.wrapping_mul(2).wrapping_add(1),
                                    pcm.sample_rate,
                                    pcm.capture_ts_us + half_us,
                                    &pcm.pcm_bytes[mid..],
                                );
                                for addr in &peers {
                                    let _ = socket.send_to(&pkt0, addr).await;
                                    let _ = socket.send_to(&pkt1, addr).await;
                                }
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            debug!("UDP audio broadcaster lagged by {n} chunks");
                        }
                        Err(broadcast::error::RecvError::Closed) => break,
                    }
                }
            }
        }
    })
}

pub fn same_subnet_v4(a: IpAddr, b: IpAddr) -> bool {
    match (a.to_canonical(), b.to_canonical()) {
        (IpAddr::V4(va), IpAddr::V4(vb)) => va.octets()[..3] == vb.octets()[..3],
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_udp_heartbeat_and_builds_mtu_safe_subpackets() {
        let token = 0x0123_4567_89AB_CDEFu64;
        let mut msg = [0u8; 12];
        msg[..4].copy_from_slice(MAGIC_HEARTBEAT);
        msg[4..12].copy_from_slice(&token.to_le_bytes());
        assert_eq!(parse_udp_heartbeat(&msg), Some(token));
        assert_eq!(parse_udp_heartbeat(b"BAD!12345678"), None);

        let pkt = build_sub_packet(84, 48_000, 12_345_678, &vec![0u8; 960]);
        assert_eq!(pkt.len(), 976, "5ms UDP packet + 16B header must stay well under 1472B MTU");
    }
}
