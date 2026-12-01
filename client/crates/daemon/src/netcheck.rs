//! サーバーから来るネットワーク（CIDR・仮想 IP）を確かめる. サーバーを信用しきらない.
//!
//! - prefix は /16〜/30
//! - 0/8・ループバック・リンクローカル・マルチキャスト・ブロードキャストは、設定に関わらず断る
//! - 受け入れる範囲は既定で 100.64.0.0/10 だけ（全体・サーバーごとに足せる）
//! - 手元のインターフェース（と Linux では経路）と重なるもの、サーバー・中継・STUN のアドレスを含むものは断る

use std::collections::HashSet;
use std::net::Ipv4Addr;
use stiti_proto::cidr::{Cidr, DEFAULT_ALLOWED, MAX_PREFIX, MIN_PREFIX};

#[derive(Debug, Clone, Default)]
pub struct Policy {
    /// 受け入れる範囲
    pub allowed: Vec<Cidr>,
    /// 手元のネットワーク（名前, 範囲）. 自分の TUN の分は除いておく
    pub local: Vec<(String, Cidr)>,
    /// つなぐ相手のアドレス（何か, IP）. これを含む CIDR を経路にすると、つなげなくなる
    pub guard: Vec<(String, Ipv4Addr)>,
}

impl Policy {
    /// ネットワークを確かめる. 使えないなら理由
    pub fn check(&self, cidr: &str, address: &str) -> Result<(Cidr, Ipv4Addr), String> {
        let c: Cidr = cidr.parse()?;
        if !(MIN_PREFIX..=MAX_PREFIX).contains(&c.prefix) {
            return Err(format!("CIDR {c} の大きさは /{MIN_PREFIX}〜/{MAX_PREFIX} にしてください"));
        }
        if let Some(why) = c.forbidden() {
            return Err(format!("CIDR {c} は使えない範囲 {why} と重なります"));
        }
        if !self.allowed.iter().any(|a| a.contains_cidr(&c)) {
            let list = self.allowed.iter().map(|a| a.to_string()).collect::<Vec<_>>().join("・");
            return Err(format!("CIDR {c} は受け入れる範囲（{list}）の外です（stiti allow-cidr で足せます）"));
        }
        let a: Ipv4Addr = address.parse().map_err(|_| format!("仮想 IP が正しくありません: {address}"))?;
        if !c.is_host(a) {
            return Err(format!("仮想 IP {a} は CIDR {c} の端末のアドレスではありません"));
        }
        if let Some((name, l)) = self.local.iter().find(|(_, l)| l.overlaps(&c)) {
            return Err(format!("CIDR {c} が手元のネットワーク {name}（{l}）と重なります"));
        }
        if let Some((what, ip)) = self.guard.iter().find(|(_, ip)| c.contains(*ip)) {
            return Err(format!("CIDR {c} が {what}（{ip}）を含むので、使うとつなげなくなります"));
        }
        Ok((c, a))
    }
}

/// 受け入れる範囲（既定 + 全体 + サーバーごと）. 読めない・使えない範囲のものは除く
pub fn allowed(global: &[String], server: &[String]) -> Vec<Cidr> {
    let mut v = vec![DEFAULT_ALLOWED];
    v.extend(global.iter().chain(server).filter_map(|s| parse_allowed(s).ok()));
    v
}

/// 足す範囲を確かめる（使えない範囲と重なるものは、設定でも足せない）
pub fn parse_allowed(s: &str) -> Result<Cidr, String> {
    let c: Cidr = s.parse()?;
    if c.prefix < 8 {
        return Err(format!("範囲 {c} が広すぎます（/8 より狭くしてください）"));
    }
    if let Some(why) = c.forbidden() {
        return Err(format!("範囲 {c} は使えない範囲 {why} と重なります"));
    }
    Ok(c)
}

/// 手元のネットワーク（インターフェースのアドレスの範囲と、Linux では経路）. 自分が作った TUN（名前で見分ける）の分だけ除く.
/// 範囲で除くと、同じ範囲の本物の LAN やほかの VPN まで見落とすため
pub fn local_networks(our_ifaces: &HashSet<String>) -> Vec<(String, Cidr)> {
    let mut v = Vec::new();
    if let Ok(ifs) = if_addrs::get_if_addrs() {
        for i in ifs {
            let if_addrs::IfAddr::V4(a) = &i.addr else { continue };
            if a.ip.is_loopback() || our_ifaces.contains(&i.name) {
                continue;
            }
            if let Some(c) = Cidr::new(a.ip, a.prefixlen) {
                v.push((i.name.clone(), c));
            }
        }
    }
    #[cfg(target_os = "linux")]
    if let Ok(t) = std::fs::read_to_string("/proc/net/route") {
        v.extend(
            parse_linux_routes(&t)
                .into_iter()
                .filter(|(iface, _)| !our_ifaces.contains(iface))
                .map(|(iface, c)| (format!("経路（{iface}）"), c)),
        );
    }
    v
}

/// `/proc/net/route` を読む（インターフェース, 範囲. 既定の経路は除く）
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn parse_linux_routes(t: &str) -> Vec<(String, Cidr)> {
    t.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let hex = |s: &str| u32::from_str_radix(s, 16).ok().map(|v| Ipv4Addr::from(v.to_le_bytes()));
            let (dst, mask) = (hex(f.get(1)?)?, hex(f.get(7)?)?);
            let prefix = u32::from(mask).leading_ones() as u8;
            (prefix > 0).then(|| Cidr::new(dst, prefix).map(|c| (f[0].to_string(), c)))?
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy() -> Policy {
        Policy {
            allowed: allowed(&[], &["10.8.0.0/16".into()]),
            local: vec![("en0".into(), "100.80.5.0/24".parse().unwrap())],
            guard: vec![("中継".into(), Ipv4Addr::new(100, 80, 9, 1))],
        }
    }

    #[test]
    fn accepts_cgnat_and_added_ranges() {
        let p = policy();
        assert!(p.check("100.80.1.0/24", "100.80.1.2").is_ok());
        assert!(p.check("10.8.3.0/24", "10.8.3.4").is_ok(), "サーバーごとに足した範囲");
    }

    #[test]
    fn rejects_bad_networks() {
        let p = policy();
        let cases = [
            ("100.80.0.0/15", "100.80.0.2", "/16"),
            ("100.80.1.0/31", "100.80.1.0", "/16"),
            ("127.0.0.0/24", "127.0.0.2", "使えない範囲"),
            ("169.254.1.0/24", "169.254.1.2", "使えない範囲"),
            ("224.1.0.0/16", "224.1.0.2", "使えない範囲"),
            ("192.168.1.0/24", "192.168.1.2", "受け入れる範囲"),
            ("100.80.1.0/24", "100.80.2.2", "端末のアドレスではありません"),
            ("100.80.1.0/24", "100.80.1.0", "端末のアドレスではありません"),
            ("100.80.1.0/24", "100.80.1.255", "端末のアドレスではありません"),
            ("100.80.5.0/24", "100.80.5.2", "手元のネットワーク en0"),
            ("100.80.9.0/24", "100.80.9.2", "中継"),
            ("x", "100.80.1.2", "CIDR"),
        ];
        for (c, a, want) in cases {
            let e = p.check(c, a).unwrap_err();
            assert!(e.contains(want), "{c} {a}: {e}");
        }
    }

    #[test]
    fn allowed_ranges_are_checked() {
        assert!(parse_allowed("10.0.0.0/8").is_ok());
        assert!(parse_allowed("0.0.0.0/0").is_err());
        assert!(parse_allowed("127.0.0.0/8").is_err());
        assert!(parse_allowed("224.0.0.0/8").is_err());
        // 読めないものは無視し、既定は残る
        assert_eq!(allowed(&["x".into()], &[]), vec![DEFAULT_ALLOWED]);
    }

    #[test]
    fn linux_routes() {
        let t = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
                 eth0\t00000000\t0100A8C0\t0003\t0\t0\t100\t00000000\t0\t0\t0\n\
                 eth0\t0000A8C0\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0\n";
        assert_eq!(parse_linux_routes(t), vec![("eth0".to_string(), "192.168.0.0/24".parse().unwrap())]);
    }
}
