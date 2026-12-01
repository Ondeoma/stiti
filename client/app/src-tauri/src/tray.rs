//! トレイ: 状態でアイコンを替え、ネットワークごとの仮想 IP のコピー・承認の画面を開く項目を並べる.
//! 承認が済んだとき・接続が切れたときは OS の通知で知らせる.

use std::sync::Mutex;
use stiti_proto::local::{ServerState, Status};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, Wry};
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_notification::NotificationExt;

const ICON_ON: &[u8] = include_bytes!("../icons/tray-on.png");
const ICON_BUSY: &[u8] = include_bytes!("../icons/tray-busy.png");
const ICON_OFF: &[u8] = include_bytes!("../icons/tray-off.png");

/// トレイの今の中身（変わったときだけ作り直す）
#[derive(Default)]
pub struct TrayState {
    menu_key: Mutex<String>,
    icon: Mutex<&'static str>,
    last: Mutex<Option<Status>>,
    up: Mutex<bool>,
}

/// アイコンの種類
fn icon_of(st: Option<&Status>) -> (&'static str, &'static [u8]) {
    let Some(st) = st.filter(|s| s.up && !s.servers.is_empty()) else { return ("off", ICON_OFF) };
    if st.servers.iter().all(|s| s.state == ServerState::Connected) { ("on", ICON_ON) } else { ("busy", ICON_BUSY) }
}

/// メニューの 1 行目に出す、今の状態
fn state_line(st: Option<&Status>) -> String {
    let Some(st) = st else { return "⚠ デーモン（stitid）につながりません".into() };
    if !st.up {
        return "○ 無効（VPN を使っていません）".into();
    }
    let total = st.servers.len();
    let connected = st.servers.iter().filter(|s| s.state == ServerState::Connected).count();
    let pending = st.servers.iter().any(|s| s.user_code.is_some());
    match () {
        _ if total == 0 => "● 有効 — サーバーが未登録".into(),
        _ if connected == total && !pending => format!("● 有効 — 接続済み（{connected}/{total}）"),
        _ if pending => format!("● 有効 — 承認待ちあり（接続 {connected}/{total}）"),
        _ => format!("● 有効 — 接続中…（{connected}/{total}）"),
    }
}

/// 状態に合わせて並べる項目（id, 表示, 押せるか）
fn items(st: Option<&Status>) -> Vec<(String, String, bool)> {
    let mut v = vec![("state".to_string(), state_line(st), false)];
    if let Some(st) = st {
        v.push(("toggle".into(), if st.up { "無効にする".into() } else { "有効にする".into() }, true));
        for s in &st.servers {
            if let (Some(u), None) = (&s.verify_url, &s.verify_url_warning) {
                let name = if s.name.is_empty() { &s.url } else { &s.name };
                v.push((format!("verify:{u}"), format!("{name}: 承認の画面を開く"), true));
            }
            for n in s.networks.iter().filter(|n| n.active) {
                v.push((format!("copy:{}", n.address), format!("{} {} をコピー", n.name, n.address), true));
            }
        }
    }
    v
}

pub fn build(app: &AppHandle) -> tauri::Result<()> {
    app.manage(TrayState::default());
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("stiti")
        .icon(Image::from_bytes(ICON_OFF)?)
        .menu(&menu(app, None)?)
        .on_menu_event(|app, e| on_menu(app, e.id().as_ref()));
    // Windows・Linux では、アイコンの左クリックでウィンドウを開く（メニューは右クリック）
    if !cfg!(target_os = "macos") {
        tray = tray.show_menu_on_left_click(false).on_tray_icon_event(|t, e| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                crate::show_main(t.app_handle());
            }
        });
    }
    tray.build(app)?;
    Ok(())
}

fn menu(app: &AppHandle, st: Option<&Status>) -> tauri::Result<Menu<Wry>> {
    let m = Menu::new(app)?;
    for (i, (id, text, enabled)) in items(st).into_iter().enumerate() {
        m.append(&MenuItem::with_id(app, id, text, enabled, None::<&str>)?)?;
        if i == 0 || i == 1 {
            m.append(&PredefinedMenuItem::separator(app)?)?;
        }
    }
    m.append(&MenuItem::with_id(app, "open", "画面を開く", true, None::<&str>)?)?;
    m.append(&PredefinedMenuItem::separator(app)?)?;
    m.append(&MenuItem::with_id(app, "quit", "終了", true, None::<&str>)?)?;
    Ok(m)
}

fn on_menu(app: &AppHandle, id: &str) {
    match id {
        "open" => crate::show_main(app),
        "quit" => app.exit(0),
        "toggle" => {
            let up = app.try_state::<TrayState>().is_some_and(|t| *crate::lock(&t.up));
            crate::set_up(!up);
        }
        _ => {
            if let Some(ip) = id.strip_prefix("copy:") {
                let _ = app.clipboard().write_text(ip.to_string());
            } else if let Some(u) = id.strip_prefix("verify:") {
                let u = u.to_string();
                tauri::async_runtime::spawn(async move {
                    if let Err(e) = crate::open_verify(u).await {
                        tracing::warn!("{e}");
                    }
                });
            }
        }
    }
}

/// デーモンの状態をトレイに映す（None ならデーモンにつながらない）. 変わったところを通知する
pub fn update(app: &AppHandle, st: Option<&Status>) {
    let Some(t) = app.try_state::<TrayState>() else { return };
    let Some(tray) = app.tray_by_id("main") else { return };
    *crate::lock(&t.up) = st.is_some_and(|s| s.up);
    let key = format!("{:?}", items(st));
    if *crate::lock(&t.menu_key) != key {
        if let Ok(m) = menu(app, st) {
            let _ = tray.set_menu(Some(m));
        }
        *crate::lock(&t.menu_key) = key;
    }
    let (name, bytes) = icon_of(st);
    if *crate::lock(&t.icon) != name {
        if let Ok(img) = Image::from_bytes(bytes) {
            let _ = tray.set_icon(Some(img));
        }
        *crate::lock(&t.icon) = name;
    }
    let _ = tray.set_tooltip(Some(format!("stiti: {}", state_line(st))));
    let mut last = crate::lock(&t.last);
    if let (Some(before), Some(now)) = (last.as_ref(), st) {
        for msg in changes(before, now) {
            let _ = app.notification().builder().title("stiti").body(msg).show();
        }
    }
    *last = st.cloned();
}

/// 知らせること: 承認が済んだ・接続が切れた
fn changes(before: &Status, now: &Status) -> Vec<String> {
    let mut v = Vec::new();
    for s in &now.servers {
        let name = if s.name.is_empty() { s.url.clone() } else { s.name.clone() };
        let Some(b) = before.servers.iter().find(|b| b.url == s.url) else { continue };
        if b.user_code.is_some() && s.user_code.is_none() && s.login_error.is_none() && s.state != ServerState::Pending
        {
            v.push(format!("{name} で、この端末が承認されました。"));
        }
        if b.state == ServerState::Connected && s.state != ServerState::Connected && now.up {
            v.push(format!("{name} との接続が切れました。つなぎ直しています。"));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use stiti_proto::local::{NetworkStatus, ServerStatus};

    fn st(state: ServerState, code: Option<&str>) -> Status {
        Status {
            up: true,
            servers: vec![ServerStatus {
                url: "https://vpn.example.com".into(),
                name: "会社".into(),
                state,
                user_code: code.map(String::from),
                verify_url: code.map(|_| "https://vpn.example.com/device".into()),
                networks: vec![NetworkStatus {
                    name: "開発".into(),
                    address: "100.80.1.2".into(),
                    active: true,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn menu_and_icons() {
        let pending = st(ServerState::Connecting, Some("ABCD-EFGH"));
        let ids: Vec<String> = items(Some(&pending)).into_iter().map(|i| i.0).collect();
        assert!(ids.contains(&"verify:https://vpn.example.com/device".to_string()));
        assert!(ids.contains(&"copy:100.80.1.2".to_string()));
        assert_eq!(icon_of(Some(&pending)).0, "busy");
        assert_eq!(icon_of(Some(&st(ServerState::Connected, None))).0, "on");
        assert_eq!(icon_of(None).0, "off");
    }

    #[test]
    fn notifications() {
        let approved = changes(&st(ServerState::Connected, Some("X")), &st(ServerState::Connected, None));
        assert!(approved[0].contains("承認されました"));
        let lost = changes(&st(ServerState::Connected, None), &st(ServerState::Connecting, None));
        assert!(lost[0].contains("接続が切れました"));
        assert!(changes(&st(ServerState::Connected, None), &st(ServerState::Connected, None)).is_empty());
    }
}
