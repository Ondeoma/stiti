//! STUN（RFC 5389）の Binding だけ: 要求の作成と、Binding Success の解析（XOR-MAPPED-ADDRESS）.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

pub const MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const HEADER_LEN: usize = 20;

/// トランザクション ID（96 ビット）
pub type TxId = [u8; 12];

/// Binding Request（属性なし. 20 バイト）を作る
pub fn binding_request(tx: &TxId) -> Vec<u8> {
    let mut v = Vec::with_capacity(HEADER_LEN);
    v.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    v.extend_from_slice(&0u16.to_be_bytes());
    v.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    v.extend_from_slice(tx);
    v
}

/// STUN のメッセージらしいか（WireGuard のパケットと見分ける. 先頭 2 ビットが 0 で magic cookie がある）
pub fn is_stun(b: &[u8]) -> bool {
    b.len() >= HEADER_LEN && b[0] & 0xC0 == 0 && b[4..8] == MAGIC_COOKIE.to_be_bytes()
}

/// メッセージのトランザクション ID
pub fn tx_id(b: &[u8]) -> Option<TxId> {
    if !is_stun(b) {
        return None;
    }
    b[8..20].try_into().ok()
}

/// Binding Success から、外から見えるアドレスを取り出す. `tx` が違う・Success でないときは None
pub fn parse_binding_success(b: &[u8], tx: &TxId) -> Option<SocketAddr> {
    if !is_stun(b) || u16::from_be_bytes([b[0], b[1]]) != BINDING_SUCCESS || &b[8..20] != tx {
        return None;
    }
    let len = u16::from_be_bytes([b[2], b[3]]) as usize;
    let body = b.get(HEADER_LEN..HEADER_LEN + len)?;
    let mut mapped = None;
    let mut i = 0;
    while i + 4 <= body.len() {
        let t = u16::from_be_bytes([body[i], body[i + 1]]);
        let l = u16::from_be_bytes([body[i + 2], body[i + 3]]) as usize;
        let v = body.get(i + 4..i + 4 + l)?;
        match t {
            ATTR_XOR_MAPPED_ADDRESS => return parse_address(v, true, tx),
            ATTR_MAPPED_ADDRESS => mapped = parse_address(v, false, tx),
            _ => {}
        }
        // 属性は 4 バイト境界にそろえる
        i += 4 + l.div_ceil(4) * 4;
    }
    mapped
}

fn parse_address(v: &[u8], xor: bool, tx: &TxId) -> Option<SocketAddr> {
    if v.len() < 4 {
        return None;
    }
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let mut port = u16::from_be_bytes([v[2], v[3]]);
    if xor {
        port ^= (MAGIC_COOKIE >> 16) as u16;
    }
    match v[1] {
        0x01 => {
            let mut a: [u8; 4] = v.get(4..8)?.try_into().ok()?;
            if xor {
                for (x, c) in a.iter_mut().zip(cookie) {
                    *x ^= c;
                }
            }
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(a)), port))
        }
        0x02 => {
            let mut a: [u8; 16] = v.get(4..20)?.try_into().ok()?;
            if xor {
                let key: Vec<u8> = cookie.iter().chain(tx.iter()).copied().collect();
                for (x, c) in a.iter_mut().zip(key) {
                    *x ^= c;
                }
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(a)), port))
        }
        _ => None,
    }
}

/// Binding Success（XOR-MAPPED-ADDRESS だけ）を作る. テストと、偽の STUN サーバー用
pub fn binding_success(tx: &TxId, addr: SocketAddr) -> Vec<u8> {
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let mut attr = vec![0u8];
    let port = addr.port() ^ (MAGIC_COOKIE >> 16) as u16;
    match addr.ip() {
        IpAddr::V4(ip) => {
            attr.push(0x01);
            attr.extend_from_slice(&port.to_be_bytes());
            attr.extend(ip.octets().iter().zip(cookie).map(|(a, c)| a ^ c));
        }
        IpAddr::V6(ip) => {
            attr.push(0x02);
            attr.extend_from_slice(&port.to_be_bytes());
            let key: Vec<u8> = cookie.iter().chain(tx.iter()).copied().collect();
            attr.extend(ip.octets().iter().zip(key).map(|(a, c)| a ^ c));
        }
    }
    let mut v = Vec::new();
    v.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    v.extend_from_slice(&((4 + attr.len()) as u16).to_be_bytes());
    v.extend_from_slice(&cookie);
    v.extend_from_slice(tx);
    v.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    v.extend_from_slice(&(attr.len() as u16).to_be_bytes());
    v.extend_from_slice(&attr);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request() {
        let tx = [1u8; 12];
        let r = binding_request(&tx);
        assert_eq!(r.len(), 20);
        assert_eq!(&r[..4], &[0, 1, 0, 0]);
        assert_eq!(&r[4..8], &[0x21, 0x12, 0xA4, 0x42]);
        assert!(is_stun(&r));
        assert_eq!(tx_id(&r), Some(tx));
        // WireGuard のハンドシェイク（先頭が 1, 0, 0, 0）は STUN ではない
        let mut wg = vec![0u8; 148];
        wg[0] = 1;
        assert!(!is_stun(&wg));
    }

    #[test]
    fn success_v4_v6() {
        let tx = [0xAB; 12];
        for a in ["203.0.113.5:51820", "[2001:db8::1]:3478"] {
            let addr: SocketAddr = a.parse().unwrap();
            assert_eq!(parse_binding_success(&binding_success(&tx, addr), &tx), Some(addr));
            assert_eq!(parse_binding_success(&binding_success(&tx, addr), &[0; 12]), None);
        }
    }

    #[test]
    fn rfc5769_vector() {
        // RFC 5769 2.2（IPv4 の応答. SOFTWARE・XOR-MAPPED-ADDRESS・MESSAGE-INTEGRITY・FINGERPRINT）
        let hex = concat!(
            "0101003c2112a442b7e7a701bc34d686fa87dfae",
            "8022000b7465737420766563746f7220",
            "002000080001a147e112a643",
            "000800142b91f599fd9e90c38c7489f92af9ba53f06be7d7",
            "80280004c07d4c96"
        );
        let b: Vec<u8> = (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect();
        let tx: TxId = b[8..20].try_into().unwrap();
        assert_eq!(parse_binding_success(&b, &tx), Some("192.0.2.1:32853".parse().unwrap()));
    }
}
