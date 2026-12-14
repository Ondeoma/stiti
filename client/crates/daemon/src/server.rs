//! サーバー 1 つ分の動き: コントロールの WebSocket・STUN・中継・ネットワークごとの TUN・WireGuard.

use crate::cidr_policy::{self, Policy};
use crate::claims::{Claim, Claims};
use crate::endpoints::{self, MAX_STUN};
use crate::relay::{self, RelayRx};
use crate::state::ServerEntry;
use crate::tunnel::{self, OsTun};
use crate::util::{AbortOnDrop, lock};
use crate::ws;
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};
use stiti_proto::cidr::Cidr;
use stiti_proto::control::{ClientMessage, Network, Peer, PeerMap, ServerMessage};
use stiti_proto::key::{self, DeviceKey};
use stiti_proto::local::{NetworkStatus, PeerStatus, Route, ServerState, ServerStatus};
use stiti_proto::urls;
use stiti_wg::{Device, DeviceConfig, NetworkConfig, PathTimers, PeerConfig, PeerStat};
use tokio::net::UdpSocket;
use tokio::sync::{Mutex, mpsc, watch};
use tokio_tungstenite::tungstenite::Message;

/// WireGuard の UDP のポート（WireGuard の慣例の 51820. 使われていれば空いているものを使う）
const WG_PORT: u16 = 51820;
/// 決まったポートが空くのを待つ時間（つなぎ直しで、前のソケットが閉じるのを待つ）
const BIND_WAIT: Duration = Duration::from_secs(3);
const PING_INTERVAL: Duration = Duration::from_secs(25);
/// これだけ何も届かなければ、つなぎ直す（サーバーは ping に pong を返す）
const READ_TIMEOUT: Duration = Duration::from_secs(70);
const DISCOVER_INTERVAL: Duration = Duration::from_secs(60);
const STATS_INTERVAL: Duration = Duration::from_secs(2);
/// サーバー・中継・STUN のアドレスを解決し直す間隔
const RESOLVE_TTL: Duration = Duration::from_secs(300);
/// WireGuard の keepalive. 直接の経路が切れたことを `direct_timeout`（5 秒）で気づけるよう、それより十分短く
const KEEPALIVE_SECS: u16 = 2;

/// hello の鍵がサーバーの記録と違うときのエラー
const KEY_MISMATCH: &str = "STITI-4001";

pub enum ServerCmd {
    /// ネットワークを使う・使わない
    SetEnabled(String, bool),
    /// 端末の鍵を取り替えた（新しい鍵の登録）. ソケットと TUN はそのままで、鍵を替えてつなぎ直す
    Rekey(Box<ServerEntry>),
    /// 取り替えの途中の鍵（STITI-4001 のときに試す）
    SetPendingKey(Option<String>),
    /// 受け入れる範囲の設定が変わった（全体, このサーバー）
    SetAllowed(Vec<String>, Vec<String>),
}

/// サーバーの動きからデーモンへの知らせ（状態ファイルに書くもの）
pub enum ServerEvent {
    /// 取り替えの途中の鍵が、サーバーに受け入れられていた（STITI-4001 のあと試して分かった）
    KeyPromoted { url: String, private_key: String },
}

pub struct ServerCtx {
    pub entry: ServerEntry,
    /// 全体で足した、受け入れる範囲
    pub global_allowed: Vec<String>,
    pub claims: Arc<Claims>,
    pub status: Arc<StdMutex<ServerStatus>>,
    pub notify: mpsc::UnboundedSender<()>,
    pub events: mpsc::UnboundedSender<ServerEvent>,
}

impl ServerCtx {
    /// status を変える. 変わったときだけ知らせる
    fn set(&self, f: impl FnOnce(&mut ServerStatus)) {
        let changed = {
            let mut s = lock(&self.status);
            let before = s.clone();
            f(&mut s);
            *s != before
        };
        if changed {
            let _ = self.notify.send(());
        }
    }

    /// 続けられない失敗. つなぎ直さず、理由を出す
    fn fail(&self, msg: String) {
        tracing::error!("{}: {msg}", self.entry.url);
        self.set(|s| {
            s.state = ServerState::Failed;
            s.message = Some(msg);
        });
    }
}

/// 使うと決めたネットワーク（TUN を作る前）
struct Want {
    id: String,
    name: String,
    address: Ipv4Addr,
    cidr: Cidr,
    peers: Vec<PeerConfig>,
}

/// コントロールの接続 1 本の終わり方
struct End {
    reason: String,
    key_mismatch: bool,
}

impl End {
    fn of(reason: impl Into<String>) -> End {
        End { reason: reason.into(), key_mismatch: false }
    }
}

struct Runtime {
    ctx: ServerCtx,
    dev: Device,
    /// hello で送る公開鍵（base64）
    public: String,
    /// 取り替えの途中の鍵
    pending_key: Option<String>,
    /// pending の鍵を試している（うまくいかなければ戻す元の鍵）
    trying_pending: Option<ServerEntry>,
    relay_rx: RelayRx,
    relay: Option<(String, AbortOnDrop)>,
    /// 使っているネットワークの TUN と、WireGuard に渡した設定
    nets: HashMap<String, (Arc<OsTun>, NetworkConfig)>,
    peer_map: Option<PeerMap>,
    /// 最後にサーバーに送ったエンドポイント（つなぎ直したら送り直す）
    sent_endpoints: Option<Vec<String>>,
    stats: HashMap<DeviceKey, PeerStat>,
    /// 解決したアドレス（host:port → 時刻, アドレス）
    resolved: HashMap<String, (Instant, Vec<Ipv4Addr>)>,
    /// 待たずにコントロールをつなぎ直す（鍵を替えた）
    reconnect_now: bool,
    claims_rx: watch::Receiver<u64>,
}

/// サーバーの動きを始める. 止めるときはタスクを abort する（TUN も消える）
pub async fn run(ctx: ServerCtx, mut cmd_rx: mpsc::Receiver<ServerCmd>) {
    // 状態ファイルの URL も確かめる（平文の http にトークンを送らない）
    if let Err(e) = urls::server_url(&ctx.entry.url, ctx.entry.allow_http()) {
        ctx.fail(e);
        return;
    }
    let Some(secret) = key::secret_from_b64(&ctx.entry.private_key) else {
        ctx.fail("状態ファイルの端末の鍵が正しくありません".into());
        return;
    };
    let public = key::encode(&key::public_of(&secret));
    let (dev, relay_rx) = match start_device(&ctx.entry.url, secret).await {
        Ok(d) => d,
        Err(e) => {
            ctx.fail(format!("WireGuard を始められません: {e}"));
            return;
        }
    };
    tracing::info!("{}: WireGuard の UDP は {}", ctx.entry.url, dev.local_addr());
    let claims_rx = ctx.claims.subscribe();
    let mut rt = Runtime {
        pending_key: ctx.entry.pending_private_key.clone(),
        ctx,
        dev,
        public,
        trying_pending: None,
        relay_rx,
        relay: None,
        nets: HashMap::new(),
        peer_map: None,
        sent_endpoints: None,
        stats: HashMap::new(),
        resolved: HashMap::new(),
        reconnect_now: false,
        claims_rx,
    };
    let url = rt.ctx.entry.url.clone();
    let control = urls::ws_url(&url, "/api/control");
    let mut backoff = ws::Backoff::default();
    loop {
        rt.ctx.set(|s| s.state = ServerState::Connecting);
        match ws::connect(&control, &rt.ctx.entry.token).await {
            Ok(w) => {
                tracing::info!("{url}: コントロールにつなぎました");
                backoff.reset();
                rt.ctx.set(|s| {
                    s.state = ServerState::Connected;
                    s.message = None;
                });
                let end = rt.session(w, &mut cmd_rx).await;
                tracing::warn!("{url}: {}", end.reason);
                rt.ctx.set(|s| s.message = Some(end.reason.clone()));
                rt.after_session(&end).await;
            }
            Err(e) => {
                tracing::warn!("{url}: コントロールにつなげません: {e:#}");
                rt.ctx.set(|s| s.message = Some(format!("つなげません: {e:#}")));
            }
        }
        // 鍵を替えたときは、待たずにつなぎ直す
        if std::mem::take(&mut rt.reconnect_now) {
            continue;
        }
        // 待つ間も、ネットワークの切り替えは受け付ける（TUN と WireGuard はそのまま動かす）
        if !rt.wait(backoff.next(), &mut cmd_rx).await {
            return;
        }
    }
}

/// 前にこのサーバーが決まったポートを使っていたか（そのときだけ、前のソケットが閉じるのを待つ）
static USED_PORT: StdMutex<Option<HashSet<String>>> = StdMutex::new(None);

async fn start_device(url: &str, secret: key::StaticSecret) -> std::io::Result<(Device, RelayRx)> {
    let used_before = lock(&USED_PORT).get_or_insert_with(HashSet::new).contains(url);
    let sock = bind_udp(WG_PORT, if used_before { BIND_WAIT } else { Duration::ZERO }).await?;
    if sock.local_addr()?.port() == WG_PORT {
        lock(&USED_PORT).get_or_insert_with(HashSet::new).insert(url.to_string());
    }
    let (relay_tx, relay_rx) = mpsc::channel(1024);
    let cfg = DeviceConfig { private_key: secret, timers: PathTimers::default(), keepalive: Some(KEEPALIVE_SECS) };
    let dev = Device::spawn(cfg, sock, relay_tx)?;
    Ok((dev, Arc::new(Mutex::new(relay_rx))))
}

impl Runtime {
    /// 待つ. 命令とネットワークの取り合いの変化は受け付ける. 止めるなら false
    async fn wait(&mut self, d: Duration, cmd_rx: &mut mpsc::Receiver<ServerCmd>) -> bool {
        let wait = tokio::time::sleep(d);
        tokio::pin!(wait);
        loop {
            tokio::select! {
                _ = &mut wait => return true,
                c = cmd_rx.recv() => match c {
                    Some(c) => if self.on_cmd(c).await {
                        self.reconnect_now = false;
                        return true;
                    },
                    None => return false,
                },
                Ok(()) = self.claims_rx.changed() => self.reconcile().await,
            }
        }
    }

    /// コントロールの接続 1 本分
    async fn session(&mut self, mut w: ws::Ws, cmd_rx: &mut mpsc::Receiver<ServerCmd>) -> End {
        let hello = ClientMessage::Hello { version: stiti_proto::VERSION.into(), device_key: self.public.clone() };
        if let Err(e) = send(&mut w, &hello).await {
            return End::of(format!("hello を送れません: {e}"));
        }
        self.sent_endpoints = None;
        let (ep_tx, mut ep_rx) = mpsc::channel::<Vec<String>>(4);
        let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_INTERVAL, PING_INTERVAL);
        let mut discover = tokio::time::interval(DISCOVER_INTERVAL);
        let mut stats = tokio::time::interval(STATS_INTERVAL);
        let mut last_rx = Instant::now();
        loop {
            tokio::select! {
                m = w.next() => {
                    last_rx = Instant::now();
                    if let Err(end) = self.on_message(m, &ep_tx).await {
                        return end;
                    }
                }
                _ = ping.tick() => {
                    if last_rx.elapsed() > READ_TIMEOUT {
                        return End::of("サーバーから応答がありません");
                    }
                    if let Err(e) = send(&mut w, &ClientMessage::Ping).await {
                        return End::of(format!("ping を送れません: {e}"));
                    }
                }
                _ = discover.tick() => self.spawn_discover(&ep_tx),
                Some(eps) = ep_rx.recv() => {
                    if let Err(e) = self.send_endpoints(&mut w, eps).await {
                        return End::of(format!("エンドポイントを送れません: {e}"));
                    }
                }
                _ = stats.tick() => self.refresh_stats().await,
                Ok(()) = self.claims_rx.changed() => self.reconcile().await,
                c = cmd_rx.recv() => match c {
                    Some(c) => if self.on_cmd(c).await {
                        return End::of("端末の鍵を取り替えたので、つなぎ直します");
                    },
                    None => return End::of("止めました"),
                },
            }
        }
    }

    /// 接続が終わった後: 鍵が違うと言われたら、取り替えの途中の鍵で試し直す（だめなら元に戻す）
    async fn after_session(&mut self, end: &End) {
        if !end.key_mismatch {
            return;
        }
        if let Some(old) = self.trying_pending.take() {
            tracing::warn!("{}: 取り替えの途中の鍵も受け入れられませんでした", old.url);
            self.pending_key = None;
            self.use_key(old).await;
            return;
        }
        if let Some(p) = self.pending_key.clone() {
            tracing::info!("{}: 取り替えの途中の鍵で試し直します", self.ctx.entry.url);
            let mut next = self.ctx.entry.clone();
            next.private_key = p;
            next.pending_private_key = None;
            self.trying_pending = Some(self.ctx.entry.clone());
            self.use_key(next).await;
            self.reconnect_now = true;
        }
    }

    /// サーバーからのメッセージ. 接続を終えるときは Err
    async fn on_message(
        &mut self,
        m: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>,
        ep_tx: &mpsc::Sender<Vec<String>>,
    ) -> Result<(), End> {
        match m {
            Some(Ok(Message::Text(t))) => match serde_json::from_str::<ServerMessage>(t.as_str()) {
                Ok(ServerMessage::PeerMap(n)) => {
                    self.key_accepted();
                    let stun_changed = self.stun_servers() != stun_of(&n);
                    self.peer_map = Some(n);
                    self.reconcile().await;
                    if stun_changed {
                        self.spawn_discover(ep_tx);
                    }
                    Ok(())
                }
                Ok(ServerMessage::Pong) => Ok(()),
                Ok(ServerMessage::Error { code, message }) if code == KEY_MISMATCH => Err(End {
                    reason: format!(
                        "端末の鍵がサーバーの記録と違います（{code}）. stiti login でログインし直してください: {message}"
                    ),
                    key_mismatch: true,
                }),
                Ok(ServerMessage::Error { code, message }) => {
                    Err(End::of(format!("サーバーのエラー: {message}（{code}）")))
                }
                Err(e) => {
                    tracing::debug!("分からないメッセージ: {e}");
                    Ok(())
                }
            },
            Some(Ok(Message::Close(Some(f)))) if !f.reason.is_empty() => {
                Err(End::of(format!("サーバーが接続を閉じました: {}", f.reason)))
            }
            Some(Ok(Message::Close(_))) => Err(End::of("サーバーが接続を閉じました")),
            None => Err(End::of("サーバーとの接続が切れました")),
            Some(Ok(_)) => Ok(()),
            Some(Err(e)) => Err(End::of(format!("サーバーとの接続が切れました: {e}"))),
        }
    }

    /// 相手の一覧が届いた = 今の鍵が受け入れられた. pending の鍵で試していたなら、それを正式にする
    fn key_accepted(&mut self) {
        if self.trying_pending.take().is_some() {
            tracing::info!("{}: 取り替えの途中の鍵が使えました", self.ctx.entry.url);
            self.pending_key = None;
            let _ = self.ctx.events.send(ServerEvent::KeyPromoted {
                url: self.ctx.entry.url.clone(),
                private_key: self.ctx.entry.private_key.clone(),
            });
        }
    }

    /// 変わっていればエンドポイントを送る
    async fn send_endpoints(&mut self, w: &mut ws::Ws, eps: Vec<String>) -> anyhow::Result<()> {
        if self.sent_endpoints.as_ref() == Some(&eps) {
            return Ok(());
        }
        tracing::info!("{}: エンドポイント {eps:?}", self.ctx.entry.url);
        send(w, &ClientMessage::Endpoints { endpoints: eps.clone() }).await?;
        self.ctx.set(|s| s.endpoints = eps.clone());
        self.sent_endpoints = Some(eps);
        Ok(())
    }

    /// 命令を扱う. コントロールをすぐにつなぎ直すときは true
    async fn on_cmd(&mut self, c: ServerCmd) -> bool {
        match c {
            ServerCmd::SetEnabled(id, on) => {
                self.ctx.entry.networks.insert(id, on);
                self.reconcile().await;
                false
            }
            ServerCmd::Rekey(entry) => {
                self.pending_key = None;
                self.trying_pending = None;
                self.use_key(*entry).await;
                self.reconnect_now = true;
                true
            }
            ServerCmd::SetPendingKey(k) => {
                self.pending_key = k;
                false
            }
            ServerCmd::SetAllowed(global, server) => {
                self.ctx.global_allowed = global;
                self.ctx.entry.allowed_cidrs = server;
                self.reconcile().await;
                false
            }
        }
    }

    /// 鍵を替える. WireGuard は同じソケットのまま鍵を替え、中継は新しい鍵でつなぎ直す
    async fn use_key(&mut self, entry: ServerEntry) {
        let Some(secret) = key::secret_from_b64(&entry.private_key) else {
            tracing::error!("{}: 端末の鍵が読めません", entry.url);
            return;
        };
        self.public = key::encode(&key::public_of(&secret));
        self.dev.set_private_key(secret).await;
        self.ctx.entry = entry;
        // 中継は鍵が変わると切られるので、次の相手の一覧でつなぎ直す
        self.relay = None;
        let public = self.public.clone();
        self.ctx.set(|s| s.device_key = public);
    }

    fn stun_servers(&self) -> Vec<String> {
        self.peer_map.as_ref().map(stun_of).unwrap_or_default()
    }

    /// エンドポイント（STUN で調べた外のアドレスと、手元のインターフェースのアドレス）を調べる
    fn spawn_discover(&self, tx: &mpsc::Sender<Vec<String>>) {
        let dev = self.dev.clone();
        let stun = self.stun_servers();
        // ほかのサーバーの分も含め、仮想のネットワークのアドレスは知らせない
        let exclude = self.ctx.claims.all_cidrs();
        let ifaces = tunnel::our_interfaces();
        let tx = tx.clone();
        tokio::spawn(async move {
            let eps = endpoints::discover(&dev, &stun, &exclude, &ifaces).await;
            let _ = tx.send(eps).await;
        });
    }

    /// 相手の一覧とネットワークの使う・使わないから、中継・TUN・WireGuard の設定をそろえる
    async fn reconcile(&mut self) {
        let Some(pm) = self.peer_map.take() else { return };
        self.update_relay(&pm);
        let policy = self.policy(&pm).await;
        let (wants, mut statuses) = self.plan(&pm, &policy);
        let url = self.ctx.entry.url.clone();
        let claims: Vec<Claim> = wants
            .iter()
            .map(|w| Claim { server: url.clone(), network: w.id.clone(), name: w.name.clone(), cidr: w.cidr })
            .collect();
        self.ctx.claims.set_wants(&url, claims);
        let mut granted = Vec::new();
        for w in wants {
            match self.ctx.claims.decide(&url, &w.id) {
                Ok(()) => granted.push(w),
                Err(r) => set_reason(&mut statuses, &w.id, r),
            }
        }
        self.apply(granted, &mut statuses).await;
        self.stats = self.dev.peers().await.into_iter().map(|p| (p.key, p)).collect();
        fill_peers(&mut statuses, &pm, &self.stats);
        self.ctx.set(|s| {
            if !pm.me.device_id.is_empty() {
                s.device_id = Some(pm.me.device_id.clone());
            }
            s.device_name = pm.me.name.clone();
            s.user = pm.me.user.clone();
            s.networks = statuses;
        });
        self.peer_map = Some(pm);
    }

    /// 中継: URL が変わったらつなぎ直す. トークンを送るので、URL は確かめてから使う
    fn update_relay(&mut self, pm: &PeerMap) {
        let Some(raw) = pm.relay.as_ref().map(|d| d.url.as_str()).filter(|u| !u.is_empty()) else {
            self.relay = None;
            return;
        };
        if self.relay.as_ref().is_some_and(|r| r.0 == raw) {
            return;
        }
        // 前の中継を止めてから入れ替える（出口のロックを渡すため）
        self.relay = None;
        let e = &self.ctx.entry;
        match urls::relay_url(raw, &e.url, e.allow_http()) {
            Ok(u) => {
                let task = tokio::spawn(relay::run(u, e.token.clone(), self.dev.clone(), self.relay_rx.clone()));
                self.relay = Some((raw.to_string(), AbortOnDrop::new(task)));
            }
            Err(m) => {
                tracing::warn!("{}: {m}", e.url);
                self.ctx.set(|s| s.message = Some(m));
            }
        }
    }

    /// ネットワークを確かめる決まり（受け入れる範囲・手元のネットワーク・つなぐ相手のアドレス）
    async fn policy(&mut self, pm: &PeerMap) -> Policy {
        let mut targets: Vec<(String, String)> = Vec::new();
        let host_port = |u: &str| {
            url::Url::parse(u).ok().and_then(|u| Some(format!("{}:{}", u.host_str()?, u.port_or_known_default()?)))
        };
        if let Some(h) = host_port(&self.ctx.entry.url) {
            targets.push(("サーバー".into(), h));
        }
        if let Some(h) = pm.relay.as_ref().and_then(|r| host_port(&r.url)) {
            targets.push(("中継".into(), h));
        }
        for s in stun_of(pm).into_iter().take(MAX_STUN) {
            targets.push(("STUN".into(), s));
        }
        let mut guard = Vec::new();
        for (what, hp) in targets {
            for ip in self.resolve(&hp).await {
                guard.push((format!("{what} {hp}"), ip));
            }
        }
        Policy {
            allowed: cidr_policy::allowed(&self.ctx.global_allowed, &self.ctx.entry.allowed_cidrs),
            local: cidr_policy::local_networks(&tunnel::our_interfaces()),
            guard,
        }
    }

    /// `host:port` を IPv4 に解決する（しばらく覚えておく）
    async fn resolve(&mut self, host_port: &str) -> Vec<Ipv4Addr> {
        if let Some((at, ips)) = self.resolved.get(host_port)
            && at.elapsed() < RESOLVE_TTL
        {
            return ips.clone();
        }
        let ips: Vec<Ipv4Addr> = endpoints::resolve_v4(host_port)
            .await
            .into_iter()
            .filter_map(|a| match a.ip() {
                IpAddr::V4(v) => Some(v),
                IpAddr::V6(_) => None,
            })
            .collect();
        self.resolved.retain(|_, (at, _)| at.elapsed() < RESOLVE_TTL);
        self.resolved.insert(host_port.to_string(), (Instant::now(), ips.clone()));
        ips
    }

    /// 使うネットワークを決める（使う・使わない、サーバーから来た CIDR・仮想 IP の確かめ）. すべての status も返す
    fn plan(&self, pm: &PeerMap, policy: &Policy) -> (Vec<Want>, Vec<NetworkStatus>) {
        let mut want = Vec::new();
        let mut statuses = Vec::new();
        for n in &pm.networks {
            let enabled = self.ctx.entry.network_enabled(&n.id);
            let mut st = NetworkStatus {
                id: n.id.clone(),
                name: n.name.clone(),
                cidr: n.cidr.clone(),
                address: n.address.clone(),
                enabled,
                ..Default::default()
            };
            if enabled {
                match policy.check(&n.cidr, &n.address) {
                    Ok((cidr, address)) => {
                        let mut exclude = self.ctx.claims.all_cidrs();
                        exclude.push(cidr);
                        want.push(want_of(n, cidr, address, &exclude))
                    }
                    Err(r) => {
                        tracing::warn!("{}: ネットワーク「{}」を使いません: {r}", self.ctx.entry.url, n.name);
                        st.reason = Some(r);
                    }
                }
            }
            statuses.push(st);
        }
        (want, statuses)
    }

    /// TUN を作り・外し、WireGuard に渡す
    async fn apply(&mut self, want: Vec<Want>, statuses: &mut [NetworkStatus]) {
        let url = self.ctx.entry.url.clone();
        // 要らなくなった・アドレスが変わった TUN を先に外す（同じアドレスの TUN を二重に作らない）
        let keep: HashSet<&str> = want
            .iter()
            .filter(|w| self.nets.get(&w.id).is_some_and(|(t, _)| t.address == w.address && t.cidr == w.cidr))
            .map(|w| w.id.as_str())
            .collect();
        let before = self.nets.len();
        self.nets.retain(|id, _| keep.contains(id.as_str()));
        if self.nets.len() != before {
            self.dev.set_networks(self.configs()).await;
        }
        for w in want {
            let tun = match self.nets.get(&w.id) {
                Some((t, _)) => t.clone(),
                None => match tunnel::create(w.address, w.cidr) {
                    Ok(t) => Arc::new(t),
                    Err(e) => {
                        tracing::warn!("{url}: ネットワーク「{}」: {e:#}", w.name);
                        set_reason(statuses, &w.id, format!("{e:#}"));
                        continue;
                    }
                },
            };
            if let Some(st) = statuses.iter_mut().find(|s| s.id == w.id) {
                st.active = true;
                st.interface = Some(tun.name.clone());
            }
            self.ctx.claims.mark_active(&url, &w.id);
            let cfg = NetworkConfig {
                id: w.id.clone(),
                tun: tun.clone(),
                address: w.address,
                broadcast: w.cidr.broadcast(),
                peers: w.peers,
            };
            self.nets.insert(w.id, (tun, cfg));
        }
        self.dev.set_networks(self.configs()).await;
    }

    fn configs(&self) -> Vec<NetworkConfig> {
        self.nets.values().map(|(_, c)| c.clone()).collect()
    }

    /// 相手の経路（直接/中継）と通信量を status に映す. 配る（watch に知らせる）のは、経路・ハンドシェイクの有無が変わったときだけ.
    /// 通信量だけの変化は status の要求で読まれる
    async fn refresh_stats(&mut self) {
        self.stats = self.dev.peers().await.into_iter().map(|p| (p.key, p)).collect();
        let Some(pm) = &self.peer_map else { return };
        let mut next = lock(&self.ctx.status).networks.clone();
        fill_peers(&mut next, pm, &self.stats);
        let changed = {
            let mut s = lock(&self.ctx.status);
            let changed = !same_routes(&s.networks, &next);
            s.networks = next;
            changed
        };
        if changed {
            let _ = self.ctx.notify.send(());
        }
    }
}

fn want_of(n: &Network, cidr: Cidr, address: Ipv4Addr, exclude: &[Cidr]) -> Want {
    Want {
        id: n.id.clone(),
        name: n.name.clone(),
        address,
        cidr,
        peers: peer_configs(&n.peers, cidr, address, exclude),
    }
}

fn set_reason(statuses: &mut [NetworkStatus], id: &str, reason: String) {
    if let Some(st) = statuses.iter_mut().find(|s| s.id == id) {
        st.reason = Some(reason);
    }
}

/// status の相手の一覧を、サーバーから届いた相手の一覧と WireGuard の状態から作る
fn fill_peers(statuses: &mut [NetworkStatus], pm: &PeerMap, stats: &HashMap<DeviceKey, PeerStat>) {
    for st in statuses {
        if let Some(n) = pm.networks.iter().find(|n| n.id == st.id) {
            st.peers = n.peers.iter().map(|p| peer_status(p, stats)).collect();
        }
    }
}

/// 配り直すほどの違いがあるか（経路・相手のアドレス・オンライン・ハンドシェイクの有無）. 通信量・秒数だけの違いは見ない
fn same_routes(a: &[NetworkStatus], b: &[NetworkStatus]) -> bool {
    let key = |n: &[NetworkStatus]| -> Vec<(Route, Option<String>, bool, bool)> {
        n.iter()
            .flat_map(|s| &s.peers)
            .map(|p| (p.route, p.endpoint.clone(), p.online, p.handshake_secs.is_some()))
            .collect()
    };
    key(a) == key(b)
}

async fn send(w: &mut ws::Ws, m: &ClientMessage) -> anyhow::Result<()> {
    w.send(Message::text(serde_json::to_string(m)?)).await?;
    Ok(())
}

fn stun_of(n: &PeerMap) -> Vec<String> {
    n.relay.as_ref().map(|d| d.stun.iter().take(MAX_STUN).cloned().collect()).unwrap_or_default()
}

/// 相手の一覧にある相手を WireGuard の設定にする. 鍵・アドレスが読めない相手、CIDR の端末のアドレスでないもの、
/// 自分の仮想 IP と同じもの、同じネットワークの中で仮想 IP が重なるもの（どちらも）は除く.
/// エンドポイントからは、仮想のネットワークの中（`exclude`）を除く
fn peer_configs(peers: &[Peer], cidr: Cidr, own: Ipv4Addr, exclude: &[Cidr]) -> Vec<PeerConfig> {
    let parsed: Vec<(&Peer, Ipv4Addr)> = peers.iter().filter_map(|p| Some((p, p.address.parse().ok()?))).collect();
    let mut count: HashMap<Ipv4Addr, usize> = HashMap::new();
    for (_, a) in &parsed {
        *count.entry(*a).or_default() += 1;
    }
    parsed
        .into_iter()
        .filter_map(|(p, address)| {
            let key = key::decode(&p.device_key)?;
            let why = if !cidr.is_host(address) {
                Some("CIDR の端末のアドレスでない")
            } else if address == own {
                Some("自分の仮想 IP と同じ")
            } else if count[&address] > 1 {
                Some("ほかの相手と重なっている")
            } else {
                None
            };
            if let Some(why) = why {
                tracing::warn!("相手 {} の仮想 IP {address} は{why}ので使いません", p.name);
                return None;
            }
            Some(PeerConfig { key, address, endpoints: endpoints::peer_endpoints(&p.endpoints, exclude) })
        })
        .collect()
}

fn peer_status(p: &Peer, stats: &HashMap<DeviceKey, PeerStat>) -> PeerStatus {
    let st = key::decode(&p.device_key).and_then(|k| stats.get(&k));
    PeerStatus {
        device_id: p.device_id.clone(),
        name: p.name.clone(),
        user: p.user.clone(),
        os: p.os.clone(),
        address: p.address.clone(),
        online: p.online,
        route: st.map(|s| s.route).unwrap_or(Route::None),
        endpoint: st.and_then(|s| s.endpoint).map(|e| e.to_string()),
        handshake_secs: st.and_then(|s| s.handshake_secs),
        tx_bytes: st.map(|s| s.tx_bytes).unwrap_or(0),
        rx_bytes: st.map(|s| s.rx_bytes).unwrap_or(0),
        last_seen: p.last_seen.clone(),
    }
}

/// UDP のソケットを `port` で作る. 使われていれば `wait` の間待ってみて（前のソケットが閉じるのを待つ）、
/// それでも使えなければ空いているポートにする（厳しいファイアウォールでは決まったポートしか開けないため、なるべく保つ）
async fn bind_udp(port: u16, wait: Duration) -> std::io::Result<UdpSocket> {
    let deadline = Instant::now() + wait;
    loop {
        match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(s) => return Ok(s),
            Err(e) if e.kind() == std::io::ErrorKind::AddrInUse && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            Err(e) => {
                tracing::warn!("UDP のポート {port} を使えないので、空いているポートにします: {e}");
                return UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bind_waits_for_same_port() {
        // 前のソケットが少しあとで閉じても、同じポートを使う
        let old = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
        let port = old.local_addr().unwrap().port();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            drop(old);
        });
        let s = bind_udp(port, Duration::from_secs(3)).await.unwrap();
        assert_eq!(s.local_addr().unwrap().port(), port);
        // 空かなければ、ほかのポートにする
        let busy = bind_udp(port, Duration::from_millis(200)).await.unwrap();
        assert_ne!(busy.local_addr().unwrap().port(), port);
    }

    #[test]
    fn peers_from_peer_map_are_checked() {
        let cidr: Cidr = "100.80.1.0/24".parse().unwrap();
        let k = key::encode(&[7; 32]);
        let peer = |addr: &str| Peer {
            device_id: "d".into(),
            device_key: k.clone(),
            address: addr.into(),
            endpoints: vec!["198.51.100.7:51820".into(), "127.0.0.1:51820".into()],
            ..Default::default()
        };
        let own = Ipv4Addr::new(100, 80, 1, 2);
        let peers = [
            peer("100.80.1.3"),
            peer("100.80.2.3"),
            peer("100.80.1.255"),
            peer("100.80.1.2"),
            peer("100.80.1.7"),
            peer("100.80.1.7"),
        ];
        let got = peer_configs(&peers, cidr, own, &[cidr]);
        assert_eq!(got.len(), 1, "CIDR の外・ブロードキャスト・自分と同じ・重なるものは除く");
        assert_eq!(got[0].address, Ipv4Addr::new(100, 80, 1, 3));
        assert_eq!(got[0].endpoints, vec!["198.51.100.7:51820".parse().unwrap()], "ループバックは除く");
    }

    #[test]
    fn routes_change_detection() {
        let st = |route, secs| NetworkStatus {
            peers: vec![PeerStatus { route, handshake_secs: secs, tx_bytes: secs.unwrap_or(0), ..Default::default() }],
            ..Default::default()
        };
        assert!(
            same_routes(&[st(Route::Direct, Some(1))], &[st(Route::Direct, Some(5))]),
            "秒数・通信量だけなら配らない"
        );
        assert!(!same_routes(&[st(Route::Direct, Some(1))], &[st(Route::Relay, Some(1))]));
        assert!(!same_routes(&[st(Route::Relay, None)], &[st(Route::Relay, Some(1))]));
    }
}
