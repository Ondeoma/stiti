//! サーバーとのやり取り: 端末の登録の API と、コントロールの WebSocket（`/api/control`）の JSON.

use serde::{Deserialize, Serialize};

// ---- 端末の登録（POST /api/device/start・/api/device/token） ----

/// `POST /api/device/start` の要求
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartRequest {
    pub name: String,
    pub os: String,
    /// WireGuard の公開鍵（base64 32 バイト）
    /// JSON の項目名は、動いている端末・サーバーとの互換のため `nodeKey` のまま
    #[serde(rename = "nodeKey")]
    pub device_key: String,
}

/// `POST /api/device/start` の応答
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartResponse {
    pub device_code: String,
    pub user_code: String,
    pub verify_url: String,
    #[serde(default = "default_interval")]
    pub interval: u64,
    #[serde(default = "default_expires")]
    pub expires_in: u64,
}

fn default_interval() -> u64 {
    2
}

fn default_expires() -> u64 {
    600
}

/// `POST /api/device/token` の要求
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenRequest {
    pub device_code: String,
}

/// `POST /api/device/token` の応答（200 のとき）. Debug では token を伏せる
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenResponse {
    /// `pending` か `approved`
    pub status: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<ServerInfo>,
}

impl std::fmt::Debug for TokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenResponse")
            .field("status", &self.status)
            .field("device_id", &self.device_id)
            .field("token", &self.token.as_ref().map(|_| "<伏せた>"))
            .field("server", &self.server)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerInfo {
    pub name: String,
    pub url: String,
}

/// `POST /api/device/rotate-key` の要求
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RotateKeyRequest {
    /// JSON の項目名は、動いている端末・サーバーとの互換のため `nodeKey` のまま
    #[serde(rename = "nodeKey")]
    pub device_key: String,
}

// ---- コントロールの WebSocket ----

/// 端末 → サーバー
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ClientMessage {
    #[serde(rename_all = "camelCase")]
    Hello {
        version: String,
        /// JSON の項目名は、動いている端末・サーバーとの互換のため `nodeKey` のまま
        #[serde(rename = "nodeKey")]
        device_key: String,
    },
    Endpoints {
        endpoints: Vec<String>,
    },
    Ping,
}

/// サーバー → 端末
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum ServerMessage {
    /// 種類は、互換のため `netmap` のまま
    #[serde(rename = "netmap")]
    PeerMap(PeerMap),
    Pong,
    Error {
        #[serde(default)]
        code: String,
        #[serde(default)]
        message: String,
    },
}

/// エンドポイントは最大 16 個まで送る
pub const MAX_ENDPOINTS: usize = 16;

/// 同じネットワークの相手の一覧（変わるたびに全体を送り直す）
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct PeerMap {
    #[serde(rename = "self")]
    pub me: SelfInfo,
    #[serde(default)]
    pub relay: Option<RelayInfo>,
    #[serde(default)]
    pub networks: Vec<Network>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SelfInfo {
    #[serde(default)]
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub user: String,
}

/// 中継と STUN の場所
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct RelayInfo {
    /// 例 `wss://vpn.example.com/relay`
    pub url: String,
    /// 例 `vpn.example.com:3478`
    #[serde(default)]
    pub stun: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct Network {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub cidr: String,
    /// 自分の仮想 IP
    pub address: String,
    #[serde(default)]
    pub peers: Vec<Peer>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Peer {
    pub device_id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub os: String,
    /// JSON の項目名は、動いている端末・サーバーとの互換のため `nodeKey` のまま
    #[serde(rename = "nodeKey")]
    pub device_key: String,
    pub address: String,
    #[serde(default)]
    pub endpoints: Vec<String>,
    #[serde(default)]
    pub online: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_messages() {
        let h = ClientMessage::Hello { version: "0.1.0".into(), device_key: "k".into() };
        assert_eq!(serde_json::to_string(&h).unwrap(), r#"{"type":"hello","version":"0.1.0","nodeKey":"k"}"#);
        let e = ClientMessage::Endpoints { endpoints: vec!["203.0.113.5:51820".into()] };
        assert_eq!(serde_json::to_string(&e).unwrap(), r#"{"type":"endpoints","endpoints":["203.0.113.5:51820"]}"#);
        assert_eq!(serde_json::to_string(&ClientMessage::Ping).unwrap(), r#"{"type":"ping"}"#);
    }

    #[test]
    fn peer_map_from_design() {
        let j = r#"{ "type": "netmap",
          "self": { "deviceId": "d1", "name": "laptop", "user": "山田" },
          "relay": { "url": "wss://vpn.example.com/relay", "stun": ["vpn.example.com:3478"] },
          "networks": [
            { "id": "n1", "name": "開発", "cidr": "100.80.1.0/24", "address": "100.80.1.2",
              "peers": [
                { "deviceId": "d2", "name": "server-1", "user": "佐藤", "os": "linux",
                  "nodeKey": "a2V5", "address": "100.80.1.3",
                  "endpoints": ["198.51.100.7:51820"], "online": true, "lastSeen": "2026-12-01T10:00:00Z" } ] } ] }"#;
        let ServerMessage::PeerMap(n) = serde_json::from_str(j).unwrap() else { panic!("相手の一覧ではない") };
        assert_eq!(n.me.user, "山田");
        assert_eq!(n.relay.as_ref().unwrap().stun, vec!["vpn.example.com:3478"]);
        let p = &n.networks[0].peers[0];
        assert_eq!((p.address.as_str(), p.online), ("100.80.1.3", true));
        assert_eq!(p.device_key, "a2V5");
        // 外向きの名前（種類 `netmap`・項目 `nodeKey`）は変えない
        let out = serde_json::to_value(ServerMessage::PeerMap(n.clone())).unwrap();
        assert_eq!(out["type"], "netmap");
        assert_eq!(out["networks"][0]["peers"][0]["nodeKey"], "a2V5");
        assert!(out["networks"][0]["peers"][0].get("deviceKey").is_none());
        let rk = serde_json::to_string(&RotateKeyRequest { device_key: "k".into() }).unwrap();
        assert_eq!(rk, r#"{"nodeKey":"k"}"#);
        assert_eq!(serde_json::from_str::<ServerMessage>(r#"{"type":"pong"}"#).unwrap(), ServerMessage::Pong);
        let e: ServerMessage = serde_json::from_str(r#"{"type":"error","code":"STITI-1","message":"x"}"#).unwrap();
        assert_eq!(e, ServerMessage::Error { code: "STITI-1".into(), message: "x".into() });
    }

    #[test]
    fn device_registration() {
        let s: StartResponse = serde_json::from_str(
            r#"{"deviceCode":"c","userCode":"ABCD-EFGH","verifyUrl":"https://x/device?code=ABCD-EFGH","interval":2,"expiresIn":600}"#,
        )
        .unwrap();
        assert_eq!(s.user_code, "ABCD-EFGH");
        let p: TokenResponse = serde_json::from_str(r#"{"status":"pending"}"#).unwrap();
        assert_eq!(p.status, "pending");
        let a: TokenResponse = serde_json::from_str(
            r#"{"status":"approved","deviceId":"d","token":"stitid_x","server":{"name":"会社","url":"https://x"}}"#,
        )
        .unwrap();
        assert_eq!(a.token.as_deref(), Some("stitid_x"));
        assert!(!format!("{a:?}").contains("stitid_x"), "Debug に token を出さない");
        assert_eq!(a.server.unwrap().name, "会社");
        let r = StartRequest { name: "m".into(), os: "macos".into(), device_key: "k".into() };
        assert_eq!(serde_json::to_string(&r).unwrap(), r#"{"name":"m","os":"macos","nodeKey":"k"}"#);
    }
}
