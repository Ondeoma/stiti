//! デーモンの中心: 状態ファイル・サーバーごとの動き・status の配信.
//! 登録（login）は `login.rs`、鍵の取り替えは `rotate.rs`.

use crate::api;
use crate::cidr_policy;
use crate::claims::Claims;
use crate::login::Pending;
use crate::server::{self, ServerCmd, ServerCtx, ServerEvent};
use crate::state::{ServerEntry, State};
use crate::util::{AbortOnDrop, lock};
use anyhow::{Result, anyhow, bail};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;
use stiti_proto::key;
use stiti_proto::local::{Request, Response, ServerState, ServerStatus, Status};
use stiti_proto::urls;
use tokio::sync::{Mutex, MutexGuard, mpsc, watch};

/// ネットワークの ID の長さと、使う・使わないを覚える数の上限
const MAX_NETWORK_ID: usize = 128;
const MAX_NETWORK_SETTINGS: usize = 1024;

pub struct Daemon {
    path: PathBuf,
    pub(crate) inner: Mutex<Inner>,
    status_tx: watch::Sender<Status>,
    notify: mpsc::UnboundedSender<()>,
    events: mpsc::UnboundedSender<ServerEvent>,
    pub(crate) claims: Arc<Claims>,
    /// 鍵の取り替えを 1 つずつ行う
    pub(crate) rotating: Mutex<()>,
    /// 登録の始まりを 1 つずつ行う（同時に来てもコードがずれないように）
    pub(crate) logging_in: Mutex<()>,
}

pub(crate) struct Inner {
    pub(crate) state: State,
    servers: BTreeMap<String, Running>,
    pub(crate) pending: BTreeMap<String, Pending>,
    /// デーモン全体の知らせ（状態ファイルが壊れていた、など）
    message: Option<String>,
    /// 登録済みのサーバーへのログインし直しが失敗した理由
    pub(crate) login_errors: BTreeMap<String, String>,
}

/// 動いているサーバー
struct Running {
    tx: mpsc::Sender<ServerCmd>,
    status: Arc<StdMutex<ServerStatus>>,
    _task: AbortOnDrop,
}

impl Daemon {
    /// 状態ファイルを読み、有効ならサーバーにつなぎ始める
    pub async fn start(path: PathBuf) -> Result<Arc<Daemon>> {
        // 状態のフォルダを先に確かめる（ほかの利用者が書き換えられる場所なら起動しない）
        if let Some(dir) = path.parent() {
            crate::state::prepare_dir(dir)?;
        }
        let (state, message) = State::load(&path)?;
        let (status_tx, _) = watch::channel(Status::default());
        let (notify, notify_rx) = mpsc::unbounded_channel();
        let (events, events_rx) = mpsc::unbounded_channel();
        let (sticky_tx, sticky_rx) = mpsc::unbounded_channel();
        let claims = Arc::new(Claims::new(&state.active_networks, Some(sticky_tx)));
        let d = Arc::new(Daemon {
            path,
            inner: Mutex::new(Inner {
                state,
                servers: BTreeMap::new(),
                pending: BTreeMap::new(),
                message,
                login_errors: BTreeMap::new(),
            }),
            status_tx,
            notify,
            events,
            claims,
            rotating: Mutex::new(()),
            logging_in: Mutex::new(()),
        });
        tokio::spawn(publisher(Arc::downgrade(&d), notify_rx));
        tokio::spawn(event_loop(Arc::downgrade(&d), events_rx, sticky_rx));
        {
            let mut inner = d.inner.lock().await;
            if inner.state.up {
                d.start_all(&mut inner);
            }
        }
        d.publish().await;
        tokio::spawn(crate::rotate::finish_pending(Arc::downgrade(&d)));
        tokio::spawn(crate::rotate::auto_rotate(Arc::downgrade(&d)));
        Ok(d)
    }

    pub fn subscribe(&self) -> watch::Receiver<Status> {
        self.status_tx.subscribe()
    }

    /// watch 以外の要求に答える
    pub async fn handle(self: &Arc<Self>, req: Request) -> Response {
        let r = match req {
            // 通信量は配らずに更新しているので、作り直してから返す
            Request::Status | Request::Watch => {
                self.publish().await;
                return Response::status(self.status_tx.borrow().clone());
            }
            Request::Login { url, allow_insecure_http } => {
                return self
                    .login(&url, allow_insecure_http)
                    .await
                    .unwrap_or_else(|e| Response::error(format!("{e:#}")));
            }
            Request::Logout { server } => self.logout(&server).await,
            Request::Up => self.set_up(true).await,
            Request::Down => self.set_up(false).await,
            Request::Network { server, id, enabled } => self.set_network(&server, &id, enabled).await,
            Request::RotateKey { server } => self.rotate_key(&urls::normalize(&server)).await,
            Request::AutoRotate { days } => self.set_auto_rotate(days).await,
            Request::AllowCidrs { server, cidrs } => self.set_allowed(server.as_deref(), cidrs).await,
        };
        match r {
            Ok(()) => {
                self.publish().await;
                Response::status(self.status_tx.borrow().clone())
            }
            Err(e) => Response::error(format!("{e:#}")),
        }
    }

    /// status を作り直して配る. トークン・秘密鍵は status の型に入れない
    pub(crate) async fn publish(&self) {
        let inner = self.inner.lock().await;
        let mut servers: Vec<ServerStatus> = inner.state.servers.iter().map(|e| inner.server_status(e)).collect();
        for (url, p) in &inner.pending {
            if inner.state.server(url).is_none() {
                servers.push(p.status(url));
            }
        }
        let st = Status {
            up: inner.state.up,
            version: stiti_proto::VERSION.to_string(),
            auto_rotate_days: inner.state.auto_rotate_days,
            allowed_cidrs: inner.state.allowed_cidrs.clone(),
            message: inner.message.clone(),
            servers,
        };
        self.status_tx.send_if_modified(|old| {
            if *old == st {
                false
            } else {
                *old = st;
                true
            }
        });
    }

    /// 状態を変えて保存する. 保存できなければ、メモリの状態も元に戻す
    pub(crate) async fn update_state<T>(&self, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let mut inner = self.inner.lock().await;
        self.update_locked(&mut inner, f)
    }

    pub(crate) fn update_locked<T>(&self, inner: &mut Inner, f: impl FnOnce(&mut State) -> Result<T>) -> Result<T> {
        let before = inner.state.clone();
        let r = f(&mut inner.state).and_then(|v| inner.state.save(&self.path).map(|()| v));
        if r.is_err() {
            inner.state = before;
        }
        r
    }

    /// 登録済みのサーバー
    pub(crate) async fn entry(&self, url: &str) -> Result<ServerEntry> {
        self.inner.lock().await.state.server(url).cloned().ok_or_else(|| anyhow!("登録していないサーバーです: {url}"))
    }

    /// 動いているサーバーに命令を送る. 動いていなければ false
    pub(crate) async fn tell(&self, url: &str, cmd: ServerCmd) -> bool {
        let tx = self.inner.lock().await.servers.get(url).map(|r| r.tx.clone());
        match tx {
            Some(tx) => tx.send(cmd).await.is_ok(),
            None => false,
        }
    }

    fn start_all(&self, inner: &mut Inner) {
        let entries: Vec<ServerEntry> = inner.state.servers.clone();
        for e in entries {
            self.start_server(inner, e);
        }
    }

    pub(crate) fn start_server(&self, inner: &mut Inner, entry: ServerEntry) {
        self.stop_server(inner, &entry.url);
        let url = entry.url.clone();
        let status = Arc::new(StdMutex::new(ServerStatus { state: ServerState::Connecting, ..Default::default() }));
        let (tx, rx) = mpsc::channel(16);
        let ctx = ServerCtx {
            entry,
            global_allowed: inner.state.allowed_cidrs.clone(),
            claims: self.claims.clone(),
            status: status.clone(),
            notify: self.notify.clone(),
            events: self.events.clone(),
        };
        let task = tokio::spawn(server::run(ctx, rx));
        inner.servers.insert(url, Running { tx, status, _task: AbortOnDrop::new(task) });
    }

    pub(crate) fn is_running(inner: &MutexGuard<'_, Inner>, url: &str) -> bool {
        inner.servers.contains_key(url)
    }

    fn stop_server(&self, inner: &mut Inner, url: &str) {
        if inner.servers.remove(url).is_some() {
            self.claims.withdraw(url);
        }
    }

    async fn set_up(&self, up: bool) -> Result<()> {
        let mut inner = self.inner.lock().await;
        self.update_locked(&mut inner, |s| {
            s.up = up;
            Ok(())
        })?;
        if up {
            if inner.servers.is_empty() {
                self.start_all(&mut inner);
            }
        } else {
            let urls: Vec<String> = inner.servers.keys().cloned().collect();
            for u in urls {
                self.stop_server(&mut inner, &u);
            }
        }
        Ok(())
    }

    async fn set_network(&self, server: &str, id: &str, enabled: bool) -> Result<()> {
        if id.is_empty() || id.len() > MAX_NETWORK_ID || id.chars().any(char::is_control) {
            bail!("ネットワークの ID が正しくありません");
        }
        let url = urls::normalize(server);
        self.update_state(|s| {
            let e = s.server_mut(&url).ok_or_else(|| anyhow!("登録していないサーバーです: {url}"))?;
            if !e.networks.contains_key(id) && e.networks.len() >= MAX_NETWORK_SETTINGS {
                bail!("ネットワークの設定が多すぎます");
            }
            e.networks.insert(id.to_string(), enabled);
            Ok(())
        })
        .await?;
        self.tell(&url, ServerCmd::SetEnabled(id.to_string(), enabled)).await;
        Ok(())
    }

    /// 受け入れる範囲を変える（全体か、サーバーごと）
    async fn set_allowed(&self, server: Option<&str>, cidrs: Vec<String>) -> Result<()> {
        let mut list = Vec::new();
        for c in &cidrs {
            list.push(cidr_policy::parse_allowed(c).map_err(|e| anyhow!(e))?.to_string());
        }
        let url = server.map(urls::normalize);
        let targets: Vec<(String, Vec<String>, Vec<String>)> = self
            .update_state(|s| {
                match &url {
                    Some(u) => {
                        s.server_mut(u).ok_or_else(|| anyhow!("登録していないサーバーです: {u}"))?.allowed_cidrs = list
                    }
                    None => s.allowed_cidrs = list,
                }
                Ok(s.servers
                    .iter()
                    .map(|e| (e.url.clone(), s.allowed_cidrs.clone(), e.allowed_cidrs.clone()))
                    .collect())
            })
            .await?;
        for (u, global, own) in targets {
            self.tell(&u, ServerCmd::SetAllowed(global, own)).await;
        }
        Ok(())
    }

    async fn logout(&self, server: &str) -> Result<()> {
        let url = urls::normalize(server);
        let mut inner = self.inner.lock().await;
        let was_pending = inner.pending.remove(&url).is_some();
        let Some(entry) = inner.state.server(&url).cloned() else {
            if was_pending {
                return Ok(());
            }
            bail!("登録していないサーバーです: {url}");
        };
        let claims = self.claims.clone();
        self.update_locked(&mut inner, |s| {
            s.servers.retain(|e| e.url != url);
            s.active_networks.retain(|a| a.server != url);
            Ok(())
        })?;
        self.stop_server(&mut inner, &url);
        claims.forget_server(&url);
        drop(inner);
        // サーバーから端末を消す（つながらなくても、手元からは消す. 平文の http にはトークンを送らない）
        let r = match urls::server_url(&entry.url, entry.allow_http()) {
            Ok(u) => api::logout(&u, &entry.token).await,
            Err(e) => Err(anyhow!(e)),
        };
        if let Err(e) = r {
            tracing::warn!("{url}: サーバーから端末を消せませんでした: {e:#}");
        }
        Ok(())
    }
}

impl Inner {
    fn server_status(&self, e: &ServerEntry) -> ServerStatus {
        let mut s = match self.servers.get(&e.url) {
            Some(r) => lock(&r.status).clone(),
            None => ServerStatus { state: ServerState::Stopped, ..Default::default() },
        };
        s.url = e.url.clone();
        s.name = e.name.clone();
        s.allow_insecure_http = e.allow_insecure_http;
        s.allowed_cidrs = e.allowed_cidrs.clone();
        s.device_key = key::public_b64(&e.private_key).unwrap_or_default();
        s.key_created_at = e.key_created_at;
        if s.device_id.is_none() {
            s.device_id = Some(e.device_id.clone());
        }
        if let Some(p) = self.pending.get(&e.url) {
            p.fill(&mut s);
        }
        s.login_error = self.login_errors.get(&e.url).cloned();
        s
    }
}

/// 変わったら status を作り直して配る（続けて変わったときはまとめる）
async fn publisher(d: std::sync::Weak<Daemon>, mut rx: mpsc::UnboundedReceiver<()>) {
    while rx.recv().await.is_some() {
        tokio::time::sleep(Duration::from_millis(50)).await;
        while rx.try_recv().is_ok() {}
        let Some(d) = d.upgrade() else { break };
        d.publish().await;
    }
}

/// サーバーの動き・CIDR の取り合いからの知らせを、状態ファイルに書く
async fn event_loop(
    d: std::sync::Weak<Daemon>,
    mut events: mpsc::UnboundedReceiver<ServerEvent>,
    mut sticky: mpsc::UnboundedReceiver<()>,
) {
    loop {
        tokio::select! {
            e = events.recv() => {
                let Some(e) = e else { return };
                let Some(d) = d.upgrade() else { return };
                match e {
                    ServerEvent::KeyPromoted { url, private_key } => {
                        if let Err(e) = d.promote(&url, &private_key, false).await {
                            tracing::error!("{url}: 新しい鍵を保存できません: {e:#}");
                        }
                    }
                }
            }
            s = sticky.recv() => {
                if s.is_none() { return }
                while sticky.try_recv().is_ok() {}
                let Some(d) = d.upgrade() else { return };
                let list = d.claims.active_list();
                if let Err(e) = d.update_state(|s| { s.active_networks = list; Ok(()) }).await {
                    tracing::warn!("使っているネットワークを保存できません: {e:#}");
                }
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::state::{SECRET_KEY, SECRET_TOKEN, sample_entry, test_dir};

    pub(crate) async fn daemon_with(url: &str, dir: &std::path::Path) -> Arc<Daemon> {
        let path = dir.join("state.json");
        let mut e = sample_entry();
        e.url = url.to_string();
        State { up: false, servers: vec![e], ..Default::default() }.save(&path).unwrap();
        Daemon::start(path).await.unwrap()
    }

    #[tokio::test]
    async fn status_has_no_secrets() {
        let dir = test_dir("daemon");
        let path = dir.join("state.json");
        let d = daemon_with("https://vpn.example.com", &dir).await;
        let r = d.handle(Request::Status).await;
        let j = serde_json::to_string(&r).unwrap();
        assert!(j.contains("https://vpn.example.com"), "{j}");
        assert!(!j.contains(SECRET_TOKEN) && !j.contains(SECRET_KEY), "status に秘密が出ている: {j}");
        // ネットワークの切り替えは状態ファイルに残る
        let r = d.handle(Request::Network { server: "vpn.example.com/".into(), id: "n1".into(), enabled: false }).await;
        assert!(r.ok, "{r:?}");
        assert!(!State::load(&path).unwrap().0.servers[0].network_enabled("n1"));
        // 受け入れる範囲: 使えない範囲は断る. 足したものは status と状態ファイルに出る
        let r = d.handle(Request::AllowCidrs { server: None, cidrs: vec!["127.0.0.0/8".into()] }).await;
        assert!(!r.ok);
        let r = d.handle(Request::AllowCidrs { server: None, cidrs: vec!["10.8.0.0/16".into()] }).await;
        assert_eq!(r.status.unwrap().allowed_cidrs, vec!["10.8.0.0/16"]);
        let r = d
            .handle(Request::AllowCidrs {
                server: Some("https://vpn.example.com".into()),
                cidrs: vec!["10.9.0.0/16".into()],
            })
            .await;
        assert_eq!(r.status.unwrap().servers[0].allowed_cidrs, vec!["10.9.0.0/16"]);
        assert_eq!(State::load(&path).unwrap().0.servers[0].allowed_cidrs, vec!["10.9.0.0/16"]);
        // 平文の http（localhost 以外）は断る
        let r = d.handle(Request::Login { url: "http://vpn.example.com".into(), allow_insecure_http: false }).await;
        assert!(!r.ok && r.error.unwrap().contains("http"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failed_save_restores_memory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("restore");
        let d = daemon_with("https://vpn.example.com", &dir).await;
        // 書けないようにする
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o500)).unwrap();
        let r = d.handle(Request::AutoRotate { days: Some(30) }).await;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        // root では書けてしまうので、そのときは確かめない
        if !r.ok {
            assert_eq!(d.inner.lock().await.state.auto_rotate_days, None, "保存できなければメモリも戻す");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }
}
