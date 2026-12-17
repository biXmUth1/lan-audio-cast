use local_ip_address::list_afinet_netifas;
use qrcode::{render::svg, QrCode};
use serde::Serialize;
use std::net::IpAddr;

#[derive(Debug, Clone, Serialize)]
pub struct NetworkInterfaceInfo {
    pub name: String,
    pub ip: String,
    pub recommended: bool,
}

/// Lists non-loopback IPv4 addresses sorted so the primary Wi-Fi/Ethernet router IP comes first.
pub fn list_lan_interfaces() -> Vec<NetworkInterfaceInfo> {
    let mut entries: Vec<(i32, NetworkInterfaceInfo)> = Vec::new();

    if let Ok(ifas) = list_afinet_netifas() {
        for (name, ip) in ifas {
            if let IpAddr::V4(v4) = ip {
                if v4.is_loopback() || v4.is_link_local() || v4.is_unspecified() {
                    continue;
                }
                let score = score_interface(&name, v4.octets());
                entries.push((
                    score,
                    NetworkInterfaceInfo {
                        name,
                        ip: v4.to_string(),
                        recommended: false,
                    },
                ));
            }
        }
    }

    // Deduplicate by IP while keeping the highest score
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.ip.cmp(&b.1.ip)));
    let mut seen = std::collections::HashSet::new();
    let mut result: Vec<NetworkInterfaceInfo> = entries
        .into_iter()
        .filter(|(_, info)| seen.insert(info.ip.clone()))
        .map(|(_, info)| info)
        .collect();

    if let Some(first) = result.first_mut() {
        first.recommended = true;
    }

    if result.is_empty() {
        result.push(NetworkInterfaceInfo {
            name: "Localhost".to_string(),
            ip: "127.0.0.1".to_string(),
            recommended: true,
        });
    }

    result
}

pub fn primary_lan_ip() -> String {
    list_lan_interfaces()
        .into_iter()
        .next()
        .map(|i| i.ip)
        .unwrap_or_else(|| "127.0.0.1".to_string())
}

fn score_interface(name: &str, octets: [u8; 4]) -> i32 {
    let lower = name.to_ascii_lowercase();
    let mut score = 0;

    // Prefer RFC1918 home/office router subnets
    if octets[0] == 192 && octets[1] == 168 {
        score += 100;
    } else if octets[0] == 10 {
        score += 80;
    } else if octets[0] == 172 && (16..=31).contains(&octets[1]) {
        score += 70;
    }

    // Boost typical Wi-Fi / Ethernet names on Windows
    if lower.contains("wi-fi") || lower.contains("wifi") || lower.contains("wlan") {
        score += 40;
    } else if lower.contains("ethernet") {
        score += 30;
    }

    // Penalize virtual/tunnel adapters that mobile phones on the router cannot reach
    const VIRTUAL_HINTS: &[&str] = &[
        "vethernet",
        "wsl",
        "hyper-v",
        "docker",
        "vmware",
        "virtualbox",
        "vbox",
        "tailscale",
        "zerotier",
        "wireguard",
        "nordlynx",
        "vpn",
        "bluetooth",
        "pseudo",
    ];
    if VIRTUAL_HINTS.iter().any(|h| lower.contains(h)) {
        score -= 120;
    }

    score
}

/// Generates a clean, self-contained SVG QR code string with zero external dependencies.
pub fn generate_qr_svg(data: &str) -> String {
    match QrCode::new(data.as_bytes()) {
        Ok(code) => code
            .render::<svg::Color>()
            .min_dimensions(220, 220)
            .quiet_zone(true)
            .dark_color(svg::Color("#0f172a"))
            .light_color(svg::Color("#ffffff"))
            .build(),
        Err(_) => String::new(),
    }
}
