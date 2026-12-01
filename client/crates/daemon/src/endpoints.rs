//! エンドポイント（直接の UDP の宛先）: サーバーに知らせるものを調べる・サーバーから来たものを確かめる.

use std::collections::HashSet;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;
use stiti_proto::cidr::{Cidr, is_routable};
use stiti_proto::control::MAX_ENDPOINTS;
use stiti_wg::Device;

/// STUN を問い合わせるサーバーの数の上限（サーバーが多く配っても、それ以上は使わない）
pub const MAX_STUN: usize = 4;

/// サーバーから来た相手のエンドポイントのうち、送ってよいものだけ.
/// ループバック・未指定・マルチキャスト・ブロードキャスト・IPv6（ソケットは IPv4）と、仮想のネットワークの中（`exclude`）は除く
pub fn peer_endpoints(raw: &[String], exclude: &[Cidr]) -> Vec<SocketAddr> {
    raw.iter()
        .filter_map(|e| e.parse::<SocketAddr>().ok())
        .filter(|a| match a.ip() {
            IpAddr::V4(v4) => is_routable(a) && !exclude.iter().any(|c| c.contains(v4)),
            IpAddr::V6(_) => false,
        })
        .take(MAX_ENDPOINTS)
        .collect()
}

/// `host:port` を IPv4 のアドレスに解決する
pub async fn resolve_v4(host_port: &str) -> Vec<SocketAddr> {
    match tokio::net::lookup_host(host_port).await {
        Ok(a) => a.filter(|a| a.is_ipv4()).collect(),
        Err(e) => {
            tracing::debug!("見つかりません: {host_port}: {e}");
            Vec::new()
        }
    }
}

/// サーバーに知らせるエンドポイント: STUN の外のアドレスと、手元のインターフェースのアドレス.
/// 仮想のネットワーク（`exclude`. ほかのサーバーの分も）の中のアドレスは知らせない
pub async fn discover(dev: &Device, stun: &[String], exclude: &[Cidr], our_ifaces: &HashSet<String>) -> Vec<String> {
    let port = dev.local_addr().port();
    let mut out: Vec<String> = Vec::new();
    for s in stun.iter().take(MAX_STUN) {
        let Some(addr) = resolve_v4(s).await.into_iter().find(is_routable) else { continue };
        match dev.stun(addr, Duration::from_secs(3)).await {
            Some(a) if is_routable(&a) => out.push(a.to_string()),
            Some(a) => tracing::debug!("STUN の答えが使えないアドレスです: {a}"),
            None => tracing::debug!("STUN の返事がありません: {s}"),
        }
    }
    out.extend(local_addresses(port, exclude, our_ifaces));
    let mut seen = HashSet::new();
    out.retain(|e| seen.insert(e.clone()));
    out.truncate(MAX_ENDPOINTS);
    out
}

fn local_addresses(port: u16, exclude: &[Cidr], our_ifaces: &HashSet<String>) -> Vec<String> {
    let Ok(ifs) = if_addrs::get_if_addrs() else { return Vec::new() };
    ifs.into_iter()
        .filter(|i| !our_ifaces.contains(&i.name))
        .filter_map(|i| match i.ip() {
            IpAddr::V4(ip) if usable_local(ip, exclude) => Some(SocketAddr::new(IpAddr::V4(ip), port).to_string()),
            _ => None,
        })
        .collect()
}

fn usable_local(ip: Ipv4Addr, exclude: &[Cidr]) -> bool {
    !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() || exclude.iter().any(|c| c.contains(ip)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters() {
        let raw: Vec<String> = [
            "198.51.100.7:41641",
            "127.0.0.1:41641",
            "0.0.0.0:1",
            "224.0.0.1:5",
            "x",
            "198.51.100.8:0",
            "[2001:db8::1]:41641",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        let tun: Cidr = "100.80.1.0/24".parse().unwrap();
        let mut raw = raw;
        raw.push("100.80.1.9:41641".into());
        let got: Vec<String> = peer_endpoints(&raw, &[tun]).iter().map(|a| a.to_string()).collect();
        assert_eq!(got, vec!["198.51.100.7:41641"], "IPv6・仮想のネットワークの中も除く");
        let many: Vec<String> = (1..40).map(|i| format!("198.51.100.{i}:1")).collect();
        assert_eq!(peer_endpoints(&many, &[]).len(), MAX_ENDPOINTS);
        assert!(!usable_local(Ipv4Addr::new(100, 80, 1, 2), &[tun]), "仮想 IP は知らせない");
        assert!(usable_local(Ipv4Addr::new(192, 168, 1, 2), &[tun]));
    }
}
