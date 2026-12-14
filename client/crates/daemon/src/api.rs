//! サーバーの HTTP の API（端末の登録・ログアウト）.

use anyhow::{Context, Result, bail};
use serde::Serialize;
use serde::de::DeserializeOwned;
use stiti_proto::control::{RotateKeyRequest, StartRequest, StartResponse, TokenRequest, TokenResponse};

/// 応答の本文の上限（壊れたサーバーにメモリを使い切られない）
const MAX_BODY: usize = 1024 * 1024;

/// HTTP のクライアント（接続を使い回すため、1 つを持ち続ける）
fn client() -> Result<reqwest::Client> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::Client, String>> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| build_client().map_err(|e| format!("{e:#}"))).clone().map_err(|e| anyhow::anyhow!(e))
}

fn build_client() -> Result<reqwest::Client> {
    // WebSocket と同じ TLS の設定（OS の証明書の確かめ）
    let tls = (*crate::util::tls_config()?).clone();
    Ok(reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .user_agent(concat!("stitid/", env!("CARGO_PKG_VERSION")))
        .timeout(std::time::Duration::from_secs(20))
        // 転送は追わない（https から http や別のホストへ、トークンや deviceCode を持って行かない）
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// 本文を上限まで読む
async fn read_body(mut r: reqwest::Response) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    while let Some(c) = r.chunk().await? {
        if v.len() + c.len() > MAX_BODY {
            bail!("サーバーの応答が大きすぎます");
        }
        v.extend_from_slice(&c);
    }
    Ok(v)
}

/// サーバーのエラー（`{"code":"STITI-xxxx","message":"..."}` など）を文にする
async fn error_text(r: reqwest::Response) -> String {
    let status = r.status();
    let body = String::from_utf8_lossy(&read_body(r).await.unwrap_or_default()).into_owned();
    let v: Option<serde_json::Value> = serde_json::from_str(&body).ok();
    let field = |k: &str| v.as_ref().and_then(|v| v.get(k)).and_then(|c| c.as_str()).unwrap_or("").to_string();
    let code = field("code");
    let msg = if field("message").is_empty() { field("error") } else { field("message") };
    match (code.is_empty(), msg.is_empty()) {
        (false, false) => format!("{msg}（{code}）"),
        (true, false) => msg,
        (false, true) => code,
        _ => format!("HTTP {status}"),
    }
}

/// POST する. つながらないときのエラーは `Unreachable` で見分けられる
async fn post(url: &str, path: &str, body: &impl Serialize, token: Option<&str>) -> Result<reqwest::Response> {
    let mut req = client()?.post(format!("{url}{path}")).json(body);
    if let Some(t) = token {
        req = req.bearer_auth(t);
    }
    let r =
        req.send().await.map_err(|e| anyhow::Error::new(Unreachable(format!("サーバーにつなげません: {url}: {e}"))))?;
    if !r.status().is_success() {
        let status = r.status().as_u16();
        return Err(anyhow::Error::new(HttpError { status, message: error_text(r).await }));
    }
    Ok(r)
}

/// サーバーがエラーを返した（状態コードで見分ける）
#[derive(Debug)]
pub struct HttpError {
    pub status: u16,
    pub message: String,
}

impl std::fmt::Display for HttpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for HttpError {}

async fn json<T: DeserializeOwned>(r: reqwest::Response) -> Result<T> {
    let b = read_body(r).await?;
    serde_json::from_slice(&b).context("サーバーの応答が正しくありません")
}

/// サーバーにつながらない（待てば直るかもしれない）エラー
#[derive(Debug)]
pub struct Unreachable(String);

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unreachable {}

/// `POST /api/device/start`
pub async fn start(url: &str, req: &StartRequest) -> Result<StartResponse> {
    let r = post(url, "/api/device/start", req, None).await.context("登録を始められません")?;
    json(r).await
}

/// `POST /api/device/token`. エラー（期限切れ・拒否）は Err
pub async fn token(url: &str, device_code: &str) -> Result<TokenResponse> {
    let r = post(url, "/api/device/token", &TokenRequest { device_code: device_code.to_string() }, None).await?;
    json(r).await
}

/// `POST /api/device/rotate-key`（端末の鍵を替える. 成功は 204. 同じ鍵をほかの端末が使っていれば 409）
pub async fn rotate_key(url: &str, token: &str, device_key: &str) -> Result<()> {
    let body = RotateKeyRequest { device_key: device_key.to_string() };
    match post(url, "/api/device/rotate-key", &body, Some(token)).await {
        Ok(_) => Ok(()),
        Err(e) if e.downcast_ref::<HttpError>().is_some_and(|h| h.status == 409) => {
            Err(e.context("新しい鍵をほかの端末が使っています（もう一度試してください）"))
        }
        Err(e) => Err(e.context("鍵を取り替えられません")),
    }
}

/// `POST /api/device/logout`（端末を消す）
pub async fn logout(url: &str, token: &str) -> Result<()> {
    post(url, "/api/device/logout", &serde_json::json!({}), Some(token)).await?;
    Ok(())
}
