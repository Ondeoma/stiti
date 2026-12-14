//! デーモンのローカルの API（1 行に JSON を 1 つ）の要求と応答.

use serde::{Deserialize, Serialize};

/// 要求
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "camelCase")]
pub enum Request {
    /// サーバー・ネットワーク・相手・経路の一覧
    Status,
    /// 登録を始める（承認を待つのはデーモン）. `allowInsecureHttp` は平文の http を許す（試験用）
    #[serde(rename_all = "camelCase")]
    Login {
        url: String,
        #[serde(default, skip_serializing_if = "is_false")]
        allow_insecure_http: bool,
    },
    /// そのサーバーから抜ける
    Logout { server: String },
    /// 全体を有効にする
    Up,
    /// 全体を無効にする
    Down,
    /// ネットワークごとに使う・使わない
    Network { server: String, id: String, enabled: bool },
    /// 端末の鍵を取り替える
    RotateKey { server: String },
    /// 端末の鍵を自動で取り替える間隔（日. None で取り替えない）
    AutoRotate { days: Option<u32> },
    /// 受け入れる仮想のネットワークの範囲を足す（既定の 100.64.0.0/10 のほかに）. `server` がなければ全体. 空で戻す
    AllowCidrs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        server: Option<String>,
        cidrs: Vec<String>,
    },
    /// 状態が変わるたびに status を送り続ける
    Watch,
}

/// 今の時刻（UNIX 秒）
pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// 応答. `ok` が false なら `error` に理由
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Response {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<Status>,
    /// login の応答: 利用者が開く URL
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_url: Option<String>,
    /// login の応答: 確認用のコード
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    /// login の応答: 承認の URL がサーバーと違うオリジンのときの警告（そのときは自動で開かない）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_url_warning: Option<String>,
}

impl Response {
    pub fn ok() -> Response {
        Response { ok: true, ..Default::default() }
    }

    pub fn error(msg: impl Into<String>) -> Response {
        Response { ok: false, error: Some(msg.into()), ..Default::default() }
    }

    pub fn status(s: Status) -> Response {
        Response { ok: true, status: Some(s), ..Default::default() }
    }
}

/// デーモン全体の状態
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// 全体が有効か（up / down）
    pub up: bool,
    pub version: String,
    /// 端末の鍵を自動で取り替える間隔（日. なければ取り替えない）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_rotate_days: Option<u32>,
    /// 全体で足した、受け入れる仮想のネットワークの範囲（既定の 100.64.0.0/10 のほか）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_cidrs: Vec<String>,
    /// デーモン全体の知らせ（状態ファイルが壊れていた、など）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub servers: Vec<ServerStatus>,
}

/// サーバーの接続の状態
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ServerState {
    /// 承認を待っている（login の後）
    Pending,
    /// 無効（down）
    #[default]
    Stopped,
    /// つないでいる途中・つなぎ直しを待っている
    Connecting,
    Connected,
    /// 続けられない失敗（鍵が読めない・WireGuard を始められない）. `message` に理由
    Failed,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerStatus {
    pub url: String,
    #[serde(default)]
    pub name: String,
    pub state: ServerState,
    /// 最後のエラーなど
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    /// 端末の鍵の公開鍵（base64）. 秘密鍵は出さない
    #[serde(default, rename = "nodeKey")]
    pub device_key: String,
    /// 端末の鍵を作った時刻（UNIX 秒）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_created_at: Option<u64>,
    /// 自分（端末の名前・ユーザー）
    #[serde(default)]
    pub device_name: String,
    #[serde(default)]
    pub user: String,
    /// 承認を待っているときの URL とコード
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_url_warning: Option<String>,
    /// 登録（ログインし直しを含む）がうまくいかなかった理由. 次の login で消える
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_error: Option<String>,
    /// 平文の http を許しているか（試験用）
    #[serde(default, skip_serializing_if = "is_false")]
    pub allow_insecure_http: bool,
    /// このサーバーで足した、受け入れる仮想のネットワークの範囲
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_cidrs: Vec<String>,
    /// サーバーに知らせているエンドポイント
    #[serde(default)]
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub networks: Vec<NetworkStatus>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NetworkStatus {
    pub id: String,
    pub name: String,
    pub cidr: String,
    /// 自分の仮想 IP
    pub address: String,
    /// 利用者が使うと決めているか
    pub enabled: bool,
    /// 実際に使っているか（TUN ができているか）
    pub active: bool,
    /// 使えていない理由（CIDR の重なり・TUN を作れないなど）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// TUN の名前（例 utun5）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<String>,
    #[serde(default)]
    pub peers: Vec<PeerStatus>,
}

/// 相手への経路
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Route {
    /// まだ通じていない
    #[default]
    None,
    Direct,
    Relay,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerStatus {
    pub device_id: String,
    pub name: String,
    pub user: String,
    pub os: String,
    pub address: String,
    /// サーバーから見てオンラインか
    pub online: bool,
    pub route: Route,
    /// 直接の経路のときの相手のアドレス
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// 最後のハンドシェイクからの秒数
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handshake_secs: Option<u64>,
    #[serde(default)]
    pub tx_bytes: u64,
    #[serde(default)]
    pub rx_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_status_keeps_wire_names() {
        // 画面・CLI が読む項目名（`nodeKey`）は変えない
        let s = ServerStatus { device_key: "k".into(), ..Default::default() };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["nodeKey"], "k");
        assert!(v.get("deviceKey").is_none());
        let back: ServerStatus = serde_json::from_value(v).unwrap();
        assert_eq!(back.device_key, "k");
    }

    #[test]
    fn requests_from_design() {
        let cases = [
            (r#"{"cmd":"status"}"#, Request::Status),
            (
                r#"{"cmd":"login","url":"https://x"}"#,
                Request::Login { url: "https://x".into(), allow_insecure_http: false },
            ),
            (
                r#"{"cmd":"login","url":"http://x","allowInsecureHttp":true}"#,
                Request::Login { url: "http://x".into(), allow_insecure_http: true },
            ),
            (r#"{"cmd":"logout","server":"https://x"}"#, Request::Logout { server: "https://x".into() }),
            (r#"{"cmd":"up"}"#, Request::Up),
            (r#"{"cmd":"down"}"#, Request::Down),
            (
                r#"{"cmd":"network","server":"https://x","id":"n","enabled":true}"#,
                Request::Network { server: "https://x".into(), id: "n".into(), enabled: true },
            ),
            (r#"{"cmd":"watch"}"#, Request::Watch),
            (r#"{"cmd":"rotateKey","server":"https://x"}"#, Request::RotateKey { server: "https://x".into() }),
            (r#"{"cmd":"autoRotate","days":90}"#, Request::AutoRotate { days: Some(90) }),
            (r#"{"cmd":"autoRotate","days":null}"#, Request::AutoRotate { days: None }),
            (
                r#"{"cmd":"allowCidrs","server":"https://x","cidrs":["10.8.0.0/16"]}"#,
                Request::AllowCidrs { server: Some("https://x".into()), cidrs: vec!["10.8.0.0/16".into()] },
            ),
            (r#"{"cmd":"allowCidrs","cidrs":[]}"#, Request::AllowCidrs { server: None, cidrs: vec![] }),
        ];
        for (j, r) in cases {
            assert_eq!(serde_json::from_str::<Request>(j).unwrap(), r);
            assert_eq!(serde_json::to_string(&r).unwrap(), j);
        }
    }

    #[test]
    fn response() {
        assert_eq!(serde_json::to_string(&Response::ok()).unwrap(), r#"{"ok":true}"#);
        assert_eq!(serde_json::to_string(&Response::error("だめ")).unwrap(), r#"{"ok":false,"error":"だめ"}"#);
        let s = Status {
            up: true,
            version: "0.1.0".into(),
            auto_rotate_days: None,
            allowed_cidrs: vec![],
            message: None,
            servers: vec![ServerStatus {
                url: "https://x".into(),
                state: ServerState::Connected,
                networks: vec![NetworkStatus {
                    peers: vec![PeerStatus { route: Route::Direct, ..Default::default() }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let j = serde_json::to_string(&Response::status(s.clone())).unwrap();
        assert!(j.contains(r#""state":"connected""#) && j.contains(r#""route":"direct""#));
        assert_eq!(serde_json::from_str::<Response>(&j).unwrap().status, Some(s));
    }
}
