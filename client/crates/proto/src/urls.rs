//! URL を確かめる. 利用者が入れたサーバーの URL と、サーバーから来る URL（承認の画面・中継）は信用しきらない.
//!
//! - 端末のトークンを平文で送らないよう、localhost 以外への http・ws は断る（試験用に許す印がある）
//! - 承認の URL はサーバーと同じオリジンでなければ、自動では開かない
//! - 中継の URL はサーバーと違うホストなら wss だけ

use url::{Host, Url};

/// 平文の http を許す環境変数（`STITI_ALLOW_HTTP=1`. 試験用）
pub const ALLOW_HTTP_ENV: &str = "STITI_ALLOW_HTTP";

/// 環境変数で平文の http を許しているか
pub fn allow_http_env() -> bool {
    std::env::var(ALLOW_HTTP_ENV).is_ok_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// 自分の機械の中か（localhost・127.0.0.0/8・::1）
pub fn is_loopback(u: &Url) -> bool {
    match u.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    }
}

fn parse(raw: &str, what: &str, schemes: &[&str]) -> Result<Url, String> {
    let u = Url::parse(raw.trim()).map_err(|e| format!("{what}が正しくありません（{raw}）: {e}"))?;
    if !schemes.contains(&u.scheme()) {
        return Err(format!("{what}は {} だけです: {raw}", schemes.join("・")));
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Err(format!("{what}にホストがありません: {raw}"));
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err(format!("{what}に利用者名・パスワードは入れられません"));
    }
    Ok(u)
}

/// URL を文字列にする（末尾の / を除く）
fn tidy(u: &Url) -> String {
    u.as_str().trim_end_matches('/').to_string()
}

/// サーバーの URL をそろえる（スキームがなければ https. 末尾の / を除く）. http の可否は見ない
pub fn normalize(raw: &str) -> String {
    let t = raw.trim();
    let with_scheme = if t.contains("://") { t.to_string() } else { format!("https://{t}") };
    match Url::parse(&with_scheme) {
        Ok(u) => tidy(&u),
        Err(_) => with_scheme.trim_end_matches('/').to_string(),
    }
}

/// サーバーの URL を確かめてそろえる. localhost 以外への http は `allow_http` のときだけ
pub fn server_url(raw: &str, allow_http: bool) -> Result<String, String> {
    let n = normalize(raw);
    let u = parse(&n, "サーバーの URL", &["https", "http"])?;
    if u.query().is_some() || u.fragment().is_some() {
        return Err(format!("サーバーの URL に ? や # は入れられません: {raw}"));
    }
    if u.scheme() == "http" && !is_loopback(&u) && !allow_http {
        return Err(format!(
            "平文の http ではトークンが盗まれるおそれがあるので、つなぎません: {n}（https を使ってください. 試験には --allow-insecure-http か {ALLOW_HTTP_ENV}=1）"
        ));
    }
    Ok(tidy(&u))
}

/// サーバーの URL から WebSocket の URL を作る（`https://x` → `wss://x/api/control`）
pub fn ws_url(server: &str, path: &str) -> String {
    let b = if let Some(r) = server.strip_prefix("https://") {
        format!("wss://{r}")
    } else if let Some(r) = server.strip_prefix("http://") {
        format!("ws://{r}")
    } else {
        server.to_string()
    };
    format!("{}{path}", b.trim_end_matches('/'))
}

/// 承認の URL（サーバーが返す）を確かめる. 違うオリジンなら警告を付ける（表示だけにして、自動では開かない）
pub fn verify_url(raw: &str, server: &str) -> Result<(String, Option<String>), String> {
    let v = parse(raw, "承認の URL", &["https", "http"])?;
    let s = parse(server, "サーバーの URL", &["https", "http"])?;
    let warning = (v.origin() != s.origin()).then(|| {
        format!(
            "承認の URL（{}）が、登録するサーバー（{}）と違います. 自動では開きません. 正しい画面か確かめてから開いてください",
            v.origin().ascii_serialization(),
            s.origin().ascii_serialization()
        )
    });
    Ok((v.to_string(), warning))
}

/// 中継の URL（サーバーが返す）を確かめる. 端末のトークンを送るので、
/// サーバーと違うホストなら wss だけ. ws は自分の機械の中か、同じホストで平文を許しているときだけ
pub fn relay_url(raw: &str, server: &str, allow_http: bool) -> Result<String, String> {
    let r = parse(raw, "中継の URL", &["wss", "ws"])?;
    let s = parse(server, "サーバーの URL", &["https", "http"])?;
    if r.scheme() == "ws" {
        let same_host = r.host_str() == s.host_str();
        let ok = (is_loopback(&r) && is_loopback(&s)) || (same_host && allow_http);
        if !ok {
            return Err(format!("中継の URL が暗号化されていない（wss でない）ので、つなぎません: {raw}"));
        }
    }
    Ok(r.to_string())
}

/// 管理画面のネットワークの URL（`<server>/networks/<id>`. 登録したサーバーと同じオリジン）
pub fn admin_network_url(server: &str, network_id: &str) -> Result<String, String> {
    let mut u = parse(server, "サーバーの URL", &["https", "http"])?;
    if network_id.is_empty() || network_id.len() > 128 {
        return Err("ネットワークの ID が正しくありません".into());
    }
    u.path_segments_mut()
        .map_err(|_| "サーバーの URL が正しくありません".to_string())?
        .pop_if_empty()
        .push("networks")
        .push(network_id);
    Ok(u.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn servers() {
        assert_eq!(server_url(" vpn.example.com/ ", false).unwrap(), "https://vpn.example.com");
        assert_eq!(server_url("HTTPS://VPN.example.com:443/", false).unwrap(), "https://vpn.example.com");
        assert_eq!(server_url("http://localhost:8124", false).unwrap(), "http://localhost:8124");
        assert_eq!(server_url("http://127.0.0.1:8124/", false).unwrap(), "http://127.0.0.1:8124");
        assert_eq!(server_url("http://[::1]:8124", false).unwrap(), "http://[::1]:8124");
        assert!(server_url("http://vpn.example.com", false).is_err());
        assert_eq!(server_url("http://vpn.example.com", true).unwrap(), "http://vpn.example.com");
        assert!(server_url("ftp://vpn.example.com", true).is_err());
        assert!(server_url("https://u:p@vpn.example.com", false).is_err());
        assert!(server_url("https://vpn.example.com/?x=1", false).is_err());
        assert_eq!(normalize("vpn.example.com/"), "https://vpn.example.com");
    }

    #[test]
    fn ws() {
        assert_eq!(ws_url("https://vpn.example.com", "/api/control"), "wss://vpn.example.com/api/control");
        assert_eq!(ws_url("http://localhost:8124/", "/api/control"), "ws://localhost:8124/api/control");
    }

    #[test]
    fn verify() {
        let s = "https://vpn.example.com";
        let (u, w) = verify_url("https://vpn.example.com/device?code=ABCD-EFGH", s).unwrap();
        assert_eq!(u, "https://vpn.example.com/device?code=ABCD-EFGH");
        assert!(w.is_none());
        // 画面の URL が API と違う（開発）: 警告付きで表示だけ
        let (_, w) = verify_url("http://localhost:5203/device?code=X", "http://localhost:8124").unwrap();
        assert!(w.is_some());
        assert!(verify_url("https://evil.example/device", s).unwrap().1.is_some());
        assert!(verify_url("javascript:alert(1)", s).is_err());
        assert!(verify_url("file:///etc/passwd", s).is_err());
    }

    #[test]
    fn relay() {
        let s = "https://vpn.example.com";
        assert!(relay_url("wss://vpn.example.com/relay", s, false).is_ok());
        assert!(relay_url("wss://relay.example.net/relay", s, false).is_ok());
        assert!(relay_url("ws://vpn.example.com/relay", s, false).is_err());
        assert!(relay_url("ws://relay.example.net/relay", s, true).is_err(), "違うホストへは平文を許さない");
        assert!(relay_url("ws://vpn.example.com/relay", "http://vpn.example.com", true).is_ok());
        assert!(relay_url("ws://127.0.0.1:8124/relay", "http://localhost:8124", false).is_ok());
        assert!(relay_url("https://vpn.example.com/relay", s, false).is_err());
    }

    #[test]
    fn admin() {
        assert_eq!(admin_network_url("https://vpn.example.com", "n1").unwrap(), "https://vpn.example.com/networks/n1");
        // ID に / や .. があっても、サーバーの外には出ない
        assert_eq!(
            admin_network_url("https://vpn.example.com", "../x/y").unwrap(),
            "https://vpn.example.com/networks/..%2Fx%2Fy"
        );
        assert!(admin_network_url("javascript:alert(1)", "n").is_err());
    }
}
