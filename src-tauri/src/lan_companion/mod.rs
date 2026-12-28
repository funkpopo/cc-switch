//! 局域网移动伴侣服务（`cc-switch-mobile` 配套后端）。
//!
//! - 默认关闭，仅监听局域网私网/链路本地/回环地址请求。
//! - 支持 UDP 发现、6 位动态数字码与二维码 URI 配对、设备级 Bearer Token 鉴权。
//! - 严格只读：仅暴露授权中心账号/额度总览与用量统计，不暴露任何凭据明文或写操作。

pub mod config;
pub mod discovery;
pub mod guard;
pub mod pairing;
pub mod qr;
pub mod routes_auth;
pub mod routes_usage;
pub mod server;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock as StdRwLock};
use tauri::{AppHandle, Emitter};
use tokio::sync::{broadcast, RwLock};

use config::{load_config, local_lan_ipv4s, now_millis, save_config, LanCompanionConfig};
use pairing::{PairingSession, PairingSessionView, PinVerifyError};
use routes_auth::{CachedAvatar, CachedQuotaEntry};
use server::{PairRequest, PairResponse, PingResponse, ServerHandle};

pub const EVENT_UI_CHANGED: &str = "lan-companion-changed";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanPushEvent {
    pub kind: String,
    pub ts: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrustedDeviceView {
    pub client_id: String,
    pub client_name: String,
    pub platform: String,
    pub paired_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_seen_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LanCompanionStateView {
    pub enabled: bool,
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bind_error: Option<String>,
    pub port: u16,
    pub device_id: String,
    pub device_name: String,
    pub lan_ips: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pairing: Option<PairingSessionView>,
    pub trusted_devices: Vec<TrustedDeviceView>,
}

static GLOBAL_EVENTS: OnceLock<broadcast::Sender<LanPushEvent>> = OnceLock::new();

fn event_bus() -> &'static broadcast::Sender<LanPushEvent> {
    GLOBAL_EVENTS.get_or_init(|| {
        let (tx, _rx) = broadcast::channel(64);
        tx
    })
}

pub fn notify_usage_updated() {
    let _ = event_bus().send(LanPushEvent {
        kind: "usage_updated".to_string(),
        ts: now_millis(),
    });
}

pub fn notify_auth_updated() {
    let _ = event_bus().send(LanPushEvent {
        kind: "auth_updated".to_string(),
        ts: now_millis(),
    });
}

struct Inner {
    config: RwLock<LanCompanionConfig>,
    persist: bool,
    pairing: RwLock<Option<PairingSession>>,
    server: RwLock<Option<ServerHandle>>,
    bind_error: RwLock<Option<String>>,
    app_handle: StdRwLock<Option<AppHandle>>,
    quota_cache: StdRwLock<HashMap<(String, String), CachedQuotaEntry>>,
    avatar_cache: StdRwLock<HashMap<String, CachedAvatar>>,
    refreshing: AtomicBool,
}

#[derive(Clone)]
pub struct LanCompanionManager {
    inner: Arc<Inner>,
}

impl Default for LanCompanionManager {
    fn default() -> Self {
        Self::new(load_config())
    }
}

impl LanCompanionManager {
    pub fn new(config: LanCompanionConfig) -> Self {
        Self::with_persistence(config, true)
    }

    #[cfg(test)]
    fn new_for_test(config: LanCompanionConfig) -> Self {
        Self::with_persistence(config, false)
    }

    fn with_persistence(config: LanCompanionConfig, persist: bool) -> Self {
        Self {
            inner: Arc::new(Inner {
                config: RwLock::new(config),
                persist,
                pairing: RwLock::new(None),
                server: RwLock::new(None),
                bind_error: RwLock::new(None),
                app_handle: StdRwLock::new(None),
                quota_cache: StdRwLock::new(HashMap::new()),
                avatar_cache: StdRwLock::new(HashMap::new()),
                refreshing: AtomicBool::new(false),
            }),
        }
    }

    pub fn bind_app_handle(&self, handle: AppHandle) {
        if let Ok(mut guard) = self.inner.app_handle.write() {
            *guard = Some(handle);
        }
    }

    pub fn app_handle(&self) -> Option<AppHandle> {
        self.inner.app_handle.read().ok().and_then(|g| g.clone())
    }

    pub fn subscribe_events(&self) -> broadcast::Receiver<LanPushEvent> {
        event_bus().subscribe()
    }

    fn emit_ui_changed(&self) {
        if let Some(app) = self.app_handle() {
            let _ = app.emit(EVENT_UI_CHANGED, ());
        }
    }

    pub fn try_begin_background_refresh(&self) -> bool {
        self.inner
            .refreshing
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }

    pub fn finish_background_refresh(&self) {
        self.inner.refreshing.store(false, Ordering::Release);
    }

    pub fn is_refreshing(&self) -> bool {
        self.inner.refreshing.load(Ordering::Acquire)
    }

    fn get_cached_quota(&self, target: &str, account_id: &str) -> Option<CachedQuotaEntry> {
        self.inner
            .quota_cache
            .read()
            .ok()
            .and_then(|m| m.get(&(target.to_string(), account_id.to_string())).cloned())
    }

    fn put_cached_quota(&self, target: &str, account_id: &str, entry: CachedQuotaEntry) {
        if let Ok(mut m) = self.inner.quota_cache.write() {
            m.insert((target.to_string(), account_id.to_string()), entry);
        }
    }

    pub(crate) fn get_cached_avatar(&self, url: &str) -> Option<CachedAvatar> {
        let now = std::time::Instant::now();
        {
            let m = self.inner.avatar_cache.read().ok()?;
            if let Some(entry) = m.get(url) {
                if now.duration_since(entry.updated_at) < routes_auth::AVATAR_CACHE_TTL {
                    return Some(entry.clone());
                }
            } else {
                return None;
            }
        }
        if let Ok(mut m) = self.inner.avatar_cache.write() {
            if m.get(url)
                .is_some_and(|e| now.duration_since(e.updated_at) >= routes_auth::AVATAR_CACHE_TTL)
            {
                m.remove(url);
            }
        }
        None
    }

    pub(crate) fn put_cached_avatar(&self, url: String, entry: CachedAvatar) {
        if let Ok(mut m) = self.inner.avatar_cache.write() {
            let now = std::time::Instant::now();
            m.retain(|_, v| now.duration_since(v.updated_at) < routes_auth::AVATAR_CACHE_TTL);
            if m.len() >= 64 && !m.contains_key(&url) {
                if let Some(oldest_key) = m
                    .iter()
                    .min_by_key(|(_, v)| v.updated_at)
                    .map(|(k, _)| k.clone())
                {
                    m.remove(&oldest_key);
                }
            }
            m.insert(url, entry);
        }
    }

    pub async fn start_if_enabled(&self) {
        let (enabled, port) = {
            let cfg = self.inner.config.read().await;
            (cfg.enabled, cfg.port)
        };
        if enabled {
            self.restart_server(port).await;
        }
    }

    async fn stop_server(&self) {
        if let Some(handle) = self.inner.server.write().await.take() {
            handle.stop();
        }
        *self.inner.bind_error.write().await = None;
    }

    async fn restart_server(&self, port: u16) {
        self.stop_server().await;
        match server::start_servers(port, self.clone()).await {
            Ok(handle) => {
                *self.inner.server.write().await = Some(handle);
                *self.inner.bind_error.write().await = None;
            }
            Err(err) => {
                log::warn!("[lan-companion] {err}");
                *self.inner.bind_error.write().await = Some(err);
            }
        }
    }

    pub async fn ping_info(&self) -> PingResponse {
        let cfg = self.inner.config.read().await.clone();
        let now = now_millis();
        let pairing_open = self
            .inner
            .pairing
            .read()
            .await
            .as_ref()
            .is_some_and(|s| !s.is_expired(now));
        PingResponse {
            device_id: cfg.device_id,
            device_name: cfg.device_name,
            platform: std::env::consts::OS.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
            http_port: cfg.port,
            pairing_open,
        }
    }

    pub async fn pair_device(&self, req: &PairRequest) -> Result<PairResponse, PinVerifyError> {
        let (device, token) = {
            let mut session = self.inner.pairing.write().await;
            pairing::verify_and_issue_device(
                &mut session,
                &req.pin,
                &req.client_id,
                &req.client_name,
                &req.platform,
            )?
        };
        let (device_id, device_name) = {
            let mut cfg = self.inner.config.write().await;
            cfg.trusted_devices
                .retain(|d| d.client_id != device.client_id);
            cfg.trusted_devices.push(device);
            if self.inner.persist {
                let _ = save_config(&cfg);
            }
            (cfg.device_id.clone(), cfg.device_name.clone())
        };
        let _ = event_bus().send(LanPushEvent {
            kind: "pairing_changed".to_string(),
            ts: now_millis(),
        });
        self.emit_ui_changed();
        Ok(PairResponse {
            token,
            device_id,
            device_name,
            platform: std::env::consts::OS.to_string(),
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        })
    }

    pub async fn verify_token_and_touch(&self, raw_token: &str) -> bool {
        let incoming = guard::sha256_hex(raw_token);
        let now = now_millis();
        let mut cfg = self.inner.config.write().await;
        let mut matched = false;
        let mut dirty = false;
        for dev in &mut cfg.trusted_devices {
            if guard::constant_time_eq_str(&dev.token_sha256, &incoming) {
                matched = true;
                let stale = dev
                    .last_seen_at
                    .map(|t| now.saturating_sub(t) > 60_000)
                    .unwrap_or(true);
                if stale {
                    dev.last_seen_at = Some(now);
                    dirty = true;
                }
                break;
            }
        }
        if dirty && self.inner.persist {
            let _ = save_config(&cfg);
        }
        matched
    }

    pub async fn get_state_view(&self) -> LanCompanionStateView {
        let cfg = self.inner.config.read().await.clone();
        let now = now_millis();
        let pairing = {
            let mut guard = self.inner.pairing.write().await;
            if guard.as_ref().is_some_and(|s| s.is_expired(now)) {
                *guard = None;
            }
            guard.as_ref().map(PairingSession::view)
        };
        let running = self.inner.server.read().await.is_some();
        let bind_error = self.inner.bind_error.read().await.clone();
        let lan_ips = local_lan_ipv4s().into_iter().map(|ip| ip.to_string()).collect();
        let trusted_devices = cfg
            .trusted_devices
            .into_iter()
            .map(|d| TrustedDeviceView {
                client_id: d.client_id,
                client_name: d.client_name,
                platform: d.platform,
                paired_at: d.paired_at,
                last_seen_at: d.last_seen_at,
            })
            .collect();

        LanCompanionStateView {
            enabled: cfg.enabled,
            running,
            bind_error,
            port: cfg.port,
            device_id: cfg.device_id,
            device_name: cfg.device_name,
            lan_ips,
            pairing,
            trusted_devices,
        }
    }

    pub async fn update_config(
        &self,
        enabled: bool,
        port: Option<u16>,
        device_name: Option<String>,
    ) -> Result<LanCompanionStateView, String> {
        let (restart_needed, target_port) = {
            let mut cfg = self.inner.config.write().await;
            let prev_enabled = cfg.enabled;
            let prev_port = cfg.port;
            cfg.enabled = enabled;
            if let Some(p) = port {
                if p < 1024 {
                    return Err("Port must be between 1024 and 65535".to_string());
                }
                cfg.port = p;
            }
            if let Some(name) = device_name {
                let trimmed = name.trim();
                if !trimmed.is_empty() {
                    cfg.device_name = trimmed.chars().take(64).collect();
                }
            }
            save_config(&cfg).map_err(|e| e.to_string())?;
            let need = enabled && (!prev_enabled || prev_port != cfg.port);
            (need, cfg.port)
        };

        if !enabled {
            *self.inner.pairing.write().await = None;
            self.stop_server().await;
        } else if restart_needed || self.inner.server.read().await.is_none() {
            self.restart_server(target_port).await;
        }
        self.emit_ui_changed();
        Ok(self.get_state_view().await)
    }

    pub async fn start_pairing(&self) -> Result<LanCompanionStateView, String> {
        let cfg = self.inner.config.read().await.clone();
        if !cfg.enabled {
            return Err("Enable mobile connection first".to_string());
        }
        let lan_ips = local_lan_ipv4s();
        let session =
            pairing::new_session(&cfg.device_id, &cfg.device_name, &lan_ips, cfg.port)?;
        *self.inner.pairing.write().await = Some(session);
        self.emit_ui_changed();
        Ok(self.get_state_view().await)
    }

    pub async fn cancel_pairing(&self) -> LanCompanionStateView {
        *self.inner.pairing.write().await = None;
        self.emit_ui_changed();
        self.get_state_view().await
    }

    pub async fn revoke_device(&self, client_id: &str) -> Result<LanCompanionStateView, String> {
        {
            let mut cfg = self.inner.config.write().await;
            cfg.trusted_devices.retain(|d| d.client_id != client_id);
            save_config(&cfg).map_err(|e| e.to_string())?;
        }
        let _ = event_bus().send(LanPushEvent {
            kind: "pairing_changed".to_string(),
            ts: now_millis(),
        });
        self.emit_ui_changed();
        Ok(self.get_state_view().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lan_companion::config::LanCompanionConfig;

    #[tokio::test]
    async fn end_to_end_pair_auth_and_revoke_flow() {
        let mut cfg = LanCompanionConfig::default();
        cfg.enabled = true;
        cfg.port = 0;
        let manager = LanCompanionManager::new_for_test(cfg);
        let session = pairing::new_session(
            "dev-test",
            "Test-PC",
            &[std::net::Ipv4Addr::new(127, 0, 0, 1)],
            15722,
        )
        .unwrap();
        let pin = session.pin.clone();
        *manager.inner.pairing.write().await = Some(session);

        // Wrong pin fails
        let bad = manager
            .pair_device(&PairRequest {
                pin: if pin == "000000" {
                    "111111".to_string()
                } else {
                    "000000".to_string()
                },
                client_id: "phone-1".to_string(),
                client_name: "Pixel".to_string(),
                platform: "android".to_string(),
            })
            .await;
        assert!(matches!(bad, Err(PinVerifyError::WrongPin)));

        // Right pin succeeds
        let ok = manager
            .pair_device(&PairRequest {
                pin,
                client_id: "phone-1".to_string(),
                client_name: "Pixel".to_string(),
                platform: "android".to_string(),
            })
            .await
            .ok()
            .expect("pair ok");
        assert!(manager.verify_token_and_touch(&ok.token).await);
        assert!(!manager.verify_token_and_touch("invalid-token").await);

        // Revoking invalidates token immediately
        {
            let mut cfg = manager.inner.config.write().await;
            cfg.trusted_devices.retain(|d| d.client_id != "phone-1");
        }
        assert!(!manager.verify_token_and_touch(&ok.token).await);
    }

    #[tokio::test]
    async fn http_router_ping_pair_and_info_round_trip() {
        let mut cfg = LanCompanionConfig::default();
        cfg.enabled = true;
        cfg.device_id = "dev-http".to_string();
        cfg.device_name = "HTTP-PC".to_string();
        let manager = LanCompanionManager::new_for_test(cfg);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = server::build_router(manager.clone());
        let handle = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await;
        });

        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let base = format!("http://{addr}");

        // Ping succeeds unauthenticated
        let ping: server::PingResponse = client
            .get(format!("{base}/api/v1/ping"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(ping.device_id, "dev-http");
        assert!(!ping.pairing_open);

        // Info rejects unauthenticated
        let unauth = client
            .get(format!("{base}/api/v1/info"))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), reqwest::StatusCode::UNAUTHORIZED);

        // Open pairing session and pair
        let session = pairing::new_session(
            "dev-http",
            "HTTP-PC",
            &[std::net::Ipv4Addr::new(127, 0, 0, 1)],
            addr.port(),
        )
        .unwrap();
        let pin = session.pin.clone();
        *manager.inner.pairing.write().await = Some(session);

        let pair: server::PairResponse = client
            .post(format!("{base}/api/v1/pair"))
            .json(&serde_json::json!({
                "pin": pin,
                "clientId": "m-http",
                "clientName": "Test Phone",
                "platform": "android"
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();

        // Authenticated /info works
        let info: server::InfoResponse = client
            .get(format!("{base}/api/v1/info"))
            .bearer_auth(&pair.token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(info.device_name, "HTTP-PC");

        handle.abort();
    }

    #[tokio::test]
    async fn udp_discovery_responder_replies_with_card() {
        let mut cfg = LanCompanionConfig::default();
        cfg.enabled = true;
        cfg.device_id = "dev-udp".to_string();
        cfg.device_name = "UDP-PC".to_string();
        let manager = LanCompanionManager::new_for_test(cfg);

        let server_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server_addr = server_sock.local_addr().unwrap();
        let (tx, rx) = tokio::sync::watch::channel(false);
        let task = tokio::spawn(discovery::run_udp_responder(server_sock, manager, rx));

        let client_sock = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_sock
            .send_to(discovery::DISCOVER_MAGIC, server_addr)
            .await
            .unwrap();

        let mut buf = [0u8; 512];
        let (n, _) = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client_sock.recv_from(&mut buf),
        )
        .await
        .unwrap()
        .unwrap();
        let reply: discovery::DiscoveryReply = serde_json::from_slice(&buf[..n]).unwrap();
        assert_eq!(reply.magic, discovery::REPLY_MAGIC);
        assert_eq!(reply.device_id, "dev-udp");
        assert_eq!(reply.device_name, "UDP-PC");

        let _ = tx.send(true);
        let _ = task.await;
    }
}
