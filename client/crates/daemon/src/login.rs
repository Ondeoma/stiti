//! 端末の登録（login）: `/api/device/start` → 承認を待つ（`/api/device/token`）→ 状態ファイルに書く.

use crate::api;
use crate::daemon::Daemon;
use crate::state::ServerEntry;
use crate::util::{self, AbortOnDrop};
use anyhow::{Context, Result, anyhow, bail};
use std::sync::Arc;
use std::time::{Duration, Instant};
use stiti_proto::control::{StartRequest, StartResponse, TokenResponse};
use stiti_proto::key;
use stiti_proto::local::{Response, ServerState, ServerStatus, now_secs};
use stiti_proto::urls;

/// 承認を待っている登録
pub struct Pending {
    user_code: String,
    verify_url: String,
    /// 承認の URL がサーバーと違うオリジンのときの警告
    verify_url_warning: Option<String>,
    message: Option<String>,
    /// 承認を待っているタスク（None なら待ち終えた）
    task: Option<AbortOnDrop>,
}

impl Pending {
    fn response(&self) -> Response {
        Response {
            ok: true,
            verify_url: Some(self.verify_url.clone()),
            user_code: Some(self.user_code.clone()),
            verify_url_warning: self.verify_url_warning.clone(),
            ..Default::default()
        }
    }

    /// status に承認の URL を載せる
    pub fn fill(&self, s: &mut ServerStatus) {
        s.verify_url = Some(self.verify_url.clone());
        s.user_code = Some(self.user_code.clone());
        s.verify_url_warning = self.verify_url_warning.clone();
    }

    /// まだ登録していないサーバーの status
    pub fn status(&self, url: &str) -> ServerStatus {
        let mut s = ServerStatus {
            url: url.to_string(),
            state: ServerState::Pending,
            message: self.message.clone(),
            login_error: self.message.clone(),
            ..Default::default()
        };
        self.fill(&mut s);
        s
    }

    /// 待つタスクを止めずに手放す（自分のタスクの中から外すとき）
    fn detach(&mut self) {
        if let Some(t) = self.task.take() {
            t.detach();
        }
    }
}

/// 登録の待ちに要るもの
struct Login {
    url: String,
    device_code: String,
    /// 端末の鍵の秘密鍵（base64. 状態ファイルにだけ書く）
    secret: String,
    allow_insecure_http: bool,
    interval: Duration,
    deadline: Instant,
}

impl Daemon {
    /// 登録を始める. 承認を待つのは裏で行う. 同時に来たときは 1 つずつ（同じサーバーなら同じコードを返す）
    pub(crate) async fn login(self: &Arc<Self>, raw: &str, allow_insecure_http: bool) -> Result<Response> {
        let allow = allow_insecure_http || urls::allow_http_env();
        let url = urls::server_url(raw, allow).map_err(|e| anyhow!(e))?;
        let _one = self.logging_in.lock().await;
        self.inner.lock().await.login_errors.remove(&url);
        if let Some(p) = self.inner.lock().await.pending.get(&url).filter(|p| p.task.is_some()) {
            return Ok(p.response());
        }
        let secret = self.node_secret(&url).await?;
        let public = key::public_b64(&secret).context("端末の鍵が正しくありません")?;
        let req = StartRequest { name: util::hostname(), os: util::os_name().into(), device_key: public };
        let start = api::start(&url, &req).await?;
        let pending = check_start(&start, &url)?;
        let login = Login {
            url: url.clone(),
            device_code: start.device_code,
            secret,
            allow_insecure_http,
            interval: Duration::from_secs(start.interval.clamp(1, 30)),
            deadline: Instant::now() + Duration::from_secs(start.expires_in.clamp(10, 3600)),
        };
        let d = self.clone();
        let task = tokio::spawn(async move { d.poll_token(login).await });
        let res = pending.response();
        self.inner.lock().await.pending.insert(url.clone(), Pending { task: Some(AbortOnDrop::new(task)), ..pending });
        self.publish().await;
        // 確認用のコードはログに出さない（ログを読める人が先に承認すると、端末をその人のアカウントに付けられる）
        tracing::info!("{url}: 登録を始めました");
        Ok(res)
    }

    /// 同じサーバーに登録し直すときは、同じ端末の鍵を使う.
    /// サーバーは同じ鍵の端末がすでにあれば承認を断る（STITI-3008）ので、登録し直すのは、サーバーの端末の一覧で消した後
    /// （消された端末のトークンは使えなくなる）
    async fn node_secret(&self, url: &str) -> Result<String> {
        if let Some(e) = self.inner.lock().await.state.server(url) {
            return Ok(e.private_key.clone());
        }
        Ok(key::secret_b64(&key::random().map_err(|e| anyhow!(e))?))
    }

    async fn poll_token(&self, l: Login) {
        loop {
            tokio::time::sleep(l.interval).await;
            if Instant::now() > l.deadline {
                return self.login_failed(&l.url, "承認の期限が切れました. もう一度ログインしてください".into()).await;
            }
            match api::token(&l.url, &l.device_code).await {
                Ok(r) if r.status == "approved" => {
                    return match self.finish_login(&l, r).await {
                        Ok(()) => tracing::info!("{}: 承認されました", l.url),
                        Err(e) => self.login_failed(&l.url, format!("{e:#}")).await,
                    };
                }
                Ok(r) if r.status == "pending" => {}
                // 分からない答えなら、待つのをやめる
                Ok(r) => {
                    return self.login_failed(&l.url, format!("サーバーの答えが分かりません（{}）", r.status)).await;
                }
                // つながらないだけなら待ち続ける
                Err(e) if e.is::<api::Unreachable>() => tracing::debug!("{}: {e:#}", l.url),
                Err(e) => return self.login_failed(&l.url, format!("{e:#}")).await,
            }
        }
    }

    /// 承認された. 状態ファイルに書き、つなぎ始める
    async fn finish_login(&self, l: &Login, r: TokenResponse) -> Result<()> {
        let (Some(device_id), Some(token)) = (r.device_id, r.token) else {
            bail!("サーバーの応答にトークンがありません");
        };
        // サーバーの URL は、利用者が登録したものを使う（応答の server.url では変えない）
        let name = r.server.map(|s| s.name).unwrap_or_default();
        let mut inner = self.inner.lock().await;
        let entry = self.update_locked(&mut inner, |s| {
            let old = s.server(&l.url);
            // 同じ鍵で登録し直したときは、鍵を作った時刻と設定を保つ
            let key_created_at =
                old.filter(|e| e.private_key == l.secret).and_then(|e| e.key_created_at).or(Some(now_secs()));
            let entry = ServerEntry {
                url: l.url.clone(),
                name,
                device_id,
                token,
                private_key: l.secret.clone(),
                pending_private_key: None,
                key_created_at,
                networks: old.map(|e| e.networks.clone()).unwrap_or_default(),
                allow_insecure_http: l.allow_insecure_http,
                allowed_cidrs: old.map(|e| e.allowed_cidrs.clone()).unwrap_or_default(),
            };
            match s.server_mut(&l.url) {
                Some(e) => *e = entry.clone(),
                None => s.servers.push(entry.clone()),
            }
            Ok(entry)
        })?;
        if let Some(mut p) = inner.pending.remove(&l.url) {
            p.detach();
        }
        if inner.state.up {
            self.start_server(&mut inner, entry);
        }
        drop(inner);
        self.publish().await;
        Ok(())
    }

    /// 登録の待ちを失敗で終える. 登録済みのサーバーなら待ちを消して、サーバーの status に理由を出す.
    /// まだ登録していないなら、待ちを status に残す（どちらも、もう一度 login できる）
    async fn login_failed(&self, url: &str, msg: String) {
        tracing::warn!("{url}: 登録できませんでした: {msg}");
        let mut inner = self.inner.lock().await;
        if inner.state.server(url).is_some() {
            if let Some(mut p) = inner.pending.remove(url) {
                p.detach();
            }
            inner.login_errors.insert(url.to_string(), msg);
        } else if let Some(p) = inner.pending.get_mut(url) {
            p.message = Some(msg);
            p.detach();
        }
        drop(inner);
        self.publish().await;
    }
}

/// サーバーの `/api/device/start` の応答を確かめる（画面・CLI に出すもの）
fn check_start(start: &StartResponse, server: &str) -> Result<Pending> {
    let c = &start.user_code;
    if c.is_empty() || c.len() > 32 || !c.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-') {
        bail!("サーバーの確認用のコードが正しくありません");
    }
    if start.device_code.is_empty() || start.device_code.len() > 512 {
        bail!("サーバーの deviceCode が正しくありません");
    }
    let (verify_url, verify_url_warning) = urls::verify_url(&start.verify_url, server).map_err(|e| anyhow!(e))?;
    if let Some(w) = &verify_url_warning {
        tracing::warn!("{server}: {w}");
    }
    Ok(Pending { user_code: c.clone(), verify_url, verify_url_warning, message: None, task: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(verify: &str, code: &str) -> StartResponse {
        StartResponse {
            device_code: "x".repeat(43),
            user_code: code.into(),
            verify_url: verify.into(),
            interval: 2,
            expires_in: 600,
        }
    }

    #[test]
    fn start_response_is_checked() {
        let s = "https://vpn.example.com";
        let p = check_start(&start("https://vpn.example.com/device?code=ABCD-EFGH", "ABCD-EFGH"), s).unwrap();
        assert!(p.verify_url_warning.is_none());
        let p = check_start(&start("https://other.example/device", "ABCD-EFGH"), s).unwrap();
        assert!(p.verify_url_warning.is_some(), "違うオリジンは警告付き");
        assert!(check_start(&start("javascript:alert(1)", "ABCD-EFGH"), s).is_err());
        assert!(check_start(&start("https://vpn.example.com/device", "AB\u{1b}[2J"), s).is_err());
    }
}
