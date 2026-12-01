//! 状態ファイル（サーバーの一覧・端末のトークン・ノード鍵の秘密鍵）. デーモンだけが読める（0600）.
//!
//! 親のフォルダは、自分で作ったときだけ 0700 にする（Windows は SYSTEM・Administrators だけの ACL）.
//! すでにあるフォルダは確かめるだけにし、ほかの利用者が書き換えられるなら断る（`--state /tmp/x` で /tmp を壊さない）.

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// 状態ファイルの場所. 環境変数 `STITI_STATE` で変えられる（開発用）
pub fn default_path() -> PathBuf {
    if let Ok(p) = std::env::var("STITI_STATE")
        && !p.is_empty()
    {
        return PathBuf::from(p);
    }
    system_path()
}

/// 環境変数を見ない既定の場所
pub fn system_path() -> PathBuf {
    if cfg!(target_os = "macos") {
        PathBuf::from("/Library/Application Support/stiti/state.json")
    } else if cfg!(windows) {
        program_data().join("stiti").join("state.json")
    } else {
        PathBuf::from("/var/lib/stiti/state.json")
    }
}

/// %ProgramData%（Windows. 環境変数ではなく、OS に聞く）
#[cfg(windows)]
fn program_data() -> PathBuf {
    stiti_proto::winsec::program_data().unwrap_or_else(|_| PathBuf::from(r"C:\ProgramData"))
}

#[cfg(not(windows))]
fn program_data() -> PathBuf {
    PathBuf::new()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct State {
    /// 全体が有効か
    #[serde(default = "yes")]
    pub up: bool,
    #[serde(default)]
    pub servers: Vec<ServerEntry>,
    /// ノード鍵を自動で取り替える間隔（日）. なければ取り替えない（既定）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_rotate_days: Option<u32>,
    /// 全体で足した、受け入れる仮想のネットワークの範囲（既定の 100.64.0.0/10 のほか）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_cidrs: Vec<String>,
    /// 前に使っていたネットワーク（CIDR が重なったとき優先する）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_networks: Vec<ActiveNetwork>,
}

impl Default for State {
    fn default() -> Self {
        State {
            up: true,
            servers: Vec::new(),
            auto_rotate_days: None,
            allowed_cidrs: Vec::new(),
            active_networks: Vec::new(),
        }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ActiveNetwork {
    pub server: String,
    pub network: String,
    pub cidr: String,
}

/// 登録済みのサーバー 1 つ
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerEntry {
    /// サーバーの URL（末尾の / なし）
    pub url: String,
    #[serde(default)]
    pub name: String,
    pub device_id: String,
    /// 端末のトークン（stitid_...）
    pub token: String,
    /// ノード鍵の秘密鍵（base64）. このファイルの外に出さない
    pub private_key: String,
    /// 取り替えの途中の新しい秘密鍵（サーバーに送る前に保存する. 送れたら private_key と入れ替える）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_private_key: Option<String>,
    /// ノード鍵を作った時刻（UNIX 秒. 自動の取り替えに使う）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_created_at: Option<u64>,
    /// ネットワークごとの使う・使わない（ない ID は使う）
    #[serde(default)]
    pub networks: BTreeMap<String, bool>,
    /// 平文の http・ws を許す（`stiti login --allow-insecure-http`. 試験用）
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub allow_insecure_http: bool,
    /// このサーバーで足した、受け入れる仮想のネットワークの範囲
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_cidrs: Vec<String>,
}

// 秘密鍵とトークンをログに出さない
impl std::fmt::Debug for ServerEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServerEntry")
            .field("url", &self.url)
            .field("name", &self.name)
            .field("device_id", &self.device_id)
            .field("networks", &self.networks)
            .field("allow_insecure_http", &self.allow_insecure_http)
            .field("allowed_cidrs", &self.allowed_cidrs)
            .field("key_created_at", &self.key_created_at)
            .field("rotating", &self.pending_private_key.is_some())
            .finish_non_exhaustive()
    }
}

impl ServerEntry {
    /// 平文の http・ws を許すか（状態ファイルの印か、環境変数 STITI_ALLOW_HTTP=1）
    pub fn allow_http(&self) -> bool {
        self.allow_insecure_http || stiti_proto::urls::allow_http_env()
    }

    pub fn network_enabled(&self, id: &str) -> bool {
        self.networks.get(id).copied().unwrap_or(true)
    }
}

impl State {
    /// 読む. 壊れていれば横に退避して空で始め、その知らせを返す
    pub fn load(path: &Path) -> Result<(State, Option<String>)> {
        let b = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((State::default(), None)),
            Err(e) => return Err(e).with_context(|| format!("状態ファイルを読めません: {}", path.display())),
        };
        match serde_json::from_slice(&b) {
            Ok(s) => Ok((s, None)),
            Err(e) => {
                let aside = path.with_extension(format!("json.broken-{}", stiti_proto::local::now_secs()));
                std::fs::rename(path, &aside)
                    .with_context(|| format!("壊れた状態ファイルを退避できません: {}", path.display()))?;
                let msg = format!(
                    "状態ファイルが壊れていたので {} に退避し、空で始めました（{e}）. サーバーにログインし直してください",
                    aside.display()
                );
                tracing::error!("{msg}");
                Ok((State::default(), Some(msg)))
            }
        }
    }

    /// 書き込む. 一時ファイルを作るときから 0600 にして書き、fsync してから rename で置き換える
    /// （途中で落ちても、古いか新しいかのどちらかが残る. 書いている途中の中身を読まれない）
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().context("状態ファイルの場所が正しくありません")?;
        // フォルダの確かめ（と Windows の ACL）は起動のとき（Daemon::start）にする. なくなっていたら作り直す
        if !dir.as_os_str().is_empty() && !dir.exists() {
            prepare_dir(dir)?;
        }
        let tmp = path.with_extension(format!("json.tmp{}", std::process::id()));
        let body = serde_json::to_vec_pretty(self)?;
        let r = write_private(&tmp, &body)
            .with_context(|| format!("状態ファイルを書けません: {}", tmp.display()))
            .and_then(|()| {
                std::fs::rename(&tmp, path)
                    .with_context(|| format!("状態ファイルを置き換えられません: {}", path.display()))
            });
        if r.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        r?;
        sync_dir(dir);
        Ok(())
    }

    pub fn server(&self, url: &str) -> Option<&ServerEntry> {
        self.servers.iter().find(|s| s.url == url)
    }

    pub fn server_mut(&mut self, url: &str) -> Option<&mut ServerEntry> {
        self.servers.iter_mut().find(|s| s.url == url)
    }
}

/// 状態のフォルダを用意する. なければ作って自分だけのものにし、あれば確かめるだけ
pub fn prepare_dir(dir: &Path) -> Result<()> {
    let dir = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    if !dir.exists() {
        std::fs::create_dir_all(dir).with_context(|| format!("フォルダを作れません: {}", dir.display()))?;
        restrict_new_dir(dir)?;
        return Ok(());
    }
    check_dir(dir)
}

#[cfg(unix)]
fn restrict_new_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    Ok(())
}

#[cfg(windows)]
fn restrict_new_dir(dir: &Path) -> Result<()> {
    stiti_proto::winsec::protect(dir, true)
        .with_context(|| format!("フォルダの ACL を付けられません: {}", dir.display()))
}

/// すでにあるフォルダを確かめる. 持ち主が自分でない・ほかの利用者が書けるなら断る（sticky の /tmp などは警告だけ）
#[cfg(unix)]
fn check_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(dir).with_context(|| format!("フォルダを読めません: {}", dir.display()))?;
    // SAFETY: 引数のない読むだけの関数
    let me = unsafe { libc::geteuid() };
    let writable_by_others = m.mode() & 0o022 != 0;
    let sticky = m.mode() & 0o1000 != 0;
    if m.uid() != me && m.uid() != 0 {
        bail!("状態のフォルダの持ち主がほかの利用者です（{}）. 安全な場所を --state で選んでください", dir.display());
    }
    if writable_by_others {
        if !sticky {
            bail!(
                "状態のフォルダにほかの利用者が書けます（{}）. 権限を直すか、--state で別の場所を選んでください",
                dir.display()
            );
        }
        tracing::warn!("状態のフォルダ {} はほかの利用者も使う場所です（開発用だけにしてください）", dir.display());
    }
    Ok(())
}

/// Windows: 持ち主が SYSTEM か Administrators でなければ断る. 既定の場所なら ACL を付け直す
#[cfg(windows)]
fn check_dir(dir: &Path) -> Result<()> {
    if !stiti_proto::winsec::owner_is_admin(dir)
        .with_context(|| format!("フォルダを確かめられません: {}", dir.display()))?
    {
        bail!("状態のフォルダの持ち主が SYSTEM・Administrators ではありません（{}）", dir.display());
    }
    if system_path().parent() == Some(dir) {
        stiti_proto::winsec::protect(dir, true)
            .with_context(|| format!("フォルダの ACL を付けられません: {}", dir.display()))?;
    }
    Ok(())
}

/// 新しいファイルを作って書く（前に残った一時ファイルは消してから作る. 作るときから 0600. リンクはたどらない）
fn write_private(path: &Path, body: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let _ = std::fs::remove_file(path);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut f = o.open(path)?;
    f.write_all(body)?;
    f.sync_all()
}

/// rename を確かなものにする（フォルダの中身を書き出す）
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// テスト用の秘密（status やログに出ないことを確かめる）
#[cfg(test)]
pub const SECRET_TOKEN: &str = "stitid_secret_token_for_test";
#[cfg(test)]
pub const SECRET_KEY: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";

#[cfg(test)]
pub fn sample_entry() -> ServerEntry {
    ServerEntry {
        url: "https://vpn.example.com".into(),
        name: "会社".into(),
        device_id: "d".into(),
        token: SECRET_TOKEN.into(),
        private_key: SECRET_KEY.into(),
        pending_private_key: None,
        key_created_at: None,
        networks: BTreeMap::new(),
        allow_insecure_http: false,
        allowed_cidrs: Vec::new(),
    }
}

/// テスト用の、自分だけのフォルダ
#[cfg(test)]
pub fn test_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("stiti-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_and_load() {
        let dir = test_dir("state");
        let path = dir.join("state.json");
        let mut s = State::default();
        let mut e = sample_entry();
        e.networks.insert("n1".into(), false);
        s.servers.push(e);
        s.save(&path).unwrap();
        // 上書きしても 0600 のまま. 一時ファイルは残らない
        s.save(&path).unwrap();
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700,
                "自分で作ったフォルダは 0700"
            );
        }
        let (l, msg) = State::load(&path).unwrap();
        assert!(l.up && msg.is_none());
        let e = l.server("https://vpn.example.com").unwrap();
        assert!(!e.network_enabled("n1") && e.network_enabled("n2"));
        // Debug に秘密を出さない
        let d = format!("{e:?}");
        assert!(!d.contains(SECRET_KEY) && !d.contains(SECRET_TOKEN));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn broken_file_is_moved_aside() {
        let dir = test_dir("broken");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, b"{ not json").unwrap();
        let (s, msg) = State::load(&path).unwrap();
        assert_eq!(s, State::default());
        assert!(msg.unwrap().contains("退避"));
        assert!(!path.exists());
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "退避したファイルが残る");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn existing_dir_is_only_checked() {
        use std::os::unix::fs::PermissionsExt;
        let dir = test_dir("existing");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        State::default().save(&dir.join("state.json")).unwrap();
        assert_eq!(std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777, 0o755, "あるフォルダは変えない");
        // ほかの利用者が書けるフォルダ（sticky なし）は断る
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(prepare_dir(&dir).is_err(), "起動のときに断る");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }
}
