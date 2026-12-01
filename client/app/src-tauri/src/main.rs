//! stiti の画面のアプリ（Tauri 2）. トレイに常駐し、デーモン（stitid）のローカルの API を呼ぶ.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod tray;

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;
use stiti_proto::ipc::{self, Client};
use stiti_proto::local::{Request, Response, Status};
use stiti_proto::urls;
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_clipboard_manager::ClipboardExt;

/// Mutex を取る（毒されていても中身を使う）
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 要求を 1 つ送る. エラーの応答は文字列のエラーにする
async fn call(req: Request) -> Result<Response, String> {
    ipc::call_ok(&req).await
}

async fn current_status() -> Result<Status, String> {
    Ok(call(Request::Status).await?.status.unwrap_or_default())
}

#[tauri::command]
async fn status() -> Result<serde_json::Value, String> {
    serde_json::to_value(current_status().await?).map_err(|e| e.to_string())
}

/// 画面が OS ごとの案内を出すための情報
#[tauri::command]
fn app_info() -> serde_json::Value {
    serde_json::json!({ "os": std::env::consts::OS, "version": env!("CARGO_PKG_VERSION") })
}

#[tauri::command]
async fn login(url: String) -> Result<Response, String> {
    call(Request::Login { url, allow_insecure_http: false }).await
}

#[tauri::command]
async fn logout(server: String) -> Result<Response, String> {
    call(Request::Logout { server }).await
}

#[tauri::command]
async fn rotate_key(server: String) -> Result<Response, String> {
    call(Request::RotateKey { server }).await
}

#[tauri::command]
async fn set_auto_rotate(days: Option<u32>) -> Result<Response, String> {
    call(Request::AutoRotate { days }).await
}

#[tauri::command]
async fn allow_cidrs(server: Option<String>, cidrs: Vec<String>) -> Result<Response, String> {
    call(Request::AllowCidrs { server, cidrs }).await
}

#[tauri::command]
async fn up() -> Result<Response, String> {
    call(Request::Up).await
}

#[tauri::command]
async fn down() -> Result<Response, String> {
    call(Request::Down).await
}

#[tauri::command]
async fn set_network(server: String, id: String, enabled: bool) -> Result<Response, String> {
    call(Request::Network { server, id, enabled }).await
}

/// 文字をクリップボードに入れる（仮想 IP・確認用のコード・コマンド）
#[tauri::command]
fn copy_text(app: AppHandle, text: String) -> Result<(), String> {
    if text.len() > 4096 {
        return Err("長すぎます".into());
    }
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

/// 承認の URL をブラウザで開く. 開けるのは、デーモンが確かめた承認の URL（サーバーと同じオリジン）だけ
#[tauri::command]
async fn open_url(url: String) -> Result<(), String> {
    open_verify(url).await
}

pub async fn open_verify(url: String) -> Result<(), String> {
    let st = current_status().await?;
    let ok = st.servers.iter().any(|s| s.verify_url.as_deref() == Some(url.as_str()) && s.verify_url_warning.is_none());
    if !ok {
        return Err(format!("この URL は自動では開けません。確かめてからブラウザで開いてください: {url}"));
    }
    open_browser(&url)
}

/// 管理画面のネットワークのページを開く. 登録したサーバーと同じオリジンの URL だけを作って開く
#[tauri::command]
async fn open_admin(server: String, network: String) -> Result<(), String> {
    let st = current_status().await?;
    if !st.servers.iter().any(|s| s.url == server) {
        return Err(format!("登録していないサーバーです: {server}"));
    }
    open_browser(&urls::admin_network_url(&server, &network)?)
}

fn open_browser(url: &str) -> Result<(), String> {
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return Err(format!("開けない URL です: {url}"));
    }
    #[cfg(target_os = "macos")]
    let r = std::process::Command::new("/usr/bin/open").arg(url).spawn();
    #[cfg(target_os = "windows")]
    let r = {
        let sys = stiti_proto::winsec::system_dir().map_err(|e| e.to_string())?;
        std::process::Command::new(sys.join("rundll32.exe")).args(["url.dll,FileProtocolHandler", url]).spawn()
    };
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let r = std::process::Command::new("xdg-open").arg(url).spawn();
    r.map(|_| ()).map_err(|e| format!("ブラウザを開けません: {e}"))
}

/// デーモンの状態を見続け、変わるたびに画面とトレイへ送る（デーモンが止まっていれば待ってつなぎ直す）
async fn watch(app: AppHandle) {
    loop {
        let err = match Client::connect().await {
            Ok(mut c) => match c.send(&Request::Watch).await {
                Ok(()) => loop {
                    match c.recv().await {
                        Ok(Some(r)) => {
                            if let Some(st) = r.status {
                                tray::update(&app, Some(&st));
                                let _ = app.emit("status", &st);
                            }
                        }
                        Ok(None) => break "デーモンが接続を閉じました".to_string(),
                        Err(e) => break e.to_string(),
                    }
                },
                Err(e) => e.to_string(),
            },
            Err(e) => e.to_string(),
        };
        tray::update(&app, None);
        let _ = app.emit("daemon_error", err);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

pub fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

pub fn set_up(on: bool) {
    tauri::async_runtime::spawn(async move {
        if let Err(e) = call(if on { Request::Up } else { Request::Down }).await {
            tracing::warn!("{e}");
        }
    });
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    tauri::Builder::default()
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_clipboard_manager::init())
        .invoke_handler(tauri::generate_handler![
            status,
            app_info,
            login,
            logout,
            rotate_key,
            set_auto_rotate,
            allow_cidrs,
            up,
            down,
            set_network,
            copy_text,
            open_url,
            open_admin
        ])
        .setup(|app| {
            tray::build(app.handle())?;
            tauri::async_runtime::spawn(watch(app.handle().clone()));
            Ok(())
        })
        // ウィンドウを閉じてもトレイに残る（終了はトレイのメニューから）
        .on_window_event(|w, e| {
            if let WindowEvent::CloseRequested { api, .. } = e {
                let _ = w.hide();
                api.prevent_close();
            }
        })
        .run(tauri::generate_context!())
        .expect("stiti の画面を起動できません");
}
