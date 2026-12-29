use axum::http::{header, HeaderMap};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::{info, warn};
use uuid::Uuid;

pub const SESSION_COOKIE_NAME: &str = "lac_session";
pub const PROTOCOL_VERSION: u32 = 2;
pub const MIN_CLIENT_VERSION: &str = "0.4.0";
pub const PER_IP_MAX_FAILURES: usize = 5;
pub const GLOBAL_MAX_FAILURES: usize = 20;
pub const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(60);
pub const ACCESS_CONTROL_ONLY_NOTICE: &str =
    "Access control only — LAN audio traffic stays unencrypted for low-latency Wi-Fi sync.";

const MAX_PAIRED_DEVICES: usize = 64;

fn default_true() -> bool {
    true
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDeviceRecord {
    pub device_id: String,
    pub device_name: String,
    /// SHA-256 hex digest of the raw pairing token. Plaintext tokens are never persisted.
    pub token_hash: String,
    pub paired_at_unix: u64,
    pub last_seen_unix: u64,
    pub last_ip: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairedDeviceSummary {
    pub device_id: String,
    pub device_name: String,
    pub last_ip: String,
    pub paired_at_unix: u64,
    pub last_seen_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockedDeviceRecord {
    pub id: Uuid,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    pub last_ip: String,
    pub device_label: String,
    pub blocked_at_unix: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedPairingState {
    host_id: String,
    #[serde(default = "default_true")]
    pin_required: bool,
    #[serde(default)]
    paired_devices: Vec<PairedDeviceRecord>,
    #[serde(default)]
    blocked_devices: Vec<BlockedDeviceRecord>,
}

impl PersistedPairingState {
    fn fresh() -> Self {
        Self {
            host_id: Uuid::new_v4().to_string(),
            pin_required: true,
            paired_devices: Vec::new(),
            blocked_devices: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PairingSnapshot {
    pub host_id: String,
    pub pin_required: bool,
    pub current_pin: String,
    pub paired_count: usize,
    pub paired_devices: Vec<PairedDeviceSummary>,
    pub blocked_devices: Vec<BlockedDeviceRecord>,
    pub access_control_only_notice: &'static str,
}

#[derive(Debug)]
pub enum PairOutcome {
    Paired {
        token: String,
        host_id: String,
        device_id: String,
        snapshot: PairingSnapshot,
    },
    Blocked,
    RateLimited {
        retry_after_secs: u64,
        scope: &'static str,
    },
    InvalidPin,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TokenCheck {
    Valid {
        device_id: String,
        device_name: String,
    },
    Blocked,
    InvalidOrRevoked,
}

struct PairingInner {
    storage_path: Option<PathBuf>,
    persisted: PersistedPairingState,
    current_pin: String,
    per_ip_failures: HashMap<IpAddr, VecDeque<Instant>>,
    global_failures: VecDeque<Instant>,
}

pub struct PairingManager {
    inner: Mutex<PairingInner>,
}

impl PairingManager {
    pub fn default_state_path() -> PathBuf {
        #[cfg(windows)]
        let base = std::env::var_os("LOCALAPPDATA")
            .or_else(|| std::env::var_os("APPDATA"))
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        #[cfg(not(windows))]
        let base = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
            })
            .unwrap_or_else(std::env::temp_dir);

        base.join("lan-audio-cast").join("pairing_state.json")
    }

    pub fn load_default() -> Self {
        Self::load_from_path(Self::default_state_path())
    }

    pub fn load_from_path(path: PathBuf) -> Self {
        let (persisted, needs_save) = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<PersistedPairingState>(&raw) {
                Ok(mut parsed) => {
                    let mut changed = false;
                    if parsed.host_id.trim().is_empty() {
                        parsed.host_id = Uuid::new_v4().to_string();
                        changed = true;
                    }
                    info!(
                        "Loaded pairing state from {} (pin_required={}, paired={}, blocked={})",
                        path.display(),
                        parsed.pin_required,
                        parsed.paired_devices.len(),
                        parsed.blocked_devices.len()
                    );
                    (parsed, changed)
                }
                Err(err) => {
                    warn!(
                        "Could not parse pairing state at {} ({err}); initializing fresh state",
                        path.display()
                    );
                    (PersistedPairingState::fresh(), true)
                }
            },
            Err(_) => (PersistedPairingState::fresh(), true),
        };

        let inner = PairingInner {
            storage_path: Some(path),
            persisted,
            current_pin: generate_six_digit_pin(),
            per_ip_failures: HashMap::new(),
            global_failures: VecDeque::new(),
        };
        if needs_save {
            inner.save_locked();
        }
        Self {
            inner: Mutex::new(inner),
        }
    }

    #[cfg(test)]
    pub fn new_in_memory() -> Self {
        Self {
            inner: Mutex::new(PairingInner {
                storage_path: None,
                persisted: PersistedPairingState::fresh(),
                current_pin: generate_six_digit_pin(),
                per_ip_failures: HashMap::new(),
                global_failures: VecDeque::new(),
            }),
        }
    }

    pub fn snapshot(&self) -> PairingSnapshot {
        self.inner.lock().unwrap().snapshot_locked()
    }

    pub fn host_id(&self) -> String {
        self.inner.lock().unwrap().persisted.host_id.clone()
    }

    pub fn pin_required(&self) -> bool {
        self.inner.lock().unwrap().persisted.pin_required
    }

    #[cfg(test)]
    pub fn current_pin(&self) -> String {
        self.inner.lock().unwrap().current_pin.clone()
    }

    pub fn set_pin_required(&self, required: bool) -> PairingSnapshot {
        let mut inner = self.inner.lock().unwrap();
        if inner.persisted.pin_required != required {
            inner.persisted.pin_required = required;
            inner.save_locked();
        }
        inner.snapshot_locked()
    }

    pub fn regenerate_pin(&self) -> PairingSnapshot {
        let mut inner = self.inner.lock().unwrap();
        let prev = inner.current_pin.clone();
        let mut next = generate_six_digit_pin();
        if next == prev {
            next = generate_six_digit_pin();
        }
        inner.current_pin = next;
        inner.snapshot_locked()
    }

    pub fn is_blocked(&self, ip: IpAddr, device_id: Option<&str>) -> bool {
        let inner = self.inner.lock().unwrap();
        let clean = sanitize_optional_device_id(device_id);
        inner.is_blocked_locked(ip.to_canonical(), clean.as_deref())
    }

    pub fn try_pair(
        &self,
        ip: IpAddr,
        pin: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
    ) -> PairOutcome {
        let canonical_ip = ip.to_canonical();
        let sanitized_req_id = sanitize_optional_device_id(device_id);

        let mut inner = self.inner.lock().unwrap();
        if inner.is_blocked_locked(canonical_ip, sanitized_req_id.as_deref()) {
            return PairOutcome::Blocked;
        }

        let now = Instant::now();
        inner.prune_rate_limits_locked(now);

        if let Some(ip_q) = inner.per_ip_failures.get(&canonical_ip) {
            if ip_q.len() >= PER_IP_MAX_FAILURES {
                let retry_after = retry_after_from_queue(ip_q, now);
                return PairOutcome::RateLimited {
                    retry_after_secs: retry_after,
                    scope: "ip",
                };
            }
        }
        if inner.global_failures.len() >= GLOBAL_MAX_FAILURES {
            let retry_after = retry_after_from_queue(&inner.global_failures, now);
            return PairOutcome::RateLimited {
                retry_after_secs: retry_after,
                scope: "global",
            };
        }

        let candidate_pin = pin.trim();
        let valid_pin_format =
            candidate_pin.len() == 6 && candidate_pin.bytes().all(|b| b.is_ascii_digit());
        if !valid_pin_format
            || !constant_time_eq(candidate_pin.as_bytes(), inner.current_pin.as_bytes())
        {
            inner
                .per_ip_failures
                .entry(canonical_ip)
                .or_default()
                .push_back(now);
            inner.global_failures.push_back(now);
            return PairOutcome::InvalidPin;
        }

        // Successful pair: reset this IP's failure window and issue a fresh 256-bit token.
        inner.per_ip_failures.remove(&canonical_ip);

        let final_device_id = sanitized_req_id.unwrap_or_else(|| Uuid::new_v4().to_string());
        let final_device_name = sanitize_device_name(device_name).unwrap_or_else(|| "Device".into());
        let raw_token = generate_raw_token();
        let token_hash = sha256_hex(raw_token.as_bytes());
        let now_unix = unix_now();
        let ip_str = canonical_ip.to_string();

        if let Some(existing) = inner
            .persisted
            .paired_devices
            .iter_mut()
            .find(|d| d.device_id == final_device_id)
        {
            existing.token_hash = token_hash;
            existing.device_name = final_device_name;
            existing.last_seen_unix = now_unix;
            existing.last_ip = ip_str;
        } else {
            inner.persisted.paired_devices.push(PairedDeviceRecord {
                device_id: final_device_id.clone(),
                device_name: final_device_name,
                token_hash,
                paired_at_unix: now_unix,
                last_seen_unix: now_unix,
                last_ip: ip_str,
            });
            if inner.persisted.paired_devices.len() > MAX_PAIRED_DEVICES {
                inner
                    .persisted
                    .paired_devices
                    .sort_by_key(|d| d.last_seen_unix);
                let excess = inner.persisted.paired_devices.len() - MAX_PAIRED_DEVICES;
                inner.persisted.paired_devices.drain(0..excess);
            }
        }

        inner.save_locked();
        let host_id = inner.persisted.host_id.clone();
        let snapshot = inner.snapshot_locked();
        PairOutcome::Paired {
            token: raw_token,
            host_id,
            device_id: final_device_id,
            snapshot,
        }
    }

    pub fn validate_token(
        &self,
        raw_token: &str,
        ip: IpAddr,
        header_device_id: Option<&str>,
    ) -> TokenCheck {
        let canonical_ip = ip.to_canonical();
        let header_dev = sanitize_optional_device_id(header_device_id);
        let trimmed = raw_token.trim();

        let mut inner = self.inner.lock().unwrap();
        if inner.is_blocked_locked(canonical_ip, header_dev.as_deref()) {
            return TokenCheck::Blocked;
        }
        if trimmed.is_empty() {
            return TokenCheck::InvalidOrRevoked;
        }

        let candidate_hash = sha256_hex(trimmed.as_bytes());
        let matched_idx = inner
            .persisted
            .paired_devices
            .iter()
            .position(|rec| constant_time_eq(rec.token_hash.as_bytes(), candidate_hash.as_bytes()));

        let Some(idx) = matched_idx else {
            return TokenCheck::InvalidOrRevoked;
        };

        let matched_device_id = inner.persisted.paired_devices[idx].device_id.clone();
        if inner.is_blocked_locked(canonical_ip, Some(matched_device_id.as_str())) {
            return TokenCheck::Blocked;
        }

        let now_unix = unix_now();
        let ip_str = canonical_ip.to_string();
        let rec = &mut inner.persisted.paired_devices[idx];
        let ip_changed = rec.last_ip != ip_str;
        rec.last_seen_unix = now_unix;
        rec.last_ip = ip_str;
        let device_name = rec.device_name.clone();
        if ip_changed {
            inner.save_locked();
        }

        TokenCheck::Valid {
            device_id: matched_device_id,
            device_name,
        }
    }

    /// Blocks a kicked device persistently by `device_id` and canonical IP, and revokes any paired
    /// tokens belonging to it so it cannot reconnect or re-pair until explicitly allowed on desktop.
    pub fn block_device(
        &self,
        device_id: Option<&str>,
        ip: IpAddr,
        device_label: &str,
    ) -> PairingSnapshot {
        let canonical_ip = ip.to_canonical();
        let ip_str = canonical_ip.to_string();
        let clean_dev_id = sanitize_optional_device_id(device_id);
        let clean_label = sanitize_device_name(Some(device_label)).unwrap_or_else(|| "Device".into());
        let now_unix = unix_now();

        let mut inner = self.inner.lock().unwrap();

        // Revoke any paired tokens associated with this device_id or IP.
        inner.persisted.paired_devices.retain(|rec| {
            let same_dev = clean_dev_id
                .as_deref()
                .map(|id| rec.device_id == id)
                .unwrap_or(false);
            let same_ip = rec
                .last_ip
                .parse::<IpAddr>()
                .map(|rip| rip.to_canonical() == canonical_ip)
                .unwrap_or(false);
            !(same_dev || same_ip)
        });

        // Merge with an existing block entry if present, otherwise add a new one.
        if let Some(existing) = inner.persisted.blocked_devices.iter_mut().find(|b| {
            let same_dev = clean_dev_id
                .as_deref()
                .map(|id| b.device_id.as_deref() == Some(id))
                .unwrap_or(false);
            let same_ip = b
                .last_ip
                .parse::<IpAddr>()
                .map(|bip| bip.to_canonical() == canonical_ip)
                .unwrap_or(false);
            same_dev || same_ip
        }) {
            if existing.device_id.is_none() {
                existing.device_id = clean_dev_id;
            }
            existing.last_ip = ip_str;
            existing.device_label = clean_label;
            existing.blocked_at_unix = now_unix;
        } else {
            inner.persisted.blocked_devices.push(BlockedDeviceRecord {
                id: Uuid::new_v4(),
                device_id: clean_dev_id,
                last_ip: ip_str,
                device_label: clean_label,
                blocked_at_unix: now_unix,
            });
        }

        inner.save_locked();
        inner.snapshot_locked()
    }

    pub fn allow_blocked_device(&self, block_id: Uuid) -> Option<PairingSnapshot> {
        let mut inner = self.inner.lock().unwrap();
        let before = inner.persisted.blocked_devices.len();
        inner
            .persisted
            .blocked_devices
            .retain(|b| b.id != block_id);
        if inner.persisted.blocked_devices.len() == before {
            return None;
        }
        inner.save_locked();
        Some(inner.snapshot_locked())
    }

    /// Revokes every paired device and rotates the PIN. Blocked (kicked) devices remain blocked.
    pub fn forget_all_devices(&self) -> PairingSnapshot {
        let mut inner = self.inner.lock().unwrap();
        inner.persisted.paired_devices.clear();
        let prev = inner.current_pin.clone();
        let mut next = generate_six_digit_pin();
        if next == prev {
            next = generate_six_digit_pin();
        }
        inner.current_pin = next;
        inner.save_locked();
        inner.snapshot_locked()
    }
}

impl PairingInner {
    fn is_blocked_locked(&self, canonical_ip: IpAddr, device_id: Option<&str>) -> bool {
        self.persisted.blocked_devices.iter().any(|b| {
            let same_dev = device_id
                .map(|id| b.device_id.as_deref() == Some(id))
                .unwrap_or(false);
            let same_ip = b
                .last_ip
                .parse::<IpAddr>()
                .map(|bip| bip.to_canonical() == canonical_ip)
                .unwrap_or(false);
            same_dev || same_ip
        })
    }

    fn prune_rate_limits_locked(&mut self, now: Instant) {
        while let Some(&front) = self.global_failures.front() {
            if now.duration_since(front) >= RATE_LIMIT_WINDOW {
                self.global_failures.pop_front();
            } else {
                break;
            }
        }
        self.per_ip_failures.retain(|_, q| {
            while let Some(&front) = q.front() {
                if now.duration_since(front) >= RATE_LIMIT_WINDOW {
                    q.pop_front();
                } else {
                    break;
                }
            }
            !q.is_empty()
        });
    }

    fn snapshot_locked(&self) -> PairingSnapshot {
        let mut paired_devices: Vec<PairedDeviceSummary> = self
            .persisted
            .paired_devices
            .iter()
            .map(|r| PairedDeviceSummary {
                device_id: r.device_id.clone(),
                device_name: r.device_name.clone(),
                last_ip: r.last_ip.clone(),
                paired_at_unix: r.paired_at_unix,
                last_seen_unix: r.last_seen_unix,
            })
            .collect();
        paired_devices.sort_by_key(|a| std::cmp::Reverse(a.last_seen_unix));

        let mut blocked_devices = self.persisted.blocked_devices.clone();
        blocked_devices.sort_by_key(|a| std::cmp::Reverse(a.blocked_at_unix));

        PairingSnapshot {
            host_id: self.persisted.host_id.clone(),
            pin_required: self.persisted.pin_required,
            current_pin: self.current_pin.clone(),
            paired_count: paired_devices.len(),
            paired_devices,
            blocked_devices,
            access_control_only_notice: ACCESS_CONTROL_ONLY_NOTICE,
        }
    }

    fn save_locked(&self) {
        let Some(ref path) = self.storage_path else {
            return;
        };
        if let Err(err) = atomic_write_json(path, &self.persisted) {
            warn!(
                "Failed to persist pairing state to {}: {err}",
                path.display()
            );
        }
    }
}

fn atomic_write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let payload = serde_json::to_string_pretty(value)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension(format!("tmp.{}", Uuid::new_v4()));
    std::fs::write(&tmp, payload)?;
    match std::fs::rename(&tmp, path) {
        Ok(()) => Ok(()),
        Err(_) => {
            let _ = std::fs::remove_file(path);
            let res = std::fs::rename(&tmp, path);
            if res.is_err() {
                let _ = std::fs::remove_file(&tmp);
            }
            res
        }
    }
}

fn retry_after_from_queue(q: &VecDeque<Instant>, now: Instant) -> u64 {
    q.front()
        .map(|&oldest| {
            RATE_LIMIT_WINDOW
                .saturating_sub(now.duration_since(oldest))
                .as_secs()
                .max(1)
        })
        .unwrap_or(1)
}

pub fn sanitize_optional_device_id(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() || trimmed.len() > 64 {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        Some(trimmed.to_string())
    } else {
        None
    }
}

fn sanitize_device_name(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    if trimmed.is_empty() {
        return None;
    }
    let clean: String = trimmed
        .chars()
        .filter(|c| !c.is_control())
        .take(48)
        .collect();
    if clean.is_empty() {
        None
    } else {
        Some(clean)
    }
}

fn generate_six_digit_pin() -> String {
    const LIMIT: u64 = u64::MAX - (u64::MAX % 1_000_000);
    loop {
        let raw = Uuid::new_v4().as_u128() as u64;
        if raw < LIMIT {
            return format!("{:06}", raw % 1_000_000);
        }
    }
}

fn generate_raw_token() -> String {
    let mut seed = [0u8; 64];
    seed[0..16].copy_from_slice(Uuid::new_v4().as_bytes());
    seed[16..32].copy_from_slice(Uuid::new_v4().as_bytes());
    seed[32..48].copy_from_slice(Uuid::new_v4().as_bytes());
    seed[48..64].copy_from_slice(Uuid::new_v4().as_bytes());
    sha256_hex(&seed)
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Pure-Rust RFC 6234 SHA-256 returning a 64-character lowercase hexadecimal digest.
pub fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

pub fn extract_header_token(headers: &HeaderMap) -> Option<String> {
    if let Some(tok) = headers
        .get("x-listener-token")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(tok.to_string());
    }
    if let Some(auth) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
    {
        if let Some(rest) = auth.strip_prefix("Bearer ").or_else(|| auth.strip_prefix("bearer ")) {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

pub fn extract_session_cookie(headers: &HeaderMap) -> Option<String> {
    for val in headers.get_all(header::COOKIE) {
        let Ok(raw) = val.to_str() else {
            continue;
        };
        for pair in raw.split(';') {
            let trimmed = pair.trim();
            if let Some(v) = trimmed.strip_prefix(&format!("{SESSION_COOKIE_NAME}=")) {
                let token = v.trim();
                if !token.is_empty() {
                    return Some(token.to_string());
                }
            }
        }
    }
    None
}

pub fn extract_device_id_header(headers: &HeaderMap) -> Option<String> {
    let raw = headers.get("x-device-id").and_then(|v| v.to_str().ok());
    sanitize_optional_device_id(raw)
}

/// Detects legacy pre-0.4.0 native mobile clients (`LanAudioCast-Android/0.x` or `LanAudioCast-iOS/0.x`
/// with minor < 4) so `/ws/audio` can deliver an explicit "please update" message before closing.
pub fn is_legacy_mobile_user_agent(ua: Option<&str>) -> bool {
    let Some(ua) = ua else {
        return false;
    };
    for prefix in ["LanAudioCast-Android/", "LanAudioCast-iOS/"] {
        if let Some(idx) = ua.find(prefix) {
            let rest = &ua[idx + prefix.len()..];
            let ver = rest
                .split(|c: char| c.is_whitespace() || c == '(' || c == ';')
                .next()
                .unwrap_or("");
            let mut parts = ver.split('.');
            let major = parts.next().and_then(|s| s.parse::<u32>().ok());
            let minor = parts.next().and_then(|s| s.parse::<u32>().ok());
            if let (Some(0), Some(m)) = (major, minor) {
                return m < 4;
            }
        }
    }
    false
}

fn normalize_authority(authority: &str, default_port: u16) -> Option<String> {
    let trimmed = authority.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('?')
        || trimmed.contains('#')
        || trimmed.contains('@')
        || trimmed.chars().any(|c| c.is_whitespace())
    {
        return None;
    }

    if let Some(rest) = trimmed.strip_prefix('[') {
        let close = rest.find(']')?;
        let host = &rest[..close];
        let after = &rest[close + 1..];
        let port = if after.is_empty() {
            default_port
        } else {
            let p_str = after.strip_prefix(':')?;
            p_str.parse::<u16>().ok()?
        };
        return Some(format!("[{}]:{}", host.to_ascii_lowercase(), port));
    }

    if let Some((host, p_str)) = trimmed.rsplit_once(':') {
        if host.is_empty() || host.contains(':') {
            return None;
        }
        let port = p_str.parse::<u16>().ok()?;
        Some(format!("{}:{}", host.to_ascii_lowercase(), port))
    } else {
        Some(format!("{}:{}", trimmed.to_ascii_lowercase(), default_port))
    }
}

pub fn origin_matches_host(origin: &str, host: &str) -> bool {
    let origin_trimmed = origin.trim().trim_end_matches('/');
    let (default_port, authority) = if let Some(rest) = origin_trimmed.strip_prefix("http://") {
        (80u16, rest)
    } else if let Some(rest) = origin_trimmed.strip_prefix("https://") {
        (443u16, rest)
    } else {
        return false;
    };

    let Some(norm_origin) = normalize_authority(authority, default_port) else {
        return false;
    };
    let Some(norm_host) = normalize_authority(host, default_port) else {
        return false;
    };
    norm_origin == norm_host
}

pub fn referer_matches_host(referer: &str, host: &str) -> bool {
    let trimmed = referer.trim();
    let (scheme, rest) = if let Some(r) = trimmed.strip_prefix("http://") {
        ("http://", r)
    } else if let Some(r) = trimmed.strip_prefix("https://") {
        ("https://", r)
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let origin = format!("{scheme}{authority}");
    origin_matches_host(&origin, host)
}

/// Enforces strict Origin validation for cookie-authenticated WebSocket upgrades (`/ws/audio`).
/// Browsers always send `Origin` on WebSocket upgrades; missing or mismatched Origin is rejected.
pub fn verify_cookie_ws_origin(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if !origin_matches_host(origin, host) {
        return false;
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if !sfs.eq_ignore_ascii_case("same-origin") {
            return false;
        }
    }
    true
}

/// Enforces Origin / Fetch-Metadata / Referer validation for cookie-authenticated HTTP media requests (`/stream.mp3`).
pub fn verify_cookie_http_origin(headers: &HeaderMap) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let mut verified_signal = false;

    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if !origin_matches_host(origin, host) {
            return false;
        }
        verified_signal = true;
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if !sfs.eq_ignore_ascii_case("same-origin") {
            return false;
        }
        verified_signal = true;
    }
    if let Some(referer) = headers.get(header::REFERER).and_then(|v| v.to_str().ok()) {
        if !referer_matches_host(referer, host) {
            return false;
        }
        verified_signal = true;
    }

    verified_signal
}

/// Rejects cross-origin browser `POST /api/pair` calls while allowing native mobile apps (no Origin).
pub fn verify_pair_request_origin(headers: &HeaderMap) -> bool {
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
            return false;
        };
        if !origin_matches_host(origin, host) {
            return false;
        }
    }
    if let Some(sfs) = headers.get("sec-fetch-site").and_then(|v| v.to_str().ok()) {
        if !sfs.eq_ignore_ascii_case("same-origin") {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            sha256_hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
    }

    #[test]
    fn default_pin_required_is_true_and_per_ip_plus_global_rate_limits_work() {
        let mgr = PairingManager::new_in_memory();
        assert!(mgr.pin_required());
        assert_eq!(mgr.current_pin().len(), 6);

        let pin = mgr.current_pin();
        let wrong_pin = if pin == "000000" { "999999" } else { "000000" };
        let ip1 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 10));
        for _ in 0..PER_IP_MAX_FAILURES {
            assert!(matches!(
                mgr.try_pair(ip1, wrong_pin, Some("dev-1"), Some("Phone")),
                PairOutcome::InvalidPin
            ));
        }
        // 6th attempt from same IP hits per-IP limit even with the correct PIN.
        assert!(matches!(
            mgr.try_pair(ip1, &pin, Some("dev-1"), Some("Phone")),
            PairOutcome::RateLimited { scope: "ip", .. }
        ));

        // Exhaust global limit (20 total failures) across distinct IPs: ip1 already used 5.
        for octet in 11..14 {
            let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, octet));
            for _ in 0..PER_IP_MAX_FAILURES {
                assert!(matches!(
                    mgr.try_pair(ip, wrong_pin, None, None),
                    PairOutcome::InvalidPin
                ));
            }
        }
        // 21st attempt from a brand-new IP must be rejected by global limit!
        let fresh_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 200));
        assert!(matches!(
            mgr.try_pair(fresh_ip, &pin, Some("dev-fresh"), Some("Fresh Phone")),
            PairOutcome::RateLimited {
                scope: "global",
                ..
            }
        ));
    }

    #[test]
    fn pairing_persists_across_restart_and_ip_changes_and_forgets_cleanly() {
        let tmp_path = std::env::temp_dir().join(format!(
            "lac_pairing_test_{}.json",
            Uuid::new_v4()
        ));

        let mgr1 = PairingManager::load_from_path(tmp_path.clone());
        let host_id = mgr1.host_id();
        let pin = mgr1.current_pin();
        let ip_a = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 41));
        let token = match mgr1.try_pair(ip_a, &pin, Some("pixel-8-uuid"), Some("Pixel 8")) {
            PairOutcome::Paired { token, .. } => token,
            other => panic!("expected Paired, got {other:?}"),
        };

        // Ensure raw plaintext token is NEVER written to disk.
        let disk_raw = std::fs::read_to_string(&tmp_path).expect("state persisted");
        assert!(
            !disk_raw.contains(&token),
            "plaintext token must never be persisted to disk"
        );
        assert!(disk_raw.contains(&sha256_hex(token.as_bytes())));

        // Reload from disk (simulating desktop app restart) and validate from a new phone DHCP IP.
        let mgr2 = PairingManager::load_from_path(tmp_path.clone());
        assert_eq!(mgr2.host_id(), host_id);
        let ip_b = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 99));
        assert_eq!(
            mgr2.validate_token(&token, ip_b, Some("pixel-8-uuid")),
            TokenCheck::Valid {
                device_id: "pixel-8-uuid".into(),
                device_name: "Pixel 8".into(),
            }
        );

        // Block another device, then call forget_all_devices: paired token is revoked, blocked stays blocked.
        let bad_ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 77));
        let snap_blocked = mgr2.block_device(Some("bad-dev"), bad_ip, "Intruder");
        assert_eq!(snap_blocked.blocked_devices.len(), 1);

        let snap_forgot = mgr2.forget_all_devices();
        assert_eq!(snap_forgot.paired_count, 0);
        assert_eq!(snap_forgot.blocked_devices.len(), 1);
        assert_eq!(
            mgr2.validate_token(&token, ip_b, Some("pixel-8-uuid")),
            TokenCheck::InvalidOrRevoked
        );
        assert!(mgr2.is_blocked(bad_ip, Some("bad-dev")));

        let _ = std::fs::remove_file(&tmp_path);
    }

    #[test]
    fn blocked_device_cannot_repair_even_after_ip_change_until_allowed() {
        let mgr = PairingManager::new_in_memory();
        let ip1 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 51));
        let ip2 = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 52));
        let pin = mgr.current_pin();

        let token = match mgr.try_pair(ip1, &pin, Some("phone-abc"), Some("Phone A")) {
            PairOutcome::Paired { token, .. } => token,
            other => panic!("expected Paired, got {other:?}"),
        };

        let snap = mgr.block_device(Some("phone-abc"), ip1, "Phone A");
        let block_id = snap.blocked_devices[0].id;

        // Old token rejected, re-pairing from same IP (new device_id) blocked, re-pairing from new IP (same device_id) blocked.
        assert_eq!(
            mgr.validate_token(&token, ip1, Some("phone-abc")),
            TokenCheck::Blocked
        );
        assert!(matches!(
            mgr.try_pair(ip1, &pin, Some("new-id"), Some("Phone A")),
            PairOutcome::Blocked
        ));
        assert!(matches!(
            mgr.try_pair(ip2, &pin, Some("phone-abc"), Some("Phone A")),
            PairOutcome::Blocked
        ));

        // Allow on desktop -> now device can re-pair with PIN (old token stays revoked!).
        assert!(mgr.allow_blocked_device(block_id).is_some());
        assert_eq!(
            mgr.validate_token(&token, ip1, Some("phone-abc")),
            TokenCheck::InvalidOrRevoked
        );
        assert!(matches!(
            mgr.try_pair(ip2, &pin, Some("phone-abc"), Some("Phone A")),
            PairOutcome::Paired { .. }
        ));
    }

    #[test]
    fn detects_legacy_mobile_user_agents_and_validates_origins() {
        assert!(is_legacy_mobile_user_agent(Some(
            "LanAudioCast-Android/0.3.0 (Pixel 8; Android 15)"
        )));
        assert!(is_legacy_mobile_user_agent(Some(
            "LanAudioCast-iOS/0.2.0 (iPhone; iOS 17.5)"
        )));
        assert!(!is_legacy_mobile_user_agent(Some(
            "LanAudioCast-Android/0.4.0 (Pixel 8; Android 15)"
        )));
        assert!(!is_legacy_mobile_user_agent(Some(
            "Mozilla/5.0 (Linux; Android 15) Chrome/130.0"
        )));

        assert!(origin_matches_host("http://192.168.1.5:8080", "192.168.1.5:8080"));
        assert!(origin_matches_host("http://192.168.1.5", "192.168.1.5:80"));
        assert!(!origin_matches_host("http://evil.example", "192.168.1.5:8080"));
        assert!(!origin_matches_host("http://192.168.1.5:9090", "192.168.1.5:8080"));
        assert!(referer_matches_host(
            "http://192.168.1.5:8080/?foo=1",
            "192.168.1.5:8080"
        ));
        assert!(!referer_matches_host(
            "http://evil.example/page",
            "192.168.1.5:8080"
        ));
    }
}
