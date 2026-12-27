//! 局域网移动伴侣配置与持久化（`<app_config_dir>/lan-companion.json`）。

use crate::error::AppError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use uuid::Uuid;

pub const DEFAULT_PORT: u16 = 15722;
const CONFIG_FILE_NAME: &str = "lan-companion.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDevice {
    pub client_id: String,
    pub client_name: String,
    #[serde(default)]
    pub platform: String,
    /// SHA-256 hex digest of the issued Bearer token (never store raw token).
    pub token_sha256: String,
    pub paired_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanCompanionConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_device_id")]
    pub device_id: String,
    #[serde(default = "default_device_name")]
    pub device_name: String,
    #[serde(default)]
    pub trusted_devices: Vec<TrustedDevice>,
}

fn default_port() -> u16 {
    DEFAULT_PORT
}

fn default_device_id() -> String {
    Uuid::new_v4().to_string()
}

pub fn default_device_name() -> String {
    for key in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(val) = std::env::var(key) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
    }
    "CC-Switch-Desktop".to_string()
}

impl Default for LanCompanionConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            port: default_port(),
            device_id: default_device_id(),
            device_name: default_device_name(),
            trusted_devices: Vec::new(),
        }
    }
}

pub fn config_path() -> PathBuf {
    crate::config::get_app_config_dir().join(CONFIG_FILE_NAME)
}

pub fn load_config() -> LanCompanionConfig {
    let path = config_path();
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return LanCompanionConfig::default();
    };
    let mut cfg: LanCompanionConfig = match serde_json::from_str(&raw) {
        Ok(c) => c,
        Err(err) => {
            log::warn!("[lan-companion] 配置解析失败，回落默认值: {err}");
            return LanCompanionConfig::default();
        }
    };
    if cfg.port == 0 {
        cfg.port = DEFAULT_PORT;
    }
    if cfg.device_id.trim().is_empty() {
        cfg.device_id = default_device_id();
    }
    if cfg.device_name.trim().is_empty() {
        cfg.device_name = default_device_name();
    }
    cfg
}

pub fn save_config(cfg: &LanCompanionConfig) -> Result<(), AppError> {
    let path = config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| AppError::io(parent, e))?;
    }
    let json = serde_json::to_string_pretty(cfg).map_err(|e| AppError::JsonSerialize {
        source: e,
    })?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, json.as_bytes()).map_err(|e| AppError::io(&tmp, e))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, &path).map_err(|e| AppError::io(&path, e))?;
    Ok(())
}

/// 枚举本机可用于局域网配对的私网 IPv4 地址（优先主出站网卡地址）。
pub fn local_lan_ipv4s() -> Vec<Ipv4Addr> {
    let mut ordered = Vec::new();
    let mut seen = BTreeSet::new();

    // 1. Primary outbound interface via UDP routing trick (does not emit packets).
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("198.51.100.1:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                if let IpAddr::V4(ip) = addr.ip() {
                    if super::guard::is_private_lan_ipv4(ip) && seen.insert(ip) {
                        ordered.push(ip);
                    }
                }
            }
        }
    }

    // 2. Hostname resolution candidates filtered to private LAN IPv4 addresses.
    let host = default_device_name();
    if let Ok(addrs) = (host.as_str(), 0u16).to_socket_addrs() {
        for addr in addrs {
            if let IpAddr::V4(ip) = addr.ip() {
                if super::guard::is_private_lan_ipv4(ip) && seen.insert(ip) {
                    ordered.push(ip);
                }
            }
        }
    }

    ordered
}

pub fn now_millis() -> i64 {
    chrono::Utc::now().timestamp_millis()
}
