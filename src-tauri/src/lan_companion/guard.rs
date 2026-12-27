//! 局域网来源 IP 守卫与设备级 Bearer Token 常量时间校验。

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{header, StatusCode},
    middleware::Next,
    response::Response,
};
use sha2::{Digest, Sha256};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use subtle::ConstantTimeEq;

use super::LanCompanionManager;

/// 严格判定 IPv4 是否为私网或链路本地地址（不含 loopback、CGNAT、公网、广播）。
pub fn is_private_lan_ipv4(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_link_local()
}

/// 仅放行回环地址、IPv4 私网/链路本地、IPv6 链路本地/唯一本地地址。
/// 会先将 IPv4-mapped IPv6（如 `::ffff:192.168.1.20`）还原为 IPv4 再判断。
pub fn is_lan_ip(ip: IpAddr) -> bool {
    let canonical = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        other => other,
    };
    match canonical {
        IpAddr::V4(v4) => v4.is_loopback() || is_private_lan_ipv4(v4),
        IpAddr::V6(v6) => {
            if v6.is_loopback() {
                return true;
            }
            let seg0 = v6.segments()[0];
            // fe80::/10 (unicast link-local) or fc00::/7 (unique local)
            (seg0 & 0xffc0) == 0xfe80 || (seg0 & 0xfe00) == 0xfc00
        }
    }
}

pub fn sha256_hex(input: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(input.as_bytes());
    let digest = hasher.finalize();
    hex_encode(&digest)
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn constant_time_eq_str(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// 所有 `/api/v1/*` 路由都经过的局域网源 IP 守卫中间件。
pub async fn lan_only_middleware(
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    if let Some(ConnectInfo(addr)) = req.extensions().get::<ConnectInfo<SocketAddr>>() {
        if !is_lan_ip(addr.ip()) {
            log::warn!("[lan-companion] 拒绝非局域网来源请求: {}", addr.ip());
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(next.run(req).await)
}

/// 从请求头提取 `Authorization: Bearer <token>`（SSE 兜底允许 `?token=`）。
fn extract_bearer_token(req: &Request) -> Option<String> {
    if let Some(val) = req.headers().get(header::AUTHORIZATION) {
        if let Ok(s) = val.to_str() {
            let trimmed = s.trim();
            if let Some(rest) = trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
            {
                let tok = rest.trim();
                if !tok.is_empty() {
                    return Some(tok.to_string());
                }
            }
        }
    }
    if let Some(query) = req.uri().query() {
        for pair in query.split('&') {
            if let Some(val) = pair.strip_prefix("token=") {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

/// 受保护路由的 Bearer Token 鉴权中间件。
pub async fn auth_middleware(
    State(manager): State<LanCompanionManager>,
    req: Request,
    next: Next,
) -> Result<Response, StatusCode> {
    let Some(token) = extract_bearer_token(&req) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if !manager.verify_token_and_touch(&token).await {
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(next.run(req).await)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    #[test]
    fn lan_ip_accepts_private_loopback_and_mapped_ipv6() {
        for ip in [
            "127.0.0.1",
            "10.0.0.5",
            "172.16.12.34",
            "172.31.255.1",
            "192.168.1.42",
            "169.254.10.20",
            "::1",
            "fe80::1",
            "fd00::1234",
            "fc00::1",
            "::ffff:192.168.1.8",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_lan_ip(IpAddr::from_str(ip).unwrap()), "expected allow: {ip}");
        }
    }

    #[test]
    fn lan_ip_rejects_public_cgnat_and_unspecified() {
        for ip in [
            "0.0.0.0",
            "8.8.8.8",
            "1.1.1.1",
            "100.64.0.1",
            "172.32.0.1",
            "192.169.0.1",
            "203.0.113.10",
            "224.0.0.1",
            "::",
            "2001:4860:4860::8888",
            "::ffff:8.8.8.8",
            "::ffff:100.64.0.1",
        ] {
            assert!(!is_lan_ip(IpAddr::from_str(ip).unwrap()), "expected deny: {ip}");
        }
    }

    #[test]
    fn constant_time_and_sha256_work() {
        let h = sha256_hex("abc");
        assert_eq!(
            h,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(constant_time_eq_str(&h, &h));
        assert!(!constant_time_eq_str(&h, "wrong"));
    }
}
