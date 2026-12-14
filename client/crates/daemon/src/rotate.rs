//! 端末の鍵の取り替え（二段）:
//! 1. 新しい鍵を作り、`pendingPrivateKey` として状態ファイルに保存する
//! 2. サーバーに送る（`/api/device/rotate-key`）
//! 3. 送れたら `privateKey` と入れ替えて保存し、動いているサーバーの鍵を替える（ソケット・TUN はそのまま）
//!
//! サーバーが断ったら pending を消して、今の鍵で使い続ける. 届いたか分からない（つながらない）ときは pending を残し、
//! 起動したときにもう一度送る. コントロールが STITI-4001（鍵が違う）で閉じたときも、pending の鍵で試す（server.rs）.

use crate::api;
use crate::daemon::Daemon;
use crate::server::ServerCmd;
use anyhow::{Result, anyhow, bail};
use std::sync::Weak;
use std::time::Duration;
use stiti_proto::key;
use stiti_proto::local::now_secs;
use stiti_proto::urls;

impl Daemon {
    /// 端末の鍵を取り替える
    pub(crate) async fn rotate_key(&self, url: &str) -> Result<()> {
        let _one = self.rotating.lock().await;
        let new_key = key::secret_b64(&key::random().map_err(|e| anyhow!(e))?);
        self.set_pending(url, Some(new_key.clone())).await?;
        self.send_pending(url, &new_key).await
    }

    /// pending の鍵をサーバーに送り、受け入れられたら入れ替える
    async fn send_pending(&self, url: &str, new_key: &str) -> Result<()> {
        let entry = self.entry(url).await?;
        let api_url = urls::server_url(&entry.url, entry.allow_http()).map_err(|e| anyhow!(e))?;
        let public = key::public_b64(new_key).ok_or_else(|| anyhow!("新しい鍵が読めません"))?;
        match api::rotate_key(&api_url, &entry.token, &public).await {
            Ok(()) => self.promote(url, new_key, true).await,
            Err(e) if is_refusal(&e) => {
                // はっきり断られた（409 など）: 今の鍵で使い続ける
                self.set_pending(url, None).await?;
                Err(e)
            }
            Err(e) => {
                // 届いたか分からない（つながらない・5xx・408・429）: pending を残し、次につなぐとき（STITI-4001）と起動のときに試す
                Err(e.context("サーバーに受け入れられたか分からないので、新しい鍵を取っておき、あとで試します"))
            }
        }
    }

    /// 取り替えの途中の鍵を保存し、動いているサーバーに知らせる
    async fn set_pending(&self, url: &str, k: Option<String>) -> Result<()> {
        let k2 = k.clone();
        self.update_state(|s| {
            let e = s.server_mut(url).ok_or_else(|| anyhow!("登録していないサーバーです: {url}"))?;
            e.pending_private_key = k2;
            Ok(())
        })
        .await?;
        self.tell(url, ServerCmd::SetPendingKey(k)).await;
        Ok(())
    }

    /// 新しい鍵を正式にする（保存してから、`rekey` なら動いているサーバーの鍵を替える）
    pub(crate) async fn promote(&self, url: &str, new_key: &str, rekey: bool) -> Result<()> {
        let mut inner = self.inner.lock().await;
        let entry = self.update_locked(&mut inner, |s| {
            let e = s.server_mut(url).ok_or_else(|| anyhow!("取り替えの途中でサーバーから抜けました"))?;
            if e.private_key != new_key {
                e.private_key = new_key.to_string();
                e.key_created_at = Some(now_secs());
            }
            e.pending_private_key = None;
            Ok(e.clone())
        })?;
        tracing::info!("{url}: 端末の鍵を取り替えました（{}）", key::public_b64(new_key).unwrap_or_default());
        if rekey && Daemon::is_running(&inner, url) {
            drop(inner);
            // 同じ UDP のソケット・TUN のまま鍵を替え、コントロール・中継をつなぎ直す
            if !self.tell(url, ServerCmd::Rekey(Box::new(entry.clone()))).await {
                let mut inner = self.inner.lock().await;
                self.start_server(&mut inner, entry);
            }
        }
        Ok(())
    }

    pub(crate) async fn set_auto_rotate(&self, days: Option<u32>) -> Result<()> {
        if days == Some(0) {
            bail!("日数は 1 以上にしてください（取り替えないときは off）");
        }
        self.update_state(|s| {
            s.auto_rotate_days = days;
            Ok(())
        })
        .await
    }
}

/// 起動したとき: 取り替えの途中の鍵があれば、もう一度サーバーに送る（同じ鍵を送り直すのは安全）
pub async fn finish_pending(d: Weak<Daemon>) {
    let Some(d) = d.upgrade() else { return };
    let todo: Vec<(String, String)> = d
        .inner
        .lock()
        .await
        .state
        .servers
        .iter()
        .filter_map(|e| Some((e.url.clone(), e.pending_private_key.clone()?)))
        .collect();
    for (url, k) in todo {
        let _one = d.rotating.lock().await;
        // 待つ間に、ほかの取り替え（自動など）が済んでいるかもしれないので、読み直す
        let now = d.inner.lock().await.state.server(&url).and_then(|e| e.pending_private_key.clone());
        if now.as_deref() != Some(k.as_str()) {
            continue;
        }
        match d.send_pending(&url, &k).await {
            Ok(()) => d.publish().await,
            Err(e) => tracing::warn!("{url}: 取り替えの途中の鍵を送れませんでした: {e:#}"),
        }
    }
}

/// 鍵を自動で取り替える（設定があるときだけ. 1 時間ごとに確かめる）
pub async fn auto_rotate(d: Weak<Daemon>) {
    let mut tick = tokio::time::interval(Duration::from_secs(3600));
    loop {
        tick.tick().await;
        let Some(d) = d.upgrade() else { return };
        let due: Vec<String> = {
            let inner = d.inner.lock().await;
            let Some(days) = inner.state.auto_rotate_days.filter(|_| inner.state.up) else { continue };
            let now = now_secs();
            inner
                .state
                .servers
                .iter()
                .filter(|e| rotation_due(e.key_created_at, days, now))
                .map(|e| e.url.clone())
                .collect()
        };
        for url in due {
            match d.rotate_key(&url).await {
                Ok(()) => d.publish().await,
                Err(e) => tracing::warn!("{url}: 鍵を自動で取り替えられませんでした（あとで試し直します）: {e:#}"),
            }
        }
    }
}

/// サーバーがはっきり断ったか（4xx. ただし 408・429 は、あとで試せば通るかもしれないので含めない）
fn is_refusal(e: &anyhow::Error) -> bool {
    e.downcast_ref::<api::HttpError>()
        .is_some_and(|h| (400..500).contains(&h.status) && h.status != 408 && h.status != 429)
}

/// 鍵を取り替える時期か
fn rotation_due(created: Option<u64>, days: u32, now: u64) -> bool {
    created.is_some_and(|c| now.saturating_sub(c) >= u64::from(days) * 86400)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daemon::tests::daemon_with;
    use crate::state::{SECRET_KEY, SECRET_TOKEN, State, test_dir};
    use stiti_proto::local::Request;

    #[test]
    fn rotation_schedule() {
        let day = 86400;
        assert!(!rotation_due(None, 90, 100 * day));
        assert!(!rotation_due(Some(10 * day), 90, 99 * day));
        assert!(rotation_due(Some(10 * day), 90, 100 * day));
    }

    /// 偽のサーバー: rotate-key に `status` で答え、届いた本文を返す
    async fn fake_rotate_server(status: &'static str) -> (String, tokio::sync::mpsc::Receiver<String>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", l.local_addr().unwrap());
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let mut buf = vec![0u8; 8192];
                let mut n = 0;
                // ヘッダーと本文（小さい）を読み切る
                while let Ok(k) = s.read(&mut buf[n..]).await {
                    n += k;
                    let t = String::from_utf8_lossy(&buf[..n]).to_string();
                    if k == 0 || (t.contains("\r\n\r\n") && t.trim_end().ends_with('}')) {
                        break;
                    }
                }
                let t = String::from_utf8_lossy(&buf[..n]).to_string();
                assert!(t.starts_with("POST /api/device/rotate-key"), "{t}");
                assert!(t.contains(&format!("authorization: Bearer {SECRET_TOKEN}")), "{t}");
                let _ = tx.send(t.rsplit("\r\n\r\n").next().unwrap_or("").to_string()).await;
                let res = format!("HTTP/1.1 {status}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n");
                let _ = s.write_all(res.as_bytes()).await;
            }
        });
        (url, rx)
    }

    fn load(dir: &std::path::Path) -> State {
        State::load(&dir.join("state.json")).unwrap().0
    }

    #[tokio::test]
    async fn rotate_key_saves_new_key() {
        let dir = test_dir("rotate-ok");
        let (url, mut sent) = fake_rotate_server("204 No Content").await;
        let d = daemon_with(&url, &dir).await;
        let before = d.handle(Request::Status).await.status.unwrap().servers[0].device_key.clone();
        let r = d.handle(Request::RotateKey { server: url.clone() }).await;
        assert!(r.ok, "{r:?}");
        let after = r.status.unwrap().servers[0].clone();
        assert_ne!(after.device_key, before);
        // サーバーに送ったのは新しい公開鍵（秘密鍵ではない）
        let body = sent.recv().await.unwrap();
        assert!(body.contains(&after.device_key), "{body}");
        let st = load(&dir);
        assert_ne!(st.servers[0].private_key, SECRET_KEY);
        assert!(st.servers[0].pending_private_key.is_none(), "送れたら pending は消す");
        assert!(st.servers[0].key_created_at.is_some());
        assert!(!body.contains(&st.servers[0].private_key));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn rotate_key_refused_keeps_old_key() {
        let dir = test_dir("rotate-ng");
        let (url, _sent) = fake_rotate_server("409 Conflict").await;
        let d = daemon_with(&url, &dir).await;
        let r = d.handle(Request::RotateKey { server: url.clone() }).await;
        assert!(!r.ok);
        assert!(r.error.unwrap().contains("ほかの端末"));
        let st = load(&dir);
        assert_eq!(st.servers[0].private_key, SECRET_KEY, "断られたら前の鍵のまま");
        assert!(st.servers[0].pending_private_key.is_none());
        // 自動の取り替えの設定
        assert!(d.handle(Request::AutoRotate { days: Some(90) }).await.ok);
        assert_eq!(load(&dir).auto_rotate_days, Some(90));
        assert!(!d.handle(Request::AutoRotate { days: Some(0) }).await.ok);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn server_error_keeps_pending() {
        let dir = test_dir("rotate-5xx");
        let (url, _sent) = fake_rotate_server("503 Service Unavailable").await;
        let d = daemon_with(&url, &dir).await;
        assert!(!d.handle(Request::RotateKey { server: url.clone() }).await.ok);
        let st = load(&dir);
        assert!(st.servers[0].pending_private_key.is_some(), "5xx では pending を残す");
        assert_eq!(st.servers[0].private_key, SECRET_KEY);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn unreachable_keeps_pending_and_retries_on_start() {
        let dir = test_dir("rotate-pending");
        // つながらないサーバー（すぐ閉じたポート）
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let url = format!("http://127.0.0.1:{port}");
        let d = daemon_with(&url, &dir).await;
        let r = d.handle(Request::RotateKey { server: url.clone() }).await;
        assert!(!r.ok);
        let st = load(&dir);
        let pending = st.servers[0].pending_private_key.clone().expect("届いたか分からないので pending を残す");
        assert_eq!(st.servers[0].private_key, SECRET_KEY, "まだ入れ替えない");
        drop(d);
        // サーバーが戻って起動し直すと、pending の鍵を送り直して入れ替える
        let (url2, mut sent) = fake_rotate_server("204 No Content").await;
        let mut st = load(&dir);
        st.servers[0].url = url2;
        st.save(&dir.join("state.json")).unwrap();
        let _d = Daemon::start(dir.join("state.json")).await.unwrap();
        let body = tokio::time::timeout(Duration::from_secs(5), sent.recv()).await.unwrap().unwrap();
        assert!(body.contains(&key::public_b64(&pending).unwrap()));
        for _ in 0..50 {
            if load(&dir).servers[0].private_key == pending {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let st = load(&dir);
        assert_eq!(st.servers[0].private_key, pending);
        assert!(st.servers[0].pending_private_key.is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
