//! 6 位动态数字码与二维码 URI 配对会话管理（5 分钟有效期 + 5 次错误锁定）。

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use std::net::Ipv4Addr;

use super::{
    config::{now_millis, TrustedDevice},
    guard::{constant_time_eq_str, hex_encode, sha256_hex},
    qr,
};

pub const PAIRING_TTL_MS: i64 = 5 * 60 * 1000;
pub const MAX_FAILED_ATTEMPTS: u8 = 5;

#[derive(Debug, Clone)]
pub struct PairingSession {
    pub pin: String,
    pub expires_at: i64,
    pub failed_attempts: u8,
    pub pairing_uri: String,
    pub qr_size: u32,
    pub qr_svg_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingSessionView {
    pub pin: String,
    pub expires_at: i64,
    pub failed_attempts: u8,
    pub max_attempts: u8,
    pub pairing_uri: String,
    pub qr_size: u32,
    pub qr_svg_path: String,
}

impl PairingSession {
    pub fn is_expired(&self, now_ms: i64) -> bool {
        now_ms >= self.expires_at
    }

    pub fn view(&self) -> PairingSessionView {
        PairingSessionView {
            pin: self.pin.clone(),
            expires_at: self.expires_at,
            failed_attempts: self.failed_attempts,
            max_attempts: MAX_FAILED_ATTEMPTS,
            pairing_uri: self.pairing_uri.clone(),
            qr_size: self.qr_size,
            qr_svg_path: self.qr_svg_path.clone(),
        }
    }
}

pub fn generate_pin() -> String {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 4];
    let _ = rng.fill(&mut bytes);
    let num = u32::from_be_bytes(bytes) % 1_000_000;
    format!("{num:06}")
}

pub fn generate_bearer_token() -> String {
    let rng = SystemRandom::new();
    let mut bytes = [0u8; 32];
    let _ = rng.fill(&mut bytes);
    hex_encode(&bytes)
}

pub fn build_pairing_uri(
    device_id: &str,
    device_name: &str,
    lan_ips: &[Ipv4Addr],
    port: u16,
    pin: &str,
) -> String {
    let hosts: Vec<String> = lan_ips.iter().map(|ip| format!("{ip}:{port}")).collect();
    let mut url = url::Url::parse("ccswitch-mobile://pair").expect("valid static uri");
    url.query_pairs_mut()
        .append_pair("id", device_id)
        .append_pair("name", device_name)
        .append_pair("hosts", &hosts.join(","))
        .append_pair("pin", pin);
    url.to_string()
}

pub fn new_session(
    device_id: &str,
    device_name: &str,
    lan_ips: &[Ipv4Addr],
    port: u16,
) -> Result<PairingSession, String> {
    let pin = generate_pin();
    let pairing_uri = build_pairing_uri(device_id, device_name, lan_ips, port, &pin);
    let (qr_size, qr_svg_path) = qr::encode_svg_path(&pairing_uri)?;
    Ok(PairingSession {
        pin,
        expires_at: now_millis() + PAIRING_TTL_MS,
        failed_attempts: 0,
        pairing_uri,
        qr_size,
        qr_svg_path,
    })
}

pub enum PinVerifyError {
    NotOpen,
    WrongPin,
    LockedOut,
}

/// 校验配对码并在通过时生成新设备记录与一次性返回的明文 Bearer Token。
pub fn verify_and_issue_device(
    session: &mut Option<PairingSession>,
    submitted_pin: &str,
    client_id: &str,
    client_name: &str,
    platform: &str,
) -> Result<(TrustedDevice, String), PinVerifyError> {
    let now = now_millis();
    let Some(active) = session.as_mut() else {
        return Err(PinVerifyError::NotOpen);
    };
    if active.is_expired(now) {
        *session = None;
        return Err(PinVerifyError::NotOpen);
    }
    let normalized: String = submitted_pin.chars().filter(|c| c.is_ascii_digit()).collect();
    if normalized.len() != 6 || !constant_time_eq_str(&active.pin, &normalized) {
        active.failed_attempts = active.failed_attempts.saturating_add(1);
        if active.failed_attempts >= MAX_FAILED_ATTEMPTS {
            *session = None;
            return Err(PinVerifyError::LockedOut);
        }
        return Err(PinVerifyError::WrongPin);
    }

    let raw_token = generate_bearer_token();
    let token_sha256 = sha256_hex(&raw_token);
    let device = TrustedDevice {
        client_id: client_id.trim().to_string(),
        client_name: if client_name.trim().is_empty() {
            "Mobile Device".to_string()
        } else {
            client_name.trim().chars().take(64).collect()
        },
        platform: platform.trim().chars().take(24).collect(),
        token_sha256,
        paired_at: now,
        last_seen_at: Some(now),
    };
    // One-time pairing window closes immediately after success.
    *session = None;
    Ok((device, raw_token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pairing_uri_round_trips_and_pin_verifies_once() {
        let ips = vec![Ipv4Addr::new(192, 168, 1, 42)];
        let mut session = Some(new_session("dev-1", "Jason PC", &ips, 15722).unwrap());
        let pin = session.as_ref().unwrap().pin.clone();
        assert_eq!(pin.len(), 6);
        assert!(session
            .as_ref()
            .unwrap()
            .pairing_uri
            .starts_with("ccswitch-mobile://pair?"));

        let (dev, token) =
            verify_and_issue_device(&mut session, &pin, "m-1", "Pixel 9", "android")
                .ok()
                .expect("should pair");
        assert_eq!(token.len(), 64);
        assert_eq!(dev.token_sha256, sha256_hex(&token));
        assert!(session.is_none(), "session closes after pairing");
    }

    #[test]
    fn pairing_locks_out_after_five_wrong_pins() {
        let ips = vec![Ipv4Addr::new(10, 0, 0, 2)];
        let mut session = Some(new_session("dev-1", "PC", &ips, 15722).unwrap());
        let real_pin = session.as_ref().unwrap().pin.clone();
        let bad_pin = if real_pin == "000000" { "111111" } else { "000000" };

        for _ in 0..4 {
            assert!(matches!(
                verify_and_issue_device(&mut session, bad_pin, "m-1", "Phone", "ios"),
                Err(PinVerifyError::WrongPin)
            ));
        }
        assert!(matches!(
            verify_and_issue_device(&mut session, bad_pin, "m-1", "Phone", "ios"),
            Err(PinVerifyError::LockedOut)
        ));
        assert!(session.is_none());
    }
}
