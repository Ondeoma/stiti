//! stiti: stiti の CLI. デーモン（stitid）のローカルの API を呼ぶ.

use anyhow::{Result, bail};
use clap::{Parser, Subcommand};
use std::time::Duration;
use stiti_proto::ipc::{self, Client};
use stiti_proto::local::{Request, Response, Route, ServerState, Status};
use stiti_proto::urls;

#[derive(Parser)]
#[command(name = "stiti", version, about = "stiti（端末どうしを WireGuard でつなぐ VPN）の CLI")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// サーバーに端末を登録する（表示される URL をブラウザで開いて承認する）
    Login {
        /// サーバーの URL（例 https://vpn.example.com）
        url: String,
        /// 承認を待たずに終える
        #[arg(long)]
        no_wait: bool,
        /// localhost 以外への平文の http を許す（試験用. トークンが盗まれるおそれがある）
        #[arg(long)]
        allow_insecure_http: bool,
    },
    /// サーバーから抜ける（端末を消す）
    Logout {
        /// サーバーの URL
        url: String,
    },
    /// 全体を有効にする
    Up,
    /// 全体を無効にする
    Down,
    /// サーバー・ネットワーク・相手・経路の一覧
    Status {
        /// JSON で出す
        #[arg(long)]
        json: bool,
    },
    /// ネットワークを使う・使わない
    Network {
        /// サーバーの URL
        server: String,
        /// ネットワークの ID
        id: String,
        /// on か off
        #[arg(value_parser = ["on", "off"])]
        state: String,
    },
    /// 端末の鍵を取り替える（新しい鍵をサーバーに送り、つなぎ直す）
    RotateKey {
        /// サーバーの URL
        server: String,
    },
    /// 端末の鍵を自動で取り替える間隔（日数か off. 既定は off）
    AutoRotate {
        /// 日数（例 90）か off
        days: String,
    },
    /// 受け入れる仮想のネットワークの範囲を足す（既定は 100.64.0.0/10 だけ. 何も書かなければ戻す）
    AllowCidr {
        /// このサーバーだけに足す（なければ全体）
        #[arg(long)]
        server: Option<String>,
        /// 範囲（例 10.8.0.0/16）
        cidrs: Vec<String>,
    },
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = run(Cli::parse()).await {
        eprintln!("エラー: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> Result<()> {
    match cli.cmd {
        Cmd::Login { url, no_wait, allow_insecure_http } => login(&url, no_wait, allow_insecure_http).await,
        Cmd::Logout { url } => {
            call(Request::Logout { server: url.clone() }).await?;
            println!("{url} から抜けました");
            Ok(())
        }
        Cmd::Up => {
            call(Request::Up).await?;
            println!("有効にしました");
            Ok(())
        }
        Cmd::Down => {
            call(Request::Down).await?;
            println!("無効にしました");
            Ok(())
        }
        Cmd::Status { json } => {
            let st = call(Request::Status).await?.status.unwrap_or_default();
            if json {
                println!("{}", serde_json::to_string_pretty(&st)?);
            } else {
                print!("{}", clean(&format_status(&st)));
            }
            Ok(())
        }
        Cmd::Network { server, id, state } => {
            let enabled = state == "on";
            call(Request::Network { server, id: id.clone(), enabled }).await?;
            println!("ネットワーク {id} を{}", if enabled { "使います" } else { "使いません" });
            Ok(())
        }
        Cmd::RotateKey { server } => {
            let r = call(Request::RotateKey { server: server.clone() }).await?;
            let want = urls::normalize(&server);
            let key = r.status.and_then(|st| st.servers.into_iter().find(|s| s.url == want)).map(|s| s.device_key);
            println!("端末の鍵を取り替えました（新しい公開鍵 {}）", clean(&key.unwrap_or_default()));
            Ok(())
        }
        Cmd::AllowCidr { server, cidrs } => {
            call(Request::AllowCidrs { server: server.clone(), cidrs: cidrs.clone() }).await?;
            let to = server.map(|s| format!("{s} で")).unwrap_or_else(|| "全体で".into());
            if cidrs.is_empty() {
                println!("{to}足した範囲をなくしました（100.64.0.0/10 だけを受け入れます）");
            } else {
                println!("{to} 100.64.0.0/10 のほかに {} を受け入れます", cidrs.join("・"));
            }
            Ok(())
        }
        Cmd::AutoRotate { days } => {
            let days = match days.as_str() {
                "off" => None,
                d => Some(
                    d.parse::<u32>()
                        .ok()
                        .filter(|d| *d > 0)
                        .ok_or_else(|| anyhow::anyhow!("日数（1 以上）か off を指定してください"))?,
                ),
            };
            call(Request::AutoRotate { days }).await?;
            match days {
                Some(d) => println!("端末の鍵を {d} 日ごとに自動で取り替えます"),
                None => println!("端末の鍵を自動では取り替えません"),
            }
            Ok(())
        }
    }
}

/// 1 回だけ要求を送る. エラーの応答は Err にする
async fn call(req: Request) -> Result<Response> {
    ipc::call_ok(&req).await.map_err(|e| anyhow::anyhow!(clean(&e)))
}

/// サーバーから来た文字の制御文字（端末のエスケープなど）と書式文字（向きを変える文字・見えない文字）を伏せる
fn clean(s: &str) -> String {
    s.chars().map(|c| if (c.is_control() && c != '\n') || is_format(c) { '?' } else { c }).collect()
}

/// Unicode の書式文字（Cf. bidi の制御・ゼロ幅の文字など）
fn is_format(c: char) -> bool {
    matches!(c,
        '\u{00AD}' | '\u{0600}'..='\u{0605}' | '\u{061C}' | '\u{06DD}' | '\u{070F}' | '\u{0890}'..='\u{0891}'
        | '\u{08E2}' | '\u{180E}' | '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{2064}'
        | '\u{2066}'..='\u{206F}' | '\u{FEFF}' | '\u{FFF9}'..='\u{FFFB}' | '\u{110BD}' | '\u{110CD}'
        | '\u{13430}'..='\u{1343F}' | '\u{1BCA0}'..='\u{1BCA3}' | '\u{1D173}'..='\u{1D17A}' | '\u{E0001}'
        | '\u{E0020}'..='\u{E007F}')
}

async fn login(url: &str, no_wait: bool, allow_insecure_http: bool) -> Result<()> {
    if allow_insecure_http {
        eprintln!("注意: 平文の http を許します. トークンが盗まれるおそれがあるので、試験のときだけ使ってください");
    }
    let r = call(Request::Login { url: url.to_string(), allow_insecure_http }).await?;
    if let Some(w) = &r.verify_url_warning {
        println!("注意: {}", clean(w));
    }
    println!("ブラウザで次の URL を開き、端末を承認してください:");
    println!();
    println!("    {}", clean(r.verify_url.as_deref().unwrap_or_default()));
    println!();
    println!("確認用のコード: {}", clean(r.user_code.as_deref().unwrap_or_default()));
    if no_wait {
        return Ok(());
    }
    println!("承認を待っています…（Ctrl-C で抜けても、デーモンは待ち続けます）");
    // デーモンの status を見て、承認されたか（Pending でなくなったか）を待つ
    let mut c = Client::connect().await?;
    c.send(&Request::Watch).await?;
    let want = urls::normalize(url);
    loop {
        let Some(r) = tokio::time::timeout(Duration::from_secs(900), c.recv()).await?? else {
            bail!("デーモンが接続を閉じました");
        };
        let Some(st) = r.status else { continue };
        let Some(s) = st.servers.iter().find(|s| s.url == want) else { continue };
        // 失敗（まだ登録していないサーバーも、ログインし直しも）
        if let Some(m) = &s.login_error {
            bail!("{}", clean(m));
        }
        if s.state == ServerState::Pending {
            continue;
        }
        if s.user_code.is_none() {
            println!("承認されました: {}", clean(if s.name.is_empty() { &s.url } else { &s.name }));
            return Ok(());
        }
    }
}

fn format_status(st: &Status) -> String {
    let mut o = String::new();
    o += &format!("stiti {}  全体: {}\n", st.version, if st.up { "有効" } else { "無効" });
    if let Some(m) = &st.message {
        o += &format!("注意: {m}\n");
    }
    if !st.allowed_cidrs.is_empty() {
        o += &format!("受け入れる範囲（足したもの）: {}\n", st.allowed_cidrs.join(", "));
    }
    if let Some(d) = st.auto_rotate_days {
        o += &format!("端末の鍵の自動の取り替え: {d} 日ごと\n");
    }
    if st.servers.is_empty() {
        o += "サーバーはありません（stiti login <URL> で登録します）\n";
    }
    for s in &st.servers {
        let state = match s.state {
            ServerState::Pending => "承認待ち",
            ServerState::Stopped => "無効",
            ServerState::Connecting => "接続中",
            ServerState::Connected => "接続済み",
            ServerState::Failed => "失敗",
        };
        let name = if s.name.is_empty() { String::new() } else { format!("「{}」", s.name) };
        o += &format!("\nサーバー {}{name}  {state}\n", s.url);
        if !s.device_key.is_empty() {
            let age = s
                .key_created_at
                .map(|t| format!("（{} 日前に作成）", stiti_proto::local::now_secs().saturating_sub(t) / 86400));
            o += &format!("  端末の鍵: {}{}\n", s.device_key, age.unwrap_or_default());
        }
        if !s.device_name.is_empty() {
            o += &format!("  この端末: {}（{}）\n", s.device_name, s.user);
        }
        if let (Some(u), Some(c)) = (&s.verify_url, &s.user_code) {
            o += &format!("  承認の URL: {u}（コード {c}）\n");
        }
        if let Some(w) = &s.verify_url_warning {
            o += &format!("  注意: {w}\n");
        }
        if !s.allowed_cidrs.is_empty() {
            o += &format!("  受け入れる範囲（足したもの）: {}\n", s.allowed_cidrs.join(", "));
        }
        if s.allow_insecure_http {
            o += "  注意: 平文の http を許しています（試験用）\n";
        }
        if let Some(m) = &s.message {
            o += &format!("  メッセージ: {m}\n");
        }
        if !s.endpoints.is_empty() {
            o += &format!("  エンドポイント: {}\n", s.endpoints.join(", "));
        }
        for n in &s.networks {
            let use_ = match (n.enabled, n.active) {
                (false, _) => "使わない",
                (true, true) => "使用中",
                (true, false) => "使えていない",
            };
            o += &format!("  ネットワーク「{}」 {}  {}  自分 {}  [{use_}]\n", n.name, n.id, n.cidr, n.address);
            if let Some(i) = &n.interface {
                o += &format!("    インターフェース: {i}\n");
            }
            if let Some(r) = &n.reason {
                o += &format!("    理由: {r}\n");
            }
            for p in &n.peers {
                let route = match p.route {
                    Route::Direct => format!("直接 {}", p.endpoint.as_deref().unwrap_or("")),
                    Route::Relay => "中継".to_string(),
                    Route::None => "-".to_string(),
                };
                let online = if p.online { "オンライン" } else { "オフライン" };
                o += &format!("    {:<15} {:<20} {:<10} {online:<6} {route}\n", p.address, p.name, p.user);
            }
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;
    use stiti_proto::local::{NetworkStatus, PeerStatus, ServerStatus};

    #[test]
    fn status_text() {
        let st = Status {
            up: true,
            version: "0.1.0".into(),
            auto_rotate_days: Some(90),
            allowed_cidrs: vec!["10.8.0.0/16".into()],
            message: None,
            servers: vec![ServerStatus {
                url: "https://vpn.example.com".into(),
                name: "会社".into(),
                state: ServerState::Connected,
                networks: vec![NetworkStatus {
                    id: "n1".into(),
                    name: "開発".into(),
                    cidr: "100.80.1.0/24".into(),
                    address: "100.80.1.2".into(),
                    enabled: true,
                    active: true,
                    peers: vec![PeerStatus {
                        name: "server-1".into(),
                        address: "100.80.1.3".into(),
                        online: true,
                        route: Route::Direct,
                        endpoint: Some("198.51.100.7:51820".into()),
                        ..Default::default()
                    }],
                    ..Default::default()
                }],
                ..Default::default()
            }],
        };
        let t = format_status(&st);
        assert!(t.contains("接続済み") && t.contains("使用中") && t.contains("直接 198.51.100.7:51820"));
        assert!(t.contains("90 日ごと"));
        assert_eq!(clean("a\u{1b}[2Jb\n"), "a?[2Jb\n");
        assert_eq!(clean("ab\u{202E}cd\u{200B}"), "ab?cd?", "向きを変える文字・ゼロ幅の文字も伏せる");
    }
}
