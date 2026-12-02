//! ローカルの API（Unix ドメインソケット / Windows の名前付きパイプ）. 1 行に JSON を 1 つ.
//!
//! 使えるのは root と、グループ stiti（macOS で stiti がなければ admin）だけ（Windows は SYSTEM・Administrators・stiti）.
//! 1 行は `MAX_REQUEST_LINE`（64KiB）まで、同時の接続は `MAX_CONNS` まで. 何も送らない・読まない接続は閉じる.

use crate::daemon::Daemon;
use std::sync::Arc;
use std::time::Duration;
use stiti_proto::ipc::{MAX_REQUEST_LINE, read_line};
use stiti_proto::local::{Request, Response};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Semaphore;

/// 同時に扱う接続の上限（root の接続は数えない. 詰まっても root は操作できる）
const MAX_CONNS: usize = 64;
/// そのうち watch（開きっぱなし）の上限
const MAX_WATCHES: usize = 32;
/// 要求を待つ時間（つないだまま何も送らない接続を閉じる. watch は除く）
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// 応答を書き終えるまでの時間（読まないまま詰まった相手を閉じる）
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

/// 接続の数の上限
#[derive(Clone)]
struct Limits {
    conns: Arc<Semaphore>,
    watches: Arc<Semaphore>,
}

impl Limits {
    fn new() -> Limits {
        Limits { conns: Arc::new(Semaphore::new(MAX_CONNS)), watches: Arc::new(Semaphore::new(MAX_WATCHES)) }
    }
}

/// 接続を受け付けたら、上限の中で扱う（`root` の接続は上限に数えない）
fn spawn_conn<R, W>(d: &Arc<Daemon>, limits: &Limits, root: bool, r: R, w: W)
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let permit = if root {
        None
    } else {
        match limits.conns.clone().try_acquire_owned() {
            Ok(p) => Some(p),
            Err(_) => {
                tracing::warn!("ローカルの API の接続が多すぎるので断りました");
                return;
            }
        }
    };
    let d = d.clone();
    let watches = (!root).then(|| limits.watches.clone());
    tokio::spawn(async move {
        serve_conn(d, watches, r, w).await;
        drop(permit);
    });
}

/// 1 本の接続を扱う. `watches` は watch の数の上限（root なら None）
async fn serve_conn<R, W>(d: Arc<Daemon>, watches: Option<Arc<Semaphore>>, r: R, mut w: W)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut r = BufReader::new(r);
    loop {
        let line = match tokio::time::timeout(IDLE_TIMEOUT, read_line(&mut r, MAX_REQUEST_LINE)).await {
            Err(_) | Ok(Ok(None)) => return,
            Ok(Ok(Some(l))) => l,
            Ok(Err(e)) => {
                // 長すぎる行などは、答えて閉じる（残りは読まない）
                let _ = write(&mut w, &Response::error(format!("{e}"))).await;
                return;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let res = match serde_json::from_str::<Request>(&line) {
            Ok(Request::Watch) => {
                let permit = match &watches {
                    Some(sem) => match sem.clone().try_acquire_owned() {
                        Ok(p) => Some(p),
                        Err(_) => {
                            let _ =
                                write(&mut w, &Response::error("watch が多すぎます. 画面を閉じてから試してください"))
                                    .await;
                            return;
                        }
                    },
                    None => None,
                };
                watch(&d, &mut r, &mut w).await;
                drop(permit);
                return;
            }
            Ok(req) => d.handle(req).await,
            Err(e) => Response::error(format!("要求が正しくありません: {e}")),
        };
        if write(&mut w, &res).await.is_err() {
            return;
        }
    }
}

/// 状態が変わるたびに status を送る（相手が閉じるまで）
async fn watch<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(d: &Daemon, r: &mut BufReader<R>, w: &mut W) {
    let mut rx = d.subscribe();
    loop {
        let st = rx.borrow_and_update().clone();
        if write(w, &Response::status(st)).await.is_err() {
            return;
        }
        tokio::select! {
            c = rx.changed() => if c.is_err() { return },
            // watch の後に届いた行は読み捨て、閉じられたら終える
            l = read_line(r, MAX_REQUEST_LINE) => if !matches!(l, Ok(Some(_))) { return },
        }
    }
}

async fn write<W: AsyncWrite + Unpin>(w: &mut W, res: &Response) -> std::io::Result<()> {
    let mut b = serde_json::to_vec(res).map_err(std::io::Error::other)?;
    b.push(b'\n');
    let fut = async {
        w.write_all(&b).await?;
        w.flush().await
    };
    tokio::time::timeout(WRITE_TIMEOUT, fut)
        .await
        .unwrap_or_else(|_| Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "相手が読みません")))
}

/// 待ち受ける（Unix）. ソケットは umask 077 で作られ（main.rs）、0660 とグループを付けてから受け付ける
#[cfg(unix)]
pub async fn listen(d: Arc<Daemon>, path: &str) -> anyhow::Result<()> {
    use anyhow::Context;
    use std::os::unix::fs::PermissionsExt;
    // 前の起動のソケットが残っていれば消す（動いているデーモンがいれば止める）
    if tokio::net::UnixStream::connect(path).await.is_ok() {
        anyhow::bail!("ほかの stitid が動いています（{path}）");
    }
    let _ = std::fs::remove_file(path);
    let l = tokio::net::UnixListener::bind(path).with_context(|| format!("ローカルの API を開けません: {path}"))?;
    match set_group(path) {
        Some(g) => {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o660))?;
            tracing::info!("ローカルの API: {path}（root とグループ {g}）");
        }
        None => {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
            tracing::warn!("ローカルの API: {path}（グループ stiti がないので root だけが使えます）");
        }
    }
    let limits = Limits::new();
    loop {
        // ファイル記述子が尽きたときなどは、少し待って続ける（デーモンごと止めない）
        let (s, _) = match l.accept().await {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!("ローカルの API: 接続を受け付けられません: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                continue;
            }
        };
        let root = s.peer_cred().is_ok_and(|c| c.uid() == 0);
        let (r, w) = s.into_split();
        spawn_conn(&d, &limits, root, r, w);
    }
}

/// ソケットのグループを決めて付ける. stiti を先に、macOS では管理者（admin）も使う.
/// staff は macOS のすべての利用者が入っているので使わない（ほかの利用者が VPN を操作できてしまう）
#[cfg(unix)]
fn set_group(path: &str) -> Option<&'static str> {
    let groups: &[&'static str] = if cfg!(target_os = "macos") { &["stiti", "admin"] } else { &["stiti"] };
    let cp = std::ffi::CString::new(path).ok()?;
    for &g in groups {
        let Ok(cg) = std::ffi::CString::new(g) else { continue };
        // SAFETY: どちらも NUL で終わる文字列. getgrnam の結果はすぐに読み、ほかのスレッドは getgrnam を呼ばない
        unsafe {
            let gr = libc::getgrnam(cg.as_ptr());
            if gr.is_null() {
                continue;
            }
            if libc::chown(cp.as_ptr(), u32::MAX, (*gr).gr_gid) == 0 {
                return Some(g);
            }
            tracing::warn!("ローカルの API のグループを {g} にできません（root で動かしてください）");
        }
    }
    None
}

/// 待ち受ける（Windows の名前付きパイプ）. SYSTEM・Administrators と、あればグループ stiti だけを許す DACL を
/// 明示して作る. ほかの機械からの接続は断る
#[cfg(windows)]
pub async fn listen(d: Arc<Daemon>, path: &str) -> anyhow::Result<()> {
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    let sd = stiti_proto::winsec::pipe_descriptor(crate::service::GROUP)?;
    let create = |first: bool| -> std::io::Result<NamedPipeServer> {
        let mut sa = sd.attributes();
        let mut o = ServerOptions::new();
        o.first_pipe_instance(first).reject_remote_clients(true);
        // SAFETY: sa は sd を指し、sd はこの関数より長く生きている
        unsafe { o.create_with_security_attributes_raw(path, &mut sa as *mut _ as *mut std::ffi::c_void) }
    };
    let mut server = create(true)?;
    tracing::info!("ローカルの API: {path}");
    let limits = Limits::new();
    loop {
        server.connect().await?;
        let conn = server;
        server = create(false)?;
        let (r, w) = tokio::io::split(conn);
        spawn_conn(&d, &limits, false, r, w);
    }
}
