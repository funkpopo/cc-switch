//! UDP 局域网发现应答器（监听 `0.0.0.0:<port>`）。

use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
use tokio::sync::watch;

use super::{guard, LanCompanionManager};

pub const DISCOVER_MAGIC: &[u8] = b"CCSWITCH_DISCOVER_V1";
pub const REPLY_MAGIC: &str = "CCSWITCH_HERE_V1";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveryReply {
    pub magic: String,
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub app_version: String,
    pub http_port: u16,
    pub pairing_open: bool,
}

pub async fn run_udp_responder(
    socket: UdpSocket,
    manager: LanCompanionManager,
    mut shutdown: watch::Receiver<bool>,
) {
    let mut buf = [0u8; 512];
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                if *shutdown.borrow() {
                    break;
                }
            }
            res = socket.recv_from(&mut buf) => {
                let Ok((n, peer)) = res else {
                    continue;
                };
                if !guard::is_lan_ip(peer.ip()) {
                    continue;
                }
                let payload = &buf[..n];
                if !payload.starts_with(DISCOVER_MAGIC) {
                    continue;
                }
                let info = manager.ping_info().await;
                let reply = DiscoveryReply {
                    magic: REPLY_MAGIC.to_string(),
                    device_id: info.device_id,
                    device_name: info.device_name,
                    platform: info.platform,
                    app_version: info.app_version,
                    http_port: info.http_port,
                    pairing_open: info.pairing_open,
                };
                if let Ok(bytes) = serde_json::to_vec(&reply) {
                    let _ = socket.send_to(&bytes, peer).await;
                }
            }
        }
    }
}
