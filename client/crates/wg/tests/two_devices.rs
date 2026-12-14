//! 2 つの端末を同じプロセスで動かし、偽の TUN どうしで IP パケットが通るかを確かめる.
//! 直接の UDP・直接を塞いで偽の中継・経路の切り替え（中継 → 直接 → 中継）.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stiti_proto::key::{self, DeviceKey};
use stiti_proto::local::Route;
use stiti_proto::relay::{self, FrameKind};
use stiti_wg::{ChannelTunOs, Device, DeviceConfig, NetworkConfig, PathTimers, PeerConfig, channel_tun};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

const A_IP: Ipv4Addr = Ipv4Addr::new(100, 80, 1, 2);
const B_IP: Ipv4Addr = Ipv4Addr::new(100, 80, 1, 3);
const BCAST: Ipv4Addr = Ipv4Addr::new(100, 80, 1, 255);

fn fast_timers() -> PathTimers {
    PathTimers {
        direct_wait: Duration::from_millis(400),
        direct_timeout: Duration::from_millis(2500),
        probe_interval: Duration::from_millis(1000),
        tick: Duration::from_millis(50),
    }
}

/// 偽の中継. `enabled` が false の間は捨てる
#[derive(Clone, Default)]
struct FakeRelay {
    devices: Arc<Mutex<HashMap<DeviceKey, Device>>>,
    enabled: Arc<AtomicBool>,
    count: Arc<std::sync::atomic::AtomicUsize>,
}

impl FakeRelay {
    /// 端末 `me` の中継の出口を作る（SEND のフレームを読み、相手に RECV として渡す）
    fn out(&self, me: DeviceKey) -> mpsc::Sender<Vec<u8>> {
        let (tx, mut rx) = mpsc::channel::<Vec<u8>>(256);
        let r = self.clone();
        tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                if !r.enabled.load(Ordering::SeqCst) {
                    continue;
                }
                let (kind, to, pkt) = relay::parse(&frame).expect("中継のフレーム");
                assert_eq!(kind, FrameKind::Send);
                r.count.fetch_add(1, Ordering::SeqCst);
                let d = r.devices.lock().unwrap().get(&to).cloned();
                if let Some(d) = d {
                    d.relay_input(me, pkt.to_vec());
                }
            }
        });
        tx
    }
}

/// 2 つの端末の間に置く UDP の中継ぎ（NAT の代わり）. `open` が false の間は捨てる
struct Proxy {
    addr: SocketAddr,
    open: Arc<AtomicBool>,
}

async fn proxy(a: SocketAddr, b: SocketAddr, open: bool) -> Proxy {
    let s = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let addr = s.local_addr().unwrap();
    let flag = Arc::new(AtomicBool::new(open));
    let f = flag.clone();
    tokio::spawn(async move {
        let mut buf = vec![0u8; 65536];
        while let Ok((n, from)) = s.recv_from(&mut buf).await {
            if !f.load(Ordering::SeqCst) {
                continue;
            }
            let to = if from == a {
                b
            } else if from == b {
                a
            } else {
                continue;
            };
            let _ = s.send_to(&buf[..n], to).await;
        }
    });
    Proxy { addr, open: flag }
}

struct Node {
    key: DeviceKey,
    dev: Device,
    os: ChannelTunOs,
    tun: Arc<stiti_wg::ChannelTun>,
}

async fn node(seed: u8, relay: &FakeRelay) -> Node {
    let secret = key::generate([seed; 32]);
    let k = key::public_of(&secret);
    let sock = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let cfg = DeviceConfig { private_key: secret, timers: fast_timers(), keepalive: Some(1) };
    let dev = Device::spawn(cfg, sock, relay.out(k)).unwrap();
    relay.devices.lock().unwrap().insert(k, dev.clone());
    let (tun, os) = channel_tun();
    Node { key: k, dev, os, tun: Arc::new(tun) }
}

async fn configure(n: &Node, peer: DeviceKey, peer_ip: Ipv4Addr, endpoints: Vec<SocketAddr>) {
    // 自分の仮想 IP は、相手の逆（A ↔ B）
    let me = if peer_ip == A_IP { B_IP } else { A_IP };
    configure_as(n, me, peer, peer_ip, endpoints).await;
}

async fn configure_as(n: &Node, me: Ipv4Addr, peer: DeviceKey, peer_ip: Ipv4Addr, endpoints: Vec<SocketAddr>) {
    let net = NetworkConfig {
        id: "n1".into(),
        tun: n.tun.clone(),
        address: me,
        broadcast: BCAST,
        peers: vec![PeerConfig { key: peer, address: peer_ip, endpoints }],
    };
    n.dev.set_networks(vec![net]).await;
}

/// 最小の IPv4 パケット（UDP 風の中身）
fn ip_packet(src: Ipv4Addr, dst: Ipv4Addr, body: &[u8]) -> Vec<u8> {
    let total = 20 + body.len();
    let mut p = vec![0x45, 0, (total >> 8) as u8, total as u8, 0, 0, 0, 0, 64, 17, 0, 0];
    p.extend_from_slice(&src.octets());
    p.extend_from_slice(&dst.octets());
    p.extend_from_slice(body);
    p
}

/// `from` の OS から `to` へパケットを送り、`to` の OS に届くのを待つ
async fn ping(from: &Node, to: &mut Node, src: Ipv4Addr, dst: Ipv4Addr, body: &[u8], wait: Duration) -> bool {
    let pkt = ip_packet(src, dst, body);
    from.os.send.send(pkt.clone()).await.unwrap();
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match tokio::time::timeout_at(deadline, to.os.recv.recv()).await {
            Ok(Some(got)) if got == pkt => return true,
            Ok(Some(_)) => continue,
            _ => return false,
        }
    }
}

async fn route(n: &Node, peer: DeviceKey) -> Route {
    n.dev.peers().await.into_iter().find(|p| p.key == peer).map(|p| p.route).unwrap_or_default()
}

async fn wait_route(n: &Node, peer: DeviceKey, want: Route, wait: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + wait;
    while tokio::time::Instant::now() < deadline {
        if route(n, peer).await == want {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn direct_udp() {
    let relay = FakeRelay::default();
    let mut a = node(1, &relay).await;
    let mut b = node(2, &relay).await;
    configure(&a, b.key, B_IP, vec![b.dev.local_addr()]).await;
    configure(&b, a.key, A_IP, vec![a.dev.local_addr()]).await;

    assert!(ping(&a, &mut b, A_IP, B_IP, b"hello", Duration::from_secs(3)).await, "A → B が届かない");
    assert!(ping(&b, &mut a, B_IP, A_IP, b"world", Duration::from_secs(3)).await, "B → A が届かない");
    assert_eq!(route(&a, b.key).await, Route::Direct);
    assert_eq!(route(&b, a.key).await, Route::Direct);
    let st = a.dev.peers().await;
    assert_eq!(st[0].endpoint, Some(b.dev.local_addr()));
    assert!(st[0].tx_bytes > 0 && st[0].rx_bytes > 0);
    // 中継は使っていない
    assert_eq!(relay.count.load(Ordering::SeqCst), 0);
    // 許されていない送り元（相手の仮想 IP でない）は渡さない
    assert!(!ping(&a, &mut b, Ipv4Addr::new(100, 80, 1, 9), B_IP, b"x", Duration::from_millis(500)).await);
}

#[tokio::test]
async fn blocked_direct_uses_relay() {
    let relay = FakeRelay::default();
    relay.enabled.store(true, Ordering::SeqCst);
    let mut a = node(3, &relay).await;
    let mut b = node(4, &relay).await;
    // エンドポイントは、読まれないソケット（直接は塞がっている）
    let hole_a = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let hole_b = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    configure(&a, b.key, B_IP, vec![hole_b.local_addr().unwrap()]).await;
    configure(&b, a.key, A_IP, vec![hole_a.local_addr().unwrap()]).await;

    assert!(ping(&a, &mut b, A_IP, B_IP, b"via relay", Duration::from_secs(4)).await, "中継で届かない");
    assert!(ping(&b, &mut a, B_IP, A_IP, b"back", Duration::from_secs(2)).await, "中継で返らない");
    assert_eq!(route(&a, b.key).await, Route::Relay);
    assert_eq!(route(&b, a.key).await, Route::Relay);
    assert!(relay.count.load(Ordering::SeqCst) > 0);
}

#[tokio::test]
async fn switches_between_relay_and_direct() {
    let relay = FakeRelay::default();
    relay.enabled.store(true, Ordering::SeqCst);
    let mut a = node(5, &relay).await;
    let mut b = node(6, &relay).await;
    // A と B の間の NAT（最初は塞がっている）
    let nat = proxy(a.dev.local_addr(), b.dev.local_addr(), false).await;
    configure(&a, b.key, B_IP, vec![nat.addr]).await;
    configure(&b, a.key, A_IP, vec![nat.addr]).await;

    // 1. 直接は通じないので中継
    assert!(ping(&a, &mut b, A_IP, B_IP, b"1", Duration::from_secs(4)).await, "中継で届かない");
    assert_eq!(route(&a, b.key).await, Route::Relay);

    // 2. 直接が通じるようになると、ときどき試す直接の経路で切り替わる
    nat.open.store(true, Ordering::SeqCst);
    assert!(wait_route(&a, b.key, Route::Direct, Duration::from_secs(5)).await, "A が直接に切り替わらない");
    assert!(wait_route(&b, a.key, Route::Direct, Duration::from_secs(5)).await, "B が直接に切り替わらない");
    let before = relay.count.load(Ordering::SeqCst);
    assert!(ping(&a, &mut b, A_IP, B_IP, b"2", Duration::from_secs(2)).await, "直接で届かない");
    assert!(ping(&b, &mut a, B_IP, A_IP, b"3", Duration::from_secs(2)).await, "直接で返らない");
    assert_eq!(relay.count.load(Ordering::SeqCst), before, "直接なのに中継を使った");

    // 3. 直接が塞がると、しばらくして中継に戻り、パケットは届き続ける
    nat.open.store(false, Ordering::SeqCst);
    assert!(wait_route(&a, b.key, Route::Relay, Duration::from_secs(6)).await, "中継に戻らない");
    assert!(ping(&a, &mut b, A_IP, B_IP, b"4", Duration::from_secs(4)).await, "中継に戻った後に届かない");
}

#[tokio::test]
async fn stun_from_device_socket() {
    // 偽の STUN サーバー: 送り元のアドレスを返す
    let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let server_addr = server.local_addr().unwrap();
    tokio::spawn(async move {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = server.recv_from(&mut buf).await {
            if let Some(tx) = stiti_proto::stun::tx_id(&buf[..n]) {
                let _ = server.send_to(&stiti_proto::stun::binding_success(&tx, from), from).await;
            }
        }
    });
    let relay = FakeRelay::default();
    let a = node(7, &relay).await;
    let got = a.dev.stun(server_addr, Duration::from_secs(2)).await;
    assert_eq!(got, Some(a.dev.local_addr()));
}

#[tokio::test]
async fn same_peer_in_two_networks() {
    // 同じ相手が 2 つのネットワークにいる: WireGuard のセッションは 1 つで、送り元の仮想 IP で TUN を選ぶ
    let relay = FakeRelay::default();
    let a = node(8, &relay).await;
    let b = node(9, &relay).await;
    let (a_ip2, b_ip2) = (Ipv4Addr::new(100, 81, 0, 2), Ipv4Addr::new(100, 81, 0, 3));
    let (a_tun2, a_os2) = channel_tun();
    let (b_tun2, mut b_os2) = channel_tun();
    let (a_tun2, b_tun2) = (Arc::new(a_tun2), Arc::new(b_tun2));
    let nets = |tuns: (Arc<stiti_wg::ChannelTun>, Arc<stiti_wg::ChannelTun>),
                me: (Ipv4Addr, Ipv4Addr),
                peer: DeviceKey,
                ips: (Ipv4Addr, Ipv4Addr),
                ep| {
        let p = |address| vec![PeerConfig { key: peer, address, endpoints: vec![ep] }];
        let b2 = Ipv4Addr::new(100, 81, 0, 255);
        vec![
            NetworkConfig { id: "n1".into(), tun: tuns.0, address: me.0, broadcast: BCAST, peers: p(ips.0) },
            NetworkConfig { id: "n2".into(), tun: tuns.1, address: me.1, broadcast: b2, peers: p(ips.1) },
        ]
    };
    let (ea, eb) = (a.dev.local_addr(), b.dev.local_addr());
    a.dev.set_networks(nets((a.tun.clone(), a_tun2.clone()), (A_IP, a_ip2), b.key, (B_IP, b_ip2), eb)).await;
    b.dev.set_networks(nets((b.tun.clone(), b_tun2.clone()), (B_IP, b_ip2), a.key, (A_IP, a_ip2), ea)).await;

    let pkt = ip_packet(a_ip2, b_ip2, b"net2");
    a_os2.send.send(pkt.clone()).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(3), b_os2.recv.recv()).await.unwrap().unwrap();
    assert_eq!(got, pkt);
    // ネットワーク 1 の TUN には来ない
    let mut b = b;
    assert!(b.os.recv.try_recv().is_err());
    // ネットワーク 1 も同じセッションで通る
    let a = a;
    assert!(ping(&a, &mut b, A_IP, B_IP, b"net1", Duration::from_secs(2)).await);
    assert_eq!(a.dev.peers().await.len(), 1, "相手は 1 つ");
}

#[tokio::test]
async fn rotate_key_keeps_udp_port() {
    // 鍵を取り替えても、UDP のソケット（ポート）は同じまま、新しい鍵で直接つながり直す
    let relay = FakeRelay::default();
    let mut a = node(10, &relay).await;
    let mut b = node(11, &relay).await;
    configure(&a, b.key, B_IP, vec![b.dev.local_addr()]).await;
    configure(&b, a.key, A_IP, vec![a.dev.local_addr()]).await;
    assert!(ping(&a, &mut b, A_IP, B_IP, b"before", Duration::from_secs(3)).await);
    let port = a.dev.local_addr();

    let secret = key::generate([12; 32]);
    let new_key = key::public_of(&secret);
    a.dev.set_private_key(secret).await;
    relay.devices.lock().unwrap().insert(new_key, a.dev.clone());
    a.key = new_key;
    // 相手は、届いた相手の一覧で新しい鍵を受け取る
    configure(&b, a.key, A_IP, vec![a.dev.local_addr()]).await;

    assert_eq!(a.dev.local_addr(), port, "ポートが変わった");
    assert!(ping(&a, &mut b, A_IP, B_IP, b"after", Duration::from_secs(4)).await, "新しい鍵で届かない");
    assert!(ping(&b, &mut a, B_IP, A_IP, b"back", Duration::from_secs(2)).await, "新しい鍵で返らない");
    assert!(wait_route(&b, a.key, Route::Direct, Duration::from_secs(2)).await);
    assert_eq!(relay.count.load(Ordering::SeqCst), 0, "中継を使わずに直接つながり直す");
}

#[tokio::test]
async fn forged_handshake_is_ignored() {
    // mac1 の正しくないハンドシェイクの開始は、相手を探す（DH を計算する）前に捨て、返事もしない
    let relay = FakeRelay::default();
    let mut a = node(13, &relay).await;
    let mut b = node(14, &relay).await;
    configure(&a, b.key, B_IP, vec![b.dev.local_addr()]).await;
    configure(&b, a.key, A_IP, vec![a.dev.local_addr()]).await;
    let evil = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let mut junk = vec![0x5au8; 148];
    junk[..4].copy_from_slice(&[1, 0, 0, 0]);
    for _ in 0..50 {
        evil.send_to(&junk, b.dev.local_addr()).await.unwrap();
    }
    let mut buf = [0u8; 256];
    let r = tokio::time::timeout(Duration::from_millis(300), evil.recv_from(&mut buf)).await;
    assert!(r.is_err(), "偽のハンドシェイクに返事をした");
    // 本物の相手とはつながる
    assert!(ping(&a, &mut b, A_IP, B_IP, b"ok", Duration::from_secs(3)).await);
    assert!(ping(&b, &mut a, B_IP, A_IP, b"ok", Duration::from_secs(2)).await);
}

#[tokio::test]
async fn packets_not_for_me_are_dropped() {
    // 相手から届いても、自分の仮想 IP（かブロードキャスト・マルチキャスト）宛てでなければ OS に渡さない
    // （IP の転送が有効な端末で、端末の後ろの LAN に入られないように）
    let relay = FakeRelay::default();
    let a = node(15, &relay).await;
    let mut b = node(16, &relay).await;
    configure(&b, a.key, A_IP, vec![a.dev.local_addr()]).await;
    // 悪い A: B の後ろの LAN（192.168.1.10）宛てを B に送るよう設定する
    let lan = Ipv4Addr::new(192, 168, 1, 10);
    configure_as(&a, A_IP, b.key, lan, vec![b.dev.local_addr()]).await;
    assert!(!ping(&a, &mut b, A_IP, lan, b"lan", Duration::from_secs(2)).await, "自分宛てでないものを渡した");
    // 正しい宛先とブロードキャストは渡す
    configure(&a, b.key, B_IP, vec![b.dev.local_addr()]).await;
    assert!(ping(&a, &mut b, A_IP, B_IP, b"me", Duration::from_secs(3)).await);
}
