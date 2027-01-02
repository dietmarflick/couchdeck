use clap::Parser;
use protocol::DisplayCalibration;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Parser)]
#[command(
    name = "couchdeck",
    version,
    about = "CouchDeck — self-hosted local multiplayer minigame platform for Raspberry Pi + TV"
)]
pub struct ServerConfig {
    /// Network interface IP to bind HTTP/WebSocket server on.
    #[arg(long, env = "COUCHDECK_BIND", default_value = "0.0.0.0")]
    pub bind: IpAddr,

    /// TCP port for HTTP controller assets and WebSocket connections.
    #[arg(long, env = "COUCHDECK_PORT", default_value_t = 8811)]
    pub port: u16,

    /// Override the LAN IP address embedded into TV QR codes (auto-detected if omitted).
    #[arg(long, env = "COUCHDECK_HOST_IP")]
    pub host_ip: Option<String>,

    /// Force headless framebuffer backend instead of opening DRM/KMS.
    #[arg(long, env = "COUCHDECK_HEADLESS", default_value_t = false)]
    pub headless: bool,

    /// Explicit Linux DRM device path (e.g. /dev/dri/card0).
    #[arg(long, env = "COUCHDECK_DRM_DEVICE")]
    pub drm_device: Option<String>,

    /// Disable ALSA audio output and use silent null sink.
    #[arg(long, env = "COUCHDECK_NO_AUDIO", default_value_t = false)]
    pub no_audio: bool,

    /// Start in 0% CPU standby mode (game engine, audio & HDMI output off until started via Admin web UI).
    #[arg(long, env = "COUCHDECK_STANDBY", default_value_t = false)]
    pub standby: bool,

    /// Master password for the browser Admin control portal (hashed in memory; prefer COUCHDECK_ADMIN_PASSWORD_HASH on disk).
    #[arg(long, env = "COUCHDECK_ADMIN_PASSWORD")]
    pub admin_password: Option<String>,

    /// Salted SHA-256 master password hash (`sha256:<salt>:<hex>`) for the browser Admin control portal.
    #[arg(long, env = "COUCHDECK_ADMIN_PASSWORD_HASH")]
    pub admin_password_hash: Option<String>,

    /// Directory for persistent runtime state such as TV screen calibration (defaults to STATE_DIRECTORY or ~/.config/couchdeck).
    #[arg(long, env = "COUCHDECK_STATE_DIR")]
    pub state_dir: Option<PathBuf>,
}

impl ServerConfig {
    pub fn resolve_state_dir(&self) -> PathBuf {
        if let Some(dir) = &self.state_dir {
            return dir.clone();
        }
        if let Ok(sd) = std::env::var("STATE_DIRECTORY") {
            if let Some(first) = sd.split(':').map(str::trim).find(|s| !s.is_empty()) {
                return PathBuf::from(first);
            }
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("couchdeck");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join(".config").join("couchdeck");
            }
        }
        PathBuf::from(".couchdeck")
    }
}

pub fn load_display_calibration(state_dir: &Path) -> DisplayCalibration {
    let path = state_dir.join("display_calibration.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return DisplayCalibration::default();
    };
    match serde_json::from_str::<DisplayCalibration>(&text) {
        Ok(cal) => cal.clamped(),
        Err(err) => {
            tracing::warn!("Failed to parse {}: {}", path.display(), err);
            DisplayCalibration::default()
        }
    }
}

pub fn save_display_calibration(state_dir: &Path, cal: DisplayCalibration) -> Result<(), String> {
    std::fs::create_dir_all(state_dir)
        .map_err(|e| format!("failed to create state dir {}: {}", state_dir.display(), e))?;
    let path = state_dir.join("display_calibration.json");
    let tmp = state_dir.join("display_calibration.json.tmp");
    let json = serde_json::to_string_pretty(&cal.clamped())
        .map_err(|e| format!("failed to serialize calibration: {}", e))?;
    std::fs::write(&tmp, json).map_err(|e| format!("failed to write {}: {}", tmp.display(), e))?;
    std::fs::rename(&tmp, &path)
        .map_err(|e| format!("failed to persist {}: {}", path.display(), e))?;
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedHost {
    pub ip: String,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct InterfaceCandidate {
    name: String,
    ip: Ipv4Addr,
    has_gateway: bool,
}

impl ServerConfig {
    pub fn advertise_host(&self) -> String {
        self.advertise_host_with_source().ip
    }

    pub fn advertise_host_with_source(&self) -> DetectedHost {
        if let Some(ip) = &self.host_ip {
            return DetectedHost {
                ip: ip.clone(),
                source: "--host-ip override".to_string(),
            };
        }

        if let Some(detected) = detect_lan_ipv4_with_source() {
            return detected;
        }

        DetectedHost {
            ip: "127.0.0.1".to_string(),
            source: "loopback fallback (no active LAN interface found)".to_string(),
        }
    }
}

/// Detects the best reachable LAN IPv4 address for TV QR codes:
/// - Inside WSL / WSL2: queries Windows `ipconfig.exe` (language-agnostic) to find
///   the host's physical Wi-Fi/Ethernet LAN IPv4, falling back to Linux interfaces.
/// - On native Linux (e.g. Raspberry Pi): enumerates active IPv4 interfaces via
///   `getifaddrs` + default-route UDP probe, preferring physical `wlan*`/`eth*`/`en*`
///   interfaces over Docker/VPN bridges and working even on offline LANs.
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    detect_lan_ipv4_with_source().and_then(|d| d.ip.parse::<Ipv4Addr>().ok())
}

pub fn detect_lan_ipv4_with_source() -> Option<DetectedHost> {
    let default_route_ip = udp_default_route_ipv4();

    if is_wsl() {
        if let Some((ip, adapter)) = detect_wsl_windows_ipv4() {
            return Some(DetectedHost {
                ip: ip.to_string(),
                source: format!("WSL Windows adapter ({})", adapter),
            });
        }
    }

    #[cfg(target_os = "linux")]
    {
        let candidates = linux_ipv4_interfaces();
        if let Some(best) = select_best_linux_interface(&candidates, default_route_ip) {
            return Some(DetectedHost {
                ip: best.ip.to_string(),
                source: format!("Linux interface {}", best.name),
            });
        }
    }

    default_route_ip.map(|ip| DetectedHost {
        ip: ip.to_string(),
        source: "default route".to_string(),
    })
}

/// Detects whether CouchDeck is running inside Windows Subsystem for Linux (WSL1/WSL2).
pub fn is_wsl() -> bool {
    let env_hint =
        std::env::var_os("WSL_DISTRO_NAME").is_some() || std::env::var_os("WSL_INTEROP").is_some();
    let proc_version = std::fs::read_to_string("/proc/version").unwrap_or_default();
    is_wsl_from_signals(env_hint, &proc_version)
}

fn is_wsl_from_signals(env_hint: bool, proc_version: &str) -> bool {
    if env_hint {
        return true;
    }
    let lower = proc_version.to_ascii_lowercase();
    lower.contains("microsoft") || lower.contains("wsl")
}

/// Probes the kernel routing table for the default outbound IPv4 without sending packets.
fn udp_default_route_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_link_local() => Some(ip),
        _ => None,
    }
}

/// Invokes Windows `ipconfig.exe` via WSL interop to discover the Windows host LAN IP.
fn detect_wsl_windows_ipv4() -> Option<(Ipv4Addr, String)> {
    for bin in ["ipconfig.exe", "/mnt/c/Windows/System32/ipconfig.exe"] {
        if let Ok(output) = Command::new(bin).output() {
            if output.status.success() {
                let text = String::from_utf8_lossy(&output.stdout);
                if let Some(best) = parse_windows_ipconfig(&text) {
                    return Some(best);
                }
            }
        }
    }
    None
}

/// Language-agnostic parser for Windows `ipconfig.exe` output (English, German, French, etc.).
fn parse_windows_ipconfig(output: &str) -> Option<(Ipv4Addr, String)> {
    let mut adapters: Vec<InterfaceCandidate> = Vec::new();
    let mut current_name: Option<String> = None;
    let mut current_ip: Option<Ipv4Addr> = None;
    let mut current_has_gateway = false;

    let flush = |adapters: &mut Vec<InterfaceCandidate>,
                 name: &mut Option<String>,
                 ip: &mut Option<Ipv4Addr>,
                 has_gw: &mut bool| {
        if let (Some(n), Some(addr)) = (name.take(), ip.take()) {
            adapters.push(InterfaceCandidate {
                name: n,
                ip: addr,
                has_gateway: *has_gw,
            });
        }
        *has_gw = false;
    };

    for raw_line in output.lines() {
        let line = raw_line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }

        // Adapter section headers start at column 0 and end with ':'
        if !line.starts_with(' ') && !line.starts_with('\t') && line.trim_end().ends_with(':') {
            flush(
                &mut adapters,
                &mut current_name,
                &mut current_ip,
                &mut current_has_gateway,
            );
            current_name = Some(line.trim().trim_end_matches(':').to_string());
            continue;
        }

        if current_name.is_none() {
            continue;
        }

        let Some((lhs, rhs)) = line.split_once(':') else {
            continue;
        };
        let lhs_lower = lhs.to_ascii_lowercase();

        // Extract first valid IPv4 token on the right-hand side (stripping "(Preferred)" etc.)
        let rhs_ip = extract_ipv4(rhs);

        if lhs_lower.contains("ipv4") {
            if let Some(ip) = rhs_ip {
                if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                    current_ip = Some(ip);
                }
            }
        } else if let Some(ip) = rhs_ip {
            // Any non-IPv4, non-subnet-mask (255.x.x.x) IPv4 line in an adapter block is
            // the default gateway (works across English "Default Gateway", German "Standardgateway", etc.)
            if !is_subnet_mask(ip) && !ip.is_unspecified() && !ip.is_loopback() {
                current_has_gateway = true;
            }
        }
    }
    flush(
        &mut adapters,
        &mut current_name,
        &mut current_ip,
        &mut current_has_gateway,
    );

    adapters
        .into_iter()
        .filter(|c| !is_excluded_windows_adapter(&c.name))
        .max_by_key(score_windows_candidate)
        .map(|c| (c.ip, c.name))
}

fn extract_ipv4(s: &str) -> Option<Ipv4Addr> {
    for token in s.split(|c: char| !c.is_ascii_digit() && c != '.') {
        if token.is_empty() {
            continue;
        }
        if let Ok(ip) = token.parse::<Ipv4Addr>() {
            return Some(ip);
        }
    }
    None
}

fn is_subnet_mask(ip: Ipv4Addr) -> bool {
    let bits = u32::from(ip);
    // Valid contiguous netmask has leading 1s followed by trailing 0s (e.g. 255.255.255.0)
    bits != 0 && ip.octets()[0] == 255 && (!bits).wrapping_add(1).is_power_of_two()
}

fn is_excluded_windows_adapter(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    const BLOCKED: &[&str] = &[
        "vethernet",
        "wsl",
        "hyper-v",
        "docker",
        "vmware",
        "virtualbox",
        "vbox",
        "tailscale",
        "wireguard",
        "zerotier",
        "vpn",
        "bluetooth",
        "loopback",
        "teredo",
        "isatap",
        "pseudo",
        "npcap",
    ];
    BLOCKED.iter().any(|kw| lower.contains(kw))
}

fn score_windows_candidate(c: &InterfaceCandidate) -> i32 {
    let mut score = 0;
    if c.has_gateway {
        score += 100;
    }
    let lower = c.name.to_ascii_lowercase();
    if lower.contains("wi-fi")
        || lower.contains("wifi")
        || lower.contains("wlan")
        || lower.contains("wireless")
        || lower.contains("drahtlos")
    {
        score += 35;
    } else if lower.contains("ethernet") {
        score += 30;
    }
    score += score_ipv4_range(c.ip);
    score
}

#[cfg(target_os = "linux")]
fn linux_ipv4_interfaces() -> Vec<InterfaceCandidate> {
    use std::ffi::CStr;

    let mut out = Vec::new();
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` initializes `ifap` on success (return code 0) and is freed below.
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return out;
    }

    let mut cur = ifap;
    while !cur.is_null() {
        // SAFETY: `cur` walks the valid linked list returned by `getifaddrs`.
        let ifa = unsafe { &*cur };
        let flags = ifa.ifa_flags as i32;
        let is_up = (flags & libc::IFF_UP) != 0 && (flags & libc::IFF_RUNNING) != 0;
        let is_loopback = (flags & libc::IFF_LOOPBACK) != 0;

        if is_up && !is_loopback && !ifa.ifa_addr.is_null() && !ifa.ifa_name.is_null() {
            // SAFETY: `ifa_addr` is non-null; check family before casting to `sockaddr_in`.
            let family = unsafe { (*ifa.ifa_addr).sa_family as i32 };
            if family == libc::AF_INET {
                let sin = unsafe { &*(ifa.ifa_addr as *const libc::sockaddr_in) };
                let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                if !ip.is_loopback() && !ip.is_link_local() && !ip.is_unspecified() {
                    let name = unsafe { CStr::from_ptr(ifa.ifa_name) }
                        .to_string_lossy()
                        .into_owned();
                    out.push(InterfaceCandidate {
                        name,
                        ip,
                        has_gateway: false,
                    });
                }
            }
        }
        cur = ifa.ifa_next;
    }

    // SAFETY: `ifap` was allocated by `getifaddrs`.
    unsafe { libc::freeifaddrs(ifap) };
    out
}

fn select_best_linux_interface(
    candidates: &[InterfaceCandidate],
    default_route_ip: Option<Ipv4Addr>,
) -> Option<&InterfaceCandidate> {
    candidates.iter().max_by_key(|c| {
        let mut score = score_ipv4_range(c.ip);
        if Some(c.ip) == default_route_ip {
            score += 60;
        }
        score += score_linux_interface_name(&c.name);
        score
    })
}

fn score_linux_interface_name(name: &str) -> i32 {
    let lower = name.to_ascii_lowercase();
    const VIRTUAL_PREFIXES: &[&str] = &[
        "docker",
        "br-",
        "veth",
        "virbr",
        "cni",
        "flannel",
        "podman",
        "tailscale",
        "wg",
        "tun",
        "tap",
        "zt",
        "vbox",
        "vmnet",
    ];
    if VIRTUAL_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return -80;
    }
    const PHYSICAL_PREFIXES: &[&str] = &["wlan", "wlp", "wlx", "eth", "enp", "end", "eno", "enx"];
    if PHYSICAL_PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return 45;
    }
    0
}

fn score_ipv4_range(ip: Ipv4Addr) -> i32 {
    let [a, b, _, _] = ip.octets();
    // CGNAT (100.64.0.0/10, commonly Tailscale / ISP carrier NAT)
    if a == 100 && (64..=127).contains(&b) {
        return -50;
    }
    if a == 192 && b == 168 {
        return 25;
    }
    if a == 10 {
        return 20;
    }
    if a == 172 && (16..=31).contains(&b) {
        return 12;
    }
    5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_english_windows_ipconfig_and_skips_wsl_vethernet() {
        let sample = "\r\nWindows IP Configuration\r\n\r\n\
Ethernet adapter vEthernet (WSL (Hyper-V firewall)):\r\n\
   Connection-specific DNS Suffix  . :\r\n\
   IPv4 Address. . . . . . . . . . . : 172.24.112.1\r\n\
   Subnet Mask . . . . . . . . . . . : 255.255.240.0\r\n\
   Default Gateway . . . . . . . . . :\r\n\r\n\
Wireless LAN adapter Wi-Fi:\r\n\
   Connection-specific DNS Suffix  . : fritz.box\r\n\
   IPv4 Address. . . . . . . . . . . : 192.168.178.42(Preferred)\r\n\
   Subnet Mask . . . . . . . . . . . : 255.255.255.0\r\n\
   Default Gateway . . . . . . . . . : 192.168.178.1\r\n";

        let (ip, name) = parse_windows_ipconfig(sample).expect("should detect Wi-Fi IP");
        assert_eq!(ip, Ipv4Addr::new(192, 168, 178, 42));
        assert!(name.contains("Wi-Fi"));
    }

    #[test]
    fn parses_german_windows_ipconfig_and_prefers_wlan_with_gateway() {
        let sample = "\r\nWindows-IP-Konfiguration\r\n\r\n\
Ethernet-Adapter vEthernet (WSL):\r\n\
   Verbindungsspezifisches DNS-Suffix: \r\n\
   IPv4-Adresse  . . . . . . . . . . : 172.28.64.1\r\n\
   Subnetzmaske  . . . . . . . . . . : 255.255.240.0\r\n\
   Standardgateway . . . . . . . . . : \r\n\r\n\
Drahtlos-LAN-Adapter WLAN:\r\n\
   Verbindungsspezifisches DNS-Suffix: fritz.box\r\n\
   IPv4-Adresse  . . . . . . . . . . : 192.168.178.55\r\n\
   Subnetzmaske  . . . . . . . . . . : 255.255.255.0\r\n\
   Standardgateway . . . . . . . . . : 192.168.178.1\r\n";

        let (ip, name) = parse_windows_ipconfig(sample).expect("should detect German WLAN IP");
        assert_eq!(ip, Ipv4Addr::new(192, 168, 178, 55));
        assert!(name.contains("WLAN"));
    }

    #[test]
    fn linux_selector_prefers_raspi_wlan_over_docker_and_tailscale_even_offline() {
        let candidates = vec![
            InterfaceCandidate {
                name: "docker0".into(),
                ip: Ipv4Addr::new(172, 17, 0, 1),
                has_gateway: false,
            },
            InterfaceCandidate {
                name: "tailscale0".into(),
                ip: Ipv4Addr::new(100, 101, 22, 5),
                has_gateway: false,
            },
            InterfaceCandidate {
                name: "wlan0".into(),
                ip: Ipv4Addr::new(192, 168, 1, 88),
                has_gateway: false,
            },
        ];

        let chosen = select_best_linux_interface(&candidates, None).unwrap();
        assert_eq!(chosen.name, "wlan0");
        assert_eq!(chosen.ip, Ipv4Addr::new(192, 168, 1, 88));
    }

    #[test]
    fn wsl_signal_detection_works() {
        assert!(is_wsl_from_signals(
            false,
            "Linux version 5.15.167.4-microsoft-standard-WSL2"
        ));
        assert!(is_wsl_from_signals(true, "Linux version 6.6.20+rpt-rpi-v8"));
        assert!(!is_wsl_from_signals(
            false,
            "Linux version 6.6.20+rpt-rpi-v8 (debian-kernel@lists.debian.org)"
        ));
    }

    #[test]
    fn display_calibration_roundtrips_to_disk() {
        let dir = std::env::temp_dir().join(format!(
            "couchdeck_cal_test_{}_{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        assert_eq!(
            load_display_calibration(&dir),
            DisplayCalibration::default()
        );
        let saved = DisplayCalibration {
            left_tenths: 35,
            right_tenths: 25,
            top_tenths: 40,
            bottom_tenths: 15,
        };
        save_display_calibration(&dir, saved).expect("save should succeed");
        assert_eq!(load_display_calibration(&dir), saved);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
