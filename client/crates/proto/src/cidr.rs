//! IPv4 の CIDR（例 `100.80.1.0/24`）.

use std::fmt;
use std::net::Ipv4Addr;
use std::str::FromStr;

/// IPv4 の CIDR. `addr` はネットワークのアドレス（ホスト部は 0）
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Cidr {
    pub addr: Ipv4Addr,
    pub prefix: u8,
}

impl Cidr {
    pub fn new(addr: Ipv4Addr, prefix: u8) -> Option<Cidr> {
        if prefix > 32 {
            return None;
        }
        let mask = Self::mask_bits(prefix);
        Some(Cidr { addr: Ipv4Addr::from(u32::from(addr) & mask), prefix })
    }

    fn mask_bits(prefix: u8) -> u32 {
        if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) }
    }

    /// ネットマスク（例 `255.255.255.0`）
    pub fn netmask(&self) -> Ipv4Addr {
        Ipv4Addr::from(Self::mask_bits(self.prefix))
    }

    pub fn contains(&self, ip: Ipv4Addr) -> bool {
        u32::from(ip) & Self::mask_bits(self.prefix) == u32::from(self.addr)
    }

    /// 2 つの CIDR が重なるか
    pub fn overlaps(&self, other: &Cidr) -> bool {
        let p = self.prefix.min(other.prefix);
        let m = Self::mask_bits(p);
        u32::from(self.addr) & m == u32::from(other.addr) & m
    }

    /// `other` がすべてこの中にあるか
    pub fn contains_cidr(&self, other: &Cidr) -> bool {
        other.prefix >= self.prefix && self.contains(other.addr)
    }

    /// ブロードキャストのアドレス（ホスト部がすべて 1）
    pub fn broadcast(&self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.addr) | !Self::mask_bits(self.prefix))
    }

    /// 端末に付けてよいアドレスか（範囲の中で、ネットワークのアドレスとブロードキャストでない）
    pub fn is_host(&self, ip: Ipv4Addr) -> bool {
        self.contains(ip) && ip != self.addr && ip != self.broadcast()
    }

    /// 仮想のネットワークに使ってはいけない範囲と重なれば、その理由
    pub fn forbidden(&self) -> Option<&'static str> {
        FORBIDDEN.iter().find(|(c, _)| c.overlaps(self)).map(|(_, why)| *why)
    }
}

/// 仮想のネットワークの prefix の範囲（design.md: /16〜/30）
pub const MIN_PREFIX: u8 = 16;
pub const MAX_PREFIX: u8 = 30;

/// 既定で受け入れる範囲（100.64.0.0/10. CGNAT の共有アドレス）
pub const DEFAULT_ALLOWED: Cidr = Cidr { addr: Ipv4Addr::new(100, 64, 0, 0), prefix: 10 };

/// 設定に関わらず使わない範囲
const FORBIDDEN: [(Cidr, &str); 5] = [
    (Cidr { addr: Ipv4Addr::new(0, 0, 0, 0), prefix: 8 }, "0.0.0.0/8（このネットワーク）"),
    (Cidr { addr: Ipv4Addr::new(127, 0, 0, 0), prefix: 8 }, "127.0.0.0/8（ループバック）"),
    (Cidr { addr: Ipv4Addr::new(169, 254, 0, 0), prefix: 16 }, "169.254.0.0/16（リンクローカル）"),
    (Cidr { addr: Ipv4Addr::new(224, 0, 0, 0), prefix: 4 }, "224.0.0.0/4（マルチキャスト）"),
    (Cidr { addr: Ipv4Addr::new(240, 0, 0, 0), prefix: 4 }, "240.0.0.0/4（予約・ブロードキャスト）"),
];

/// 相手に送ってよいアドレスか（ループバック・未指定・マルチキャスト・ブロードキャスト・リンクローカル・ポート 0 は除く）.
/// サーバーの `stiti.core.Endpoint.valid` と同じ決まり（docs/design.md の「エンドポイントの決まり」. テストも同じ例で確かめる）
pub fn is_routable(a: &std::net::SocketAddr) -> bool {
    let ip = a.ip();
    let bad = ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        || match ip {
            std::net::IpAddr::V4(v4) => v4.is_broadcast() || v4.is_link_local(),
            std::net::IpAddr::V6(v6) => v6.is_unicast_link_local(),
        };
    !bad && a.port() != 0
}

impl FromStr for Cidr {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (a, p) = s.trim().split_once('/').ok_or_else(|| format!("CIDR ではありません: {s}"))?;
        let addr: Ipv4Addr = a.parse().map_err(|_| format!("アドレスが正しくありません: {s}"))?;
        let prefix: u8 = p.parse().map_err(|_| format!("プレフィックスが正しくありません: {s}"))?;
        Cidr::new(addr, prefix).ok_or_else(|| format!("プレフィックスが正しくありません: {s}"))
    }
}

impl fmt::Display for Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.addr, self.prefix)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_overlap() {
        let a: Cidr = "100.80.1.7/24".parse().unwrap();
        assert_eq!(a.to_string(), "100.80.1.0/24");
        assert_eq!(a.netmask(), Ipv4Addr::new(255, 255, 255, 0));
        assert!(a.contains(Ipv4Addr::new(100, 80, 1, 200)));
        assert!(!a.contains(Ipv4Addr::new(100, 80, 2, 1)));
        let b: Cidr = "100.80.0.0/16".parse().unwrap();
        let c: Cidr = "100.80.2.0/24".parse().unwrap();
        assert!(a.overlaps(&b) && b.overlaps(&a));
        assert!(!a.overlaps(&c));
        assert!("100.80.1.0".parse::<Cidr>().is_err());
        assert!("100.80.1.0/33".parse::<Cidr>().is_err());
    }

    #[test]
    fn hosts_and_forbidden() {
        let c: Cidr = "100.80.1.0/24".parse().unwrap();
        assert_eq!(c.broadcast(), Ipv4Addr::new(100, 80, 1, 255));
        assert!(c.is_host(Ipv4Addr::new(100, 80, 1, 2)));
        assert!(!c.is_host(Ipv4Addr::new(100, 80, 1, 0)) && !c.is_host(Ipv4Addr::new(100, 80, 1, 255)));
        assert!(DEFAULT_ALLOWED.contains_cidr(&c));
        assert!(!c.contains_cidr(&DEFAULT_ALLOWED));
        assert!(c.forbidden().is_none());
        for f in ["127.0.0.0/16", "0.0.0.0/16", "169.254.0.0/24", "224.0.0.0/24", "255.255.255.0/30", "0.0.0.0/0"] {
            assert!(f.parse::<Cidr>().unwrap().forbidden().is_some(), "{f}");
        }
        // サーバーの CoreSpec（エンドポイントの決まり）と同じ例
        for a in ["198.51.100.7:51820", "10.0.0.2:1", "[2001:db8::1]:51820"] {
            assert!(is_routable(&a.parse().unwrap()), "{a}");
        }
        for a in [
            "127.0.0.1:1",
            "0.0.0.0:1",
            "224.0.0.1:1",
            "255.255.255.255:1",
            "169.254.1.1:1",
            "198.51.100.7:0",
            "[::1]:1",
            "[::]:1",
            "[fe80::1]:1",
            "[ff02::1]:1",
        ] {
            assert!(!is_routable(&a.parse().unwrap()), "{a}");
        }
    }
}
