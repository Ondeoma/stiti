//! 相手ごとの WireGuard（boringtun の `Tunn`）と、直接・中継の経路の切り替え.
//!
//! 経路の選び方（相手ごと. design.md の「経路の選び方」）:
//! 1. 相手のエンドポイントすべてに UDP で送る（相手も同時にこちらへ送る. ホールパンチング）
//! 2. `direct_wait`（5 秒）以内に直接の返事が来なければ中継で送る. 中継の間も `probe_interval`（10 秒）ごとに直接を試す
//! 3. 直接の経路で受け取ったら、その相手への送り先を、受け取ったアドレスに切り替える
//! 4. 直接の経路で `direct_timeout`（5 秒）以上受け取っていなければ中継に戻す. 相手は keepalive（2 秒）を送るので、
//!    通信がなくても直接の経路が切れたことは 5 秒で分かる

use crate::tun::Tun;
use boringtun::noise::handshake::parse_handshake_anon;
use boringtun::noise::rate_limiter::RateLimiter;
use boringtun::noise::{Packet, Tunn, TunnResult};
use boringtun::x25519::{PublicKey, StaticSecret};
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};
use stiti_proto::key::{self, DeviceKey};
use stiti_proto::local::Route;
use stiti_proto::relay::{self, FrameKind};
use stiti_proto::stun;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// パケットの作業用の大きさ（IP パケットの最大 + WireGuard の分）
const BUF: usize = 65536 + 64;
/// 1 秒に受け付けるハンドシェイクの数. 超えたら cookie を求める
const HANDSHAKE_RATE_LIMIT: u64 = 100;

/// 中継へ送るフレーム（SEND. 中継の WebSocket にそのまま送る）
pub type RelayOut = mpsc::Sender<Vec<u8>>;

/// 経路の切り替えの時間（テストでは短くする）
#[derive(Debug, Clone, Copy)]
pub struct PathTimers {
    /// 直接の返事を待つ時間. 過ぎたら中継で送る
    pub direct_wait: Duration,
    /// 直接で受け取らなくなってから中継に戻すまで
    pub direct_timeout: Duration,
    /// 中継の間に直接を試す間隔
    pub probe_interval: Duration,
    /// 時間を確かめる間隔
    pub tick: Duration,
}

impl Default for PathTimers {
    fn default() -> Self {
        PathTimers {
            direct_wait: Duration::from_secs(5),
            direct_timeout: Duration::from_secs(5),
            probe_interval: Duration::from_secs(10),
            tick: Duration::from_millis(250),
        }
    }
}

pub struct DeviceConfig {
    /// 端末の鍵の秘密鍵（この構造体の外に出さない）
    pub private_key: StaticSecret,
    pub timers: PathTimers,
    /// WireGuard の persistent keepalive（秒）. 直接の経路を保つため `direct_timeout` より短くする
    pub keepalive: Option<u16>,
}

/// ネットワーク 1 つ（TUN 1 つ）の設定
#[derive(Clone)]
pub struct NetworkConfig {
    pub id: String,
    pub tun: Arc<dyn Tun>,
    /// 自分の仮想 IP. 相手から届いたパケットは、これ（かブロードキャスト・マルチキャスト）宛てのものだけ OS に渡す
    pub address: Ipv4Addr,
    pub broadcast: Ipv4Addr,
    pub peers: Vec<PeerConfig>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeerConfig {
    pub key: DeviceKey,
    /// 相手の仮想 IP（このネットワークの中）
    pub address: Ipv4Addr,
    /// 相手の直接のエンドポイント
    pub endpoints: Vec<SocketAddr>,
}

/// 相手の状態（status 用）
#[derive(Debug, Clone, PartialEq)]
pub struct PeerStat {
    pub key: DeviceKey,
    pub route: Route,
    pub endpoint: Option<SocketAddr>,
    pub handshake_secs: Option<u64>,
    pub tx_bytes: u64,
    pub rx_bytes: u64,
}

enum Cmd {
    SetNetworks(Vec<NetworkConfig>),
    Peers(oneshot::Sender<Vec<PeerStat>>),
    Stun(SocketAddr, oneshot::Sender<SocketAddr>),
    SetPrivateKey(StaticSecret, oneshot::Sender<()>),
}

/// サーバー 1 つ分の WireGuard. clone できる. すべて落とすと止まる
#[derive(Clone)]
pub struct Device {
    cmd: mpsc::Sender<Cmd>,
    relay_in: mpsc::Sender<(DeviceKey, Vec<u8>)>,
    local: SocketAddr,
}

impl Device {
    /// UDP のソケットを受け取って動かし始める. `relay_out` には中継で送るパケットが出てくる
    pub fn spawn(cfg: DeviceConfig, socket: UdpSocket, relay_out: RelayOut) -> std::io::Result<Device> {
        let local = socket.local_addr()?;
        let (cmd, cmd_rx) = mpsc::channel(64);
        let (relay_in, relay_rx) = mpsc::channel(1024);
        let public = PublicKey::from(&cfg.private_key);
        let state = State {
            secret: cfg.private_key,
            limiter: Arc::new(RateLimiter::new(&public, HANDSHAKE_RATE_LIMIT)),
            last_limiter_reset: Instant::now(),
            public,
            keepalive: cfg.keepalive,
            io: Io { udp: Arc::new(socket), relay_out, timers: cfg.timers },
            peers: HashMap::new(),
            by_index: HashMap::new(),
            next_index: 1,
            routes: HashMap::new(),
            allowed: HashMap::new(),
            nets: HashMap::new(),
            next_slot: 0,
            stun: HashMap::new(),
            buf: vec![0; BUF],
        };
        tokio::spawn(run(state, cmd_rx, relay_rx));
        Ok(Device { cmd, relay_in, local })
    }

    /// UDP のソケットのアドレス（エンドポイントのポート）
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// ネットワーク（TUN と相手）を入れ替える. 同じ相手の WireGuard のセッションは保つ
    pub async fn set_networks(&self, nets: Vec<NetworkConfig>) {
        let _ = self.cmd.send(Cmd::SetNetworks(nets)).await;
    }

    /// 中継から届いたパケットを渡す（いっぱいなら捨てる）
    pub fn relay_input(&self, from: DeviceKey, pkt: Vec<u8>) {
        let _ = self.relay_in.try_send((from, pkt));
    }

    /// 相手の状態
    pub async fn peers(&self) -> Vec<PeerStat> {
        let (tx, rx) = oneshot::channel();
        if self.cmd.send(Cmd::Peers(tx)).await.is_err() {
            return Vec::new();
        }
        rx.await.unwrap_or_default()
    }

    /// 端末の鍵を取り替える. UDP のソケット（ポート）と TUN はそのまま使い、相手とのセッションは張り直す
    pub async fn set_private_key(&self, key: StaticSecret) {
        let (tx, rx) = oneshot::channel();
        if self.cmd.send(Cmd::SetPrivateKey(key, tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// WireGuard と同じソケットから STUN で外のアドレスを調べる（同じ NAT のポートが分かる）
    pub async fn stun(&self, server: SocketAddr, timeout: Duration) -> Option<SocketAddr> {
        let (tx, rx) = oneshot::channel();
        self.cmd.send(Cmd::Stun(server, tx)).await.ok()?;
        tokio::time::timeout(timeout, rx).await.ok()?.ok()
    }
}

struct Peer {
    key: DeviceKey,
    tunn: Tunn,
    endpoints: Vec<SocketAddr>,
    /// 直接の経路（最後に直接で受け取ったアドレスと時刻）
    direct: Option<(SocketAddr, Instant)>,
    /// 直接を試し始めた時刻（ここから `direct_wait` の間は全エンドポイントに送る）
    started: Instant,
    last_probe: Instant,
    last_relay_rx: Option<Instant>,
    /// 前の時点で全エンドポイントに送っていたか（中継に移ったら、すぐ中継でハンドシェイクする）
    was_spray: bool,
}

/// 今の送り先
enum Path {
    Direct(SocketAddr),
    /// 全エンドポイントに送る（返事を待っている）
    Spray,
    Relay,
}

impl Peer {
    fn path(&self, now: Instant, t: &PathTimers) -> Path {
        match self.direct {
            Some((a, at)) if now.duration_since(at) < t.direct_timeout => Path::Direct(a),
            _ if !self.endpoints.is_empty() && now.duration_since(self.started) < t.direct_wait => Path::Spray,
            _ => Path::Relay,
        }
    }

    /// 正しいパケットを受け取った. 直接（`from` あり）なら、その相手への送り先をそのアドレスにする
    fn mark_rx(&mut self, from: Option<SocketAddr>, now: Instant) {
        match from {
            Some(a) => {
                if !matches!(self.direct, Some((d, _)) if d == a) {
                    tracing::info!("{} へ直接つながりました: {a}", key::short(&self.key));
                }
                self.direct = Some((a, now));
            }
            None => self.last_relay_rx = Some(now),
        }
    }

    /// エンドポイントが変わった. 直接でつながっていなければ、すぐ直接を試し直す
    fn set_endpoints(&mut self, endpoints: Vec<SocketAddr>, now: Instant, t: &PathTimers) {
        if self.endpoints == endpoints {
            return;
        }
        let direct_ok = matches!(self.path(now, t), Path::Direct(_));
        self.endpoints = endpoints;
        if !direct_ok {
            self.started = now;
            self.was_spray = true;
            self.last_probe = now - t.probe_interval;
        }
    }
}

/// 送る口（UDP と中継）. 相手の表と別に借りられるように分けておく
struct Io {
    udp: Arc<UdpSocket>,
    relay_out: RelayOut,
    timers: PathTimers,
}

impl Io {
    /// 今の経路で相手へ送る
    async fn send(&self, p: &Peer, pkt: &[u8], now: Instant) {
        match p.path(now, &self.timers) {
            Path::Direct(a) => {
                let _ = self.udp.send_to(pkt, a).await;
            }
            Path::Spray => self.send_all(&p.endpoints, pkt).await,
            Path::Relay => self.relay(&p.key, pkt),
        }
    }

    async fn send_all(&self, endpoints: &[SocketAddr], pkt: &[u8]) {
        for e in endpoints {
            let _ = self.udp.send_to(pkt, e).await;
        }
    }

    /// 中継で送る（中継が詰まっていれば捨てる. WireGuard が送り直す）
    fn relay(&self, to: &DeviceKey, pkt: &[u8]) {
        if let Ok(f) = relay::encode(FrameKind::Send, to, pkt) {
            let _ = self.relay_out.try_send(f);
        }
    }
}

struct Net {
    id: Arc<str>,
    tun: Arc<dyn Tun>,
    address: Ipv4Addr,
    broadcast: Ipv4Addr,
    reader: JoinHandle<()>,
    /// TUN に書く口（書き込みで全体が止まらないよう、別のタスクで書く. 詰まったら捨てる）
    writer_tx: mpsc::Sender<Vec<u8>>,
    writer: JoinHandle<()>,
}

impl Net {
    fn new(slot: Slot, id: Arc<str>, cfg: &NetworkConfig, tun_tx: &mpsc::Sender<(Slot, Vec<u8>)>) -> Net {
        let tun = cfg.tun.clone();
        let reader = spawn_reader(slot, id.clone(), tun.clone(), tun_tx.clone());
        let (writer_tx, writer) = spawn_writer(id.clone(), tun.clone());
        Net { id, tun, address: cfg.address, broadcast: cfg.broadcast, reader, writer_tx, writer }
    }

    /// 自分宛てか（自分の仮想 IP・ネットワークのブロードキャスト・全体のブロードキャスト・マルチキャスト）.
    /// ほかの宛先は渡さない（IP の転送が有効な端末で、端末の後ろの LAN に入られないように）
    fn accepts(&self, dst: Ipv4Addr) -> bool {
        dst == self.address || dst == self.broadcast || dst.is_broadcast() || dst.is_multicast()
    }

    fn stop(&self) {
        self.reader.abort();
        self.writer.abort();
    }
}

/// ネットワークの番号（TUN の読み手が付ける. 文字列の ID をパケットごとに比べないため）
type Slot = u32;

struct State {
    secret: StaticSecret,
    public: PublicKey,
    /// ハンドシェイクの mac1 を、DH を計算する前に確かめる（偽のハンドシェイクで重い計算をさせない）.
    /// 多いときは cookie を求める. 相手ごとの Tunn も同じものを使う
    limiter: Arc<RateLimiter>,
    last_limiter_reset: Instant,
    keepalive: Option<u16>,
    io: Io,
    peers: HashMap<DeviceKey, Peer>,
    /// boringtun の index（receiver_idx >> 8）→ 相手
    by_index: HashMap<u32, DeviceKey>,
    next_index: u32,
    /// 送るとき: (ネットワーク, 宛先の仮想 IP) → 相手
    routes: HashMap<(Slot, Ipv4Addr), DeviceKey>,
    /// 受けたとき: (相手, 送り元の仮想 IP) → ネットワーク
    allowed: HashMap<(DeviceKey, Ipv4Addr), Slot>,
    nets: HashMap<Slot, Net>,
    next_slot: Slot,
    stun: HashMap<stun::TxId, oneshot::Sender<SocketAddr>>,
    buf: Vec<u8>,
}

async fn run(mut s: State, mut cmd_rx: mpsc::Receiver<Cmd>, mut relay_rx: mpsc::Receiver<(DeviceKey, Vec<u8>)>) {
    let (tun_tx, mut tun_rx) = mpsc::channel::<(Slot, Vec<u8>)>(1024);
    let mut rbuf = vec![0u8; BUF];
    let mut tick = tokio::time::interval(s.io.timers.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let udp = s.io.udp.clone();
    loop {
        tokio::select! {
            r = udp.recv_from(&mut rbuf) => match r {
                Ok((n, from)) => s.on_udp(&rbuf[..n], from).await,
                // ICMP の到達不能などは、相手ごとに分からないので読み捨てる
                Err(e) => tracing::trace!("UDP の受信: {e}"),
            },
            Some((from, pkt)) = relay_rx.recv() => s.receive(from, None, &pkt).await,
            Some((slot, pkt)) = tun_rx.recv() => s.on_tun(slot, &pkt).await,
            c = cmd_rx.recv() => match c {
                None => break,
                Some(Cmd::SetNetworks(n)) => s.set_networks(n, &tun_tx),
                Some(Cmd::Peers(tx)) => { let _ = tx.send(s.stats()); }
                Some(Cmd::Stun(server, tx)) => s.stun_query(server, tx).await,
                Some(Cmd::SetPrivateKey(k, done)) => {
                    s.set_private_key(k);
                    let _ = done.send(());
                }
            },
            _ = tick.tick() => s.on_tick().await,
        }
    }
    for n in s.nets.values() {
        n.stop();
    }
}

impl State {
    fn set_networks(&mut self, nets: Vec<NetworkConfig>, tun_tx: &mpsc::Sender<(Slot, Vec<u8>)>) {
        let wanted = self.set_tuns(&nets, tun_tx);
        self.set_peers(wanted);
    }

    /// TUN を入れ替え、経路の索引を作り直す. 相手ごとのエンドポイントを返す
    fn set_tuns(
        &mut self,
        nets: &[NetworkConfig],
        tun_tx: &mpsc::Sender<(Slot, Vec<u8>)>,
    ) -> HashMap<DeviceKey, Vec<SocketAddr>> {
        // 同じ TUN はそのまま、変わったものは読み直す
        let mut old: HashMap<Arc<str>, (Slot, Net)> = self.nets.drain().map(|(s, n)| (n.id.clone(), (s, n))).collect();
        let mut wanted: HashMap<DeviceKey, Vec<SocketAddr>> = HashMap::new();
        self.routes.clear();
        self.allowed.clear();
        for n in nets {
            let id: Arc<str> = Arc::from(n.id.as_str());
            let (slot, net) = match old.remove(&id) {
                Some((slot, mut o)) if Arc::ptr_eq(&o.tun, &n.tun) => {
                    o.address = n.address;
                    o.broadcast = n.broadcast;
                    (slot, o)
                }
                o => {
                    if let Some((_, o)) = o {
                        o.stop();
                    }
                    let slot = self.next_slot;
                    self.next_slot = self.next_slot.wrapping_add(1);
                    (slot, Net::new(slot, id, n, tun_tx))
                }
            };
            self.nets.insert(slot, net);
            for p in &n.peers {
                self.routes.insert((slot, p.address), p.key);
                self.allowed.insert((p.key, p.address), slot);
                let e = wanted.entry(p.key).or_default();
                for a in &p.endpoints {
                    if !e.contains(a) {
                        e.push(*a);
                    }
                }
            }
        }
        for (_, (_, o)) in old {
            o.stop();
        }
        wanted
    }

    /// 鍵を替える. 古い鍵のセッションは使えないので消し、すぐにハンドシェイクし直す（直接の経路はそのまま試す）
    fn set_private_key(&mut self, key: StaticSecret) {
        self.public = PublicKey::from(&key);
        self.secret = key;
        self.limiter = Arc::new(RateLimiter::new(&self.public, HANDSHAKE_RATE_LIMIT));
        let now = Instant::now();
        for p in self.peers.values_mut() {
            p.tunn.set_static_private(self.secret.clone(), self.public, Some(self.limiter.clone()));
            p.started = now;
            p.was_spray = true;
            p.last_probe = now;
        }
        tracing::info!("端末の鍵を取り替えました: {}", key::short(&self.public.to_bytes()));
    }

    /// 相手: いなくなったものは消し、新しいものは作る. 同じ相手の WireGuard のセッションは保つ
    fn set_peers(&mut self, wanted: HashMap<DeviceKey, Vec<SocketAddr>>) {
        self.peers.retain(|k, _| wanted.contains_key(k));
        self.by_index.retain(|_, k| wanted.contains_key(k));
        let now = Instant::now();
        for (k, endpoints) in wanted {
            if let Some(p) = self.peers.get_mut(&k) {
                p.set_endpoints(endpoints, now, &self.io.timers);
                continue;
            }
            let index = self.next_index;
            self.next_index = (self.next_index + 1) & 0x00FF_FFFF;
            let tunn = Tunn::new(
                self.secret.clone(),
                PublicKey::from(k),
                None,
                self.keepalive,
                index,
                Some(self.limiter.clone()),
            );
            self.by_index.insert(index, k);
            let p = Peer {
                key: k,
                tunn,
                endpoints,
                direct: None,
                started: now,
                last_probe: now,
                last_relay_rx: None,
                was_spray: true,
            };
            self.peers.insert(k, p);
            tracing::debug!("相手を追加: {}", key::short(&k));
        }
    }

    fn stats(&self) -> Vec<PeerStat> {
        let now = Instant::now();
        self.peers
            .values()
            .map(|p| {
                let (hs, tx, rx, _, _) = p.tunn.stats();
                let alive = hs.is_some_and(|d| d < Duration::from_secs(180));
                let (route, endpoint) = match p.path(now, &self.io.timers) {
                    Path::Direct(a) => (Route::Direct, Some(a)),
                    _ if alive => (Route::Relay, None),
                    _ => (Route::None, None),
                };
                PeerStat {
                    key: p.key,
                    route,
                    endpoint,
                    handshake_secs: hs.map(|d| d.as_secs()),
                    tx_bytes: tx as u64,
                    rx_bytes: rx as u64,
                }
            })
            .collect()
    }

    async fn stun_query(&mut self, server: SocketAddr, reply: oneshot::Sender<SocketAddr>) {
        self.stun.retain(|_, tx| !tx.is_closed());
        let mut tx = [0u8; 12];
        if getrandom::fill(&mut tx).is_err() {
            return;
        }
        if self.io.udp.send_to(&stun::binding_request(&tx), server).await.is_ok() {
            self.stun.insert(tx, reply);
        }
    }

    /// 届いた直接のパケット（STUN の返事か WireGuard）
    async fn on_udp(&mut self, data: &[u8], from: SocketAddr) {
        if stun::is_stun(data) {
            if let Some(tx) = stun::tx_id(data)
                && let Some(addr) = stun::parse_binding_success(data, &tx)
                && let Some(reply) = self.stun.remove(&tx)
            {
                let _ = reply.send(addr);
            }
            return;
        }
        match self.identify(data, from) {
            Ident::Peer(k) => self.receive(k, Some(from), data).await,
            Ident::Reply(cookie) => {
                let _ = self.io.udp.send_to(&cookie, from).await;
            }
            Ident::Unknown => tracing::trace!("相手が分からないパケット: {from}"),
        }
    }

    /// 相手 `k` から届いた WireGuard のパケットを復号する. `from` は直接のときの送り元（中継なら None）
    async fn receive(&mut self, k: DeviceKey, from: Option<SocketAddr>, data: &[u8]) {
        let State { peers, buf, io, nets, allowed, .. } = self;
        let Some(p) = peers.get_mut(&k) else { return };
        let now = Instant::now();
        let res = p.tunn.decapsulate(from.map(|a| a.ip()), data, buf);
        if let TunnResult::Err(e) = &res {
            tracing::trace!("復号できません: {e:?}");
            return;
        }
        // 先に経路を覚える（このあと送るものは、受け取った経路を使う）. 直接の経路は、ハンドシェイクの応答か
        // データ（どちらも相手の鍵で確かめた）を受け取ったときだけ覚える. 開始・cookie では覚えない
        if from.is_none() || matches!(data.first(), Some(2 | 4)) {
            p.mark_rx(from, now);
        }
        match res {
            TunnResult::WriteToNetwork(b) => {
                // 返事（ハンドシェイクの応答など）は届いた経路に返す
                match from {
                    Some(a) => {
                        let _ = io.udp.send_to(b, a).await;
                    }
                    None => io.relay(&k, b),
                }
                // たまっていたパケットを出し切る
                while let TunnResult::WriteToNetwork(b) = p.tunn.decapsulate(None, &[], buf) {
                    io.send(p, b, now).await;
                }
            }
            TunnResult::WriteToTunnelV4(b, src) => {
                // 送り元の仮想 IP から、渡すネットワーク（TUN）を決める. 相手のものでない送り元は捨てる
                match allowed.get(&(k, src)).and_then(|slot| nets.get(slot)) {
                    Some(n) if !ipv4_dst(b).is_some_and(|d| n.accepts(d)) => {
                        tracing::debug!("{} から自分宛てでないパケット（{:?}）を捨てます", key::short(&k), ipv4_dst(b));
                    }
                    Some(n) => {
                        if n.writer_tx.try_send(b.to_vec()).is_err() {
                            tracing::trace!("TUN が詰まっているので捨てます（{}）", n.id);
                        }
                    }
                    None => tracing::debug!("{} から許されていない送り元: {src}", key::short(&k)),
                }
            }
            // keepalive. IPv6 の仮想 IP はまだ使わない
            _ => {}
        }
    }

    /// OS から相手へ送る IP パケット
    async fn on_tun(&mut self, slot: Slot, pkt: &[u8]) {
        let Some(dst) = ipv4_dst(pkt) else { return };
        let Some(k) = self.routes.get(&(slot, dst)) else {
            tracing::trace!("相手のいない宛先: {dst}");
            return;
        };
        let State { peers, buf, io, .. } = self;
        let Some(p) = peers.get_mut(k) else { return };
        match p.tunn.encapsulate(pkt, buf) {
            TunnResult::WriteToNetwork(b) => io.send(p, b, Instant::now()).await,
            TunnResult::Err(e) => tracing::debug!("暗号化できません: {e:?}"),
            _ => {}
        }
    }

    async fn on_tick(&mut self) {
        let now = Instant::now();
        // ハンドシェイクの数え直し（1 秒ごと）
        if now.duration_since(self.last_limiter_reset) >= Duration::from_secs(1) {
            self.limiter.reset_count();
            self.last_limiter_reset = now;
        }
        let State { peers, buf, io, .. } = self;
        for p in peers.values_mut() {
            if let TunnResult::WriteToNetwork(b) = p.tunn.update_timers(buf) {
                io.send(p, b, now).await;
            }
            let path = p.path(now, &io.timers);
            // 直接の返事を待つのをやめたら、まだつながっていない相手には、すぐ中継でハンドシェイクする
            if p.was_spray && matches!(path, Path::Relay) && p.tunn.stats().0.is_none() {
                tracing::debug!("{} へは中継で送ります", key::short(&p.key));
                if let TunnResult::WriteToNetwork(b) = p.tunn.format_handshake_initiation(buf, true) {
                    io.relay(&p.key, b);
                }
            }
            p.was_spray = matches!(path, Path::Spray);
            // 中継の間も、ときどき直接を試す（相手も同じことをするので、穴が開けばつながる）
            if matches!(path, Path::Relay)
                && !p.endpoints.is_empty()
                && now.duration_since(p.last_probe) >= io.timers.probe_interval
            {
                p.last_probe = now;
                if let TunnResult::WriteToNetwork(b) = p.tunn.format_handshake_initiation(buf, true) {
                    tracing::debug!("{} へ直接を試します", key::short(&p.key));
                    io.send_all(&p.endpoints, b).await;
                }
            }
        }
    }

    /// 直接届いたパケットの相手を見分ける. ハンドシェイクの開始は、mac1（と多いときは cookie）を確かめてから
    /// 公開鍵を取り出す（DH の計算は確かめた後だけ）
    fn identify(&self, data: &[u8], from: SocketAddr) -> Ident {
        let by_index = |idx: u32| self.by_index.get(&(idx >> 8)).copied();
        let found = match Tunn::parse_incoming_packet(data) {
            Err(_) => return Ident::Unknown,
            Ok(Packet::HandshakeInit(_)) => {
                let mut cookie = [0u8; 64];
                match self.limiter.verify_packet(Some(from.ip()), data, &mut cookie) {
                    Ok(Packet::HandshakeInit(h)) => parse_handshake_anon(&self.secret, &self.public, &h)
                        .ok()
                        .map(|half| half.peer_static_public)
                        .filter(|k| self.peers.contains_key(k)),
                    Err(TunnResult::WriteToNetwork(c)) => return Ident::Reply(c.to_vec()),
                    _ => return Ident::Unknown,
                }
            }
            Ok(Packet::HandshakeResponse(h)) => by_index(h.receiver_idx),
            Ok(Packet::PacketCookieReply(c)) => by_index(c.receiver_idx),
            Ok(Packet::PacketData(d)) => by_index(d.receiver_idx),
        };
        found
            .or_else(|| self.peers.values().find(|p| matches!(p.direct, Some((a, _)) if a == from)).map(|p| p.key))
            .map_or(Ident::Unknown, Ident::Peer)
    }
}

/// 直接届いたパケットの見分け
enum Ident {
    Peer(DeviceKey),
    /// 多すぎるので cookie を返す
    Reply(Vec<u8>),
    Unknown,
}

fn spawn_writer(id: Arc<str>, tun: Arc<dyn Tun>) -> (mpsc::Sender<Vec<u8>>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(512);
    let h = tokio::spawn(async move {
        while let Some(p) = rx.recv().await {
            if let Err(e) = tun.write(&p).await {
                tracing::debug!("TUN に書けません（{id}）: {e}");
            }
        }
    });
    (tx, h)
}

fn spawn_reader(slot: Slot, id: Arc<str>, tun: Arc<dyn Tun>, tx: mpsc::Sender<(Slot, Vec<u8>)>) -> JoinHandle<()> {
    tokio::spawn(async move {
        // TUN は MTU より大きいパケットを渡さない
        let mut buf = vec![0u8; tun.mtu().clamp(576, BUF)];
        loop {
            match tun.read(&mut buf).await {
                Ok(0) => continue,
                Ok(n) => {
                    if tx.send((slot, buf[..n].to_vec())).await.is_err() {
                        break;
                    }
                }
                Err(e) => {
                    tracing::debug!("TUN を読めません（{id}）: {e}");
                    break;
                }
            }
        }
    })
}

/// IPv4 のパケットの宛先
fn ipv4_dst(pkt: &[u8]) -> Option<Ipv4Addr> {
    (pkt.len() >= 20 && pkt[0] >> 4 == 4).then(|| Ipv4Addr::new(pkt[16], pkt[17], pkt[18], pkt[19]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dst() {
        let mut p = vec![0u8; 20];
        p[0] = 0x45;
        p[16..20].copy_from_slice(&[100, 80, 1, 3]);
        assert_eq!(ipv4_dst(&p), Some(Ipv4Addr::new(100, 80, 1, 3)));
        p[0] = 0x60;
        assert_eq!(ipv4_dst(&p), None);
        assert_eq!(ipv4_dst(&[0x45; 10]), None);
    }
}
