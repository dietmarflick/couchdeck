use clap::Parser;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};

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
    #[arg(long, env = "COUCHDECK_PORT", default_value_t = 8080)]
    pub port: u16,

    /// Override the LAN IP address embedded into TV QR codes.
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
}

impl ServerConfig {
    pub fn advertise_host(&self) -> String {
        if let Some(ip) = &self.host_ip {
            return ip.clone();
        }
        detect_lan_ipv4()
            .map(|ip| ip.to_string())
            .unwrap_or_else(|| "127.0.0.1".to_string())
    }
}

/// Detects the primary outbound LAN IPv4 address without sending any packets.
pub fn detect_lan_ipv4() -> Option<Ipv4Addr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("192.0.2.1:80").ok()?;
    match socket.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() => Some(ip),
        _ => None,
    }
}
