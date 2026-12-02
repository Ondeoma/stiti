//! OS のサービスへの登録（`stitid install` / `stitid uninstall`）.
//!
//! - Linux: systemd の unit（`/etc/systemd/system/stitid.service`）
//! - macOS: launchd の LaunchDaemon（`/Library/LaunchDaemons/jp.ondeoma.stiti.plist`）
//! - Windows: サービス（`stitid`. sc.exe で登録し、`stitid service` で動く）
//!
//! どれも、起動時に上がり、落ちたら立ち上げ直す. 手順は [`Step`] の並びにしてから実行する（`--dry-run` で表示だけ）.

use anyhow::{Context, Result, bail};
use std::fmt;
use std::path::{Path, PathBuf};

/// サービスの名前（Windows・systemd）
pub const SERVICE_NAME: &str = "stitid";
/// launchd のラベル
pub const LAUNCHD_LABEL: &str = "jp.ondeoma.stiti";
/// ローカルの API を使えるグループ
pub const GROUP: &str = "stiti";

const USAGE: &str = "使い方: stitid install|uninstall [--dry-run] [--user <利用者>]

  install    デーモンを OS のサービスとして登録し、起動する（管理者の権限で）
  uninstall  サービスを止めて登録を消す（状態ファイルとグループは残す）
  --dry-run  することを表示するだけ
  --user     グループ stiti に入れる利用者（既定: sudo した利用者）";

pub struct Opts {
    pub dry_run: bool,
    pub user: Option<String>,
}

impl Opts {
    pub fn parse(args: &[String]) -> Result<Opts> {
        let mut o =
            Opts { dry_run: false, user: std::env::var("SUDO_USER").ok().filter(|u| !u.is_empty() && u != "root") };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--dry-run" => o.dry_run = true,
                "--user" => o.user = Some(it.next().context(USAGE)?.clone()),
                "-h" | "--help" => bail!("{USAGE}"),
                _ => bail!("分からない引数です: {a}\n{USAGE}"),
            }
        }
        if let Some(u) = &o.user
            && !u.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        {
            bail!("利用者の名前が正しくありません: {u}");
        }
        Ok(o)
    }
}

/// 手順 1 つ
#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    /// 実行ファイルを置く（一時ファイルに写してから置き換える. Linux・macOS は動いているものも置き換えられる. Windows は止めてから）
    Copy {
        from: PathBuf,
        to: PathBuf,
    },
    /// 設定のファイルを書く（0644. Windows では使わない）
    #[cfg_attr(windows, allow(dead_code))]
    Write {
        path: PathBuf,
        body: String,
    },
    /// ログのファイルを、なければ作り、root だけが読めるようにする（launchd のログ）
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Touch(PathBuf),
    Remove(PathBuf),
    /// フォルダが空なら消す（%ProgramFiles%\stiti・/opt/stiti/bin）
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    RemoveEmptyDir(PathBuf),
    /// コマンドを実行する. `may_fail` なら失敗しても続ける
    Run {
        cmd: String,
        args: Vec<String>,
        may_fail: bool,
    },
    /// 待つ（Windows でサービスが止まるのを待つ）
    #[cfg_attr(not(windows), allow(dead_code))]
    Sleep(u64),
}

impl fmt::Display for Step {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Step::Copy { from, to } => write!(f, "置く: {} → {}", from.display(), to.display()),
            Step::Write { path, .. } => write!(f, "書く: {}", path.display()),
            Step::Touch(p) => write!(f, "ログを用意する（root だけが読める）: {}", p.display()),
            Step::Remove(p) => write!(f, "消す: {}", p.display()),
            Step::RemoveEmptyDir(p) => write!(f, "空なら消す: {}", p.display()),
            Step::Run { cmd, args, may_fail } => {
                write!(f, "実行: {cmd} {}{}", args.join(" "), if *may_fail { "（失敗してもよい）" } else { "" })
            }
            Step::Sleep(s) => write!(f, "{s} 秒待つ"),
        }
    }
}

fn run(cmd: &str, args: &[&str]) -> Step {
    Step::Run { cmd: cmd.into(), args: args.iter().map(|s| s.to_string()).collect(), may_fail: false }
}

fn try_run(cmd: &str, args: &[&str]) -> Step {
    Step::Run { cmd: cmd.into(), args: args.iter().map(|s| s.to_string()).collect(), may_fail: true }
}

/// 入れるもの
pub struct Files {
    /// デーモン（自分）
    pub exe: PathBuf,
    /// 同じフォルダの CLI（あれば一緒に入れる）
    pub cli: Option<PathBuf>,
}

impl Files {
    fn find() -> Result<Files> {
        let exe = std::env::current_exe().context("自分の実行ファイルの場所が分かりません")?;
        let name = if cfg!(windows) { "stiti.exe" } else { "stiti" };
        let cli = exe.parent().map(|d| d.join(name)).filter(|p| p.is_file());
        Ok(Files { exe, cli })
    }
}

pub fn install(o: &Opts) -> Result<()> {
    let files = Files::find()?;
    #[cfg(windows)]
    if !files.exe.with_file_name("wintun.dll").is_file() {
        bail!("stitid.exe と同じフォルダに wintun.dll がありません（開発元の署名付きのものを置いてください）");
    }
    if files.cli.is_none() {
        println!("注意: 同じフォルダに CLI（stiti）がないので、デーモンだけを入れます");
    }
    execute(&install_steps(&files, o.user.as_deref(), group_exists(GROUP)), o.dry_run)?;
    if !o.dry_run {
        println!("{SERVICE_NAME} をサービスとして登録し、起動しました");
        #[cfg(windows)]
        if files.cli.is_some() {
            println!(
                "CLI は {} にあります. システムの PATH に足したので、新しく開いたターミナルで stiti が使えます",
                program_dir().join("stiti.exe").display()
            );
            println!("（足せなかったときは、システムの環境変数 Path に {} を足してください）", program_dir().display());
        }
        if let Some(u) = &o.user {
            println!("利用者 {u} をグループ {GROUP} に入れました（入り直すと stiti・画面が使えます）");
        }
    }
    Ok(())
}

pub fn uninstall(o: &Opts) -> Result<()> {
    execute(&uninstall_steps(), o.dry_run)?;
    if !o.dry_run {
        println!("サービスを止めて、登録を消しました. 状態ファイルとグループ {GROUP} は残しています");
    }
    Ok(())
}

fn execute(steps: &[Step], dry_run: bool) -> Result<()> {
    if dry_run {
        for s in steps {
            println!("{s}");
        }
        return Ok(());
    }
    check_admin()?;
    for s in steps {
        tracing::info!("{s}");
        do_step(s).with_context(|| format!("できませんでした: {s}"))?;
    }
    Ok(())
}

fn do_step(s: &Step) -> Result<()> {
    match s {
        Step::Copy { from, to } => {
            if same_file(from, to) {
                return Ok(());
            }
            put_file(to, &std::fs::read(from)?, 0o755)?;
        }
        Step::Write { path, body } => put_file(path, body.as_bytes(), 0o644)?,
        Step::Touch(p) => touch_private(p)?,
        Step::Remove(p) => match std::fs::remove_file(p) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
            _ => {}
        },
        Step::Run { cmd, args, may_fail } => {
            // 決まった場所のコマンドを、決まった PATH で動かす（PATH や読み込むライブラリを差し替えられない）
            let mut c = std::process::Command::new(cmd);
            c.args(args).env("PATH", safe_path());
            for v in ["LD_PRELOAD", "LD_LIBRARY_PATH", "DYLD_INSERT_LIBRARIES", "DYLD_LIBRARY_PATH", "PSModulePath"] {
                c.env_remove(v);
            }
            let st = c.status();
            match st {
                Ok(st) if st.success() => {}
                _ if *may_fail => {}
                Ok(st) => bail!("{cmd} が失敗しました（{st}）"),
                Err(e) => bail!("{cmd} を実行できません: {e}"),
            }
        }
        Step::RemoveEmptyDir(p) => {
            // 空でない・ないときは残す（ほかのものを消さない）
            let _ = std::fs::remove_dir(p);
        }
        Step::Sleep(secs) => std::thread::sleep(std::time::Duration::from_secs(*secs)),
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
}

/// 子のプロセスの PATH
#[cfg(windows)]
fn safe_path() -> String {
    let s = system32();
    format!(r"{};{}\WindowsPowerShell\v1.0", s.display(), s.display())
}

#[cfg(not(windows))]
fn safe_path() -> String {
    "/usr/sbin:/usr/bin:/sbin:/bin".to_string()
}

/// System32（環境変数ではなく、OS に聞く）
#[cfg(windows)]
fn system32() -> PathBuf {
    stiti_proto::winsec::system_dir().unwrap_or_else(|_| PathBuf::from(r"C:\Windows\System32"))
}

/// ファイルを置く: 安全なフォルダ（root のもので、ほかの利用者が書けない）に、一時ファイルを create_new・O_NOFOLLOW で作り、
/// 持ち主を root にし、権限を付けてから rename する
fn put_file(to: &Path, data: &[u8], mode: u32) -> Result<()> {
    use std::io::Write;
    let dir = to.parent().context("置く場所が正しくありません")?;
    ensure_safe_dir(dir)?;
    let name = to.file_name().context("置く場所が正しくありません")?.to_string_lossy().into_owned();
    let tmp = dir.join(format!(".{name}.tmp-{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let r = (|| -> Result<()> {
        let mut f = o.open(&tmp)?;
        f.write_all(data)?;
        own_by_root(&f, mode)?;
        f.sync_all()?;
        std::fs::rename(&tmp, to)?;
        Ok(())
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// 持ち主を root:root（macOS は root:wheel. どちらも gid 0）にし、権限を付ける
#[cfg(unix)]
fn own_by_root(f: &std::fs::File, mode: u32) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::os::unix::fs::fchown(f, Some(0), Some(0))?;
    f.set_permissions(std::fs::Permissions::from_mode(mode))?;
    Ok(())
}

#[cfg(not(unix))]
fn own_by_root(_f: &std::fs::File, _mode: u32) -> Result<()> {
    Ok(())
}

/// ログのファイル: なければ作る（リンクはたどらない）. root だけが読み書きできるようにする
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn touch_private(p: &Path) -> Result<()> {
    if let Some(dir) = p.parent() {
        ensure_safe_dir(dir)?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let f = o.open(p)?;
    own_by_root(&f, 0o600)
}

/// フォルダを用意し、root のもので、ほかの利用者が書けないことを、上のフォルダまで確かめる
#[cfg(unix)]
fn ensure_safe_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if !dir.exists() {
        if let Some(parent) = dir.parent() {
            ensure_safe_dir(parent)?;
        }
        std::fs::create_dir(dir).with_context(|| format!("フォルダを作れません: {}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))?;
    }
    let mut cur = Some(dir);
    while let Some(d) = cur {
        let m = std::fs::metadata(d).with_context(|| format!("フォルダを読めません: {}", d.display()))?;
        if m.uid() != 0 || m.mode() & 0o022 != 0 {
            bail!(
                "{} は root 以外が書き換えられるので、ここには置きません（持ち主 uid {}・権限 {:o}）",
                d.display(),
                m.uid(),
                m.mode() & 0o7777
            );
        }
        cur = d.parent();
    }
    Ok(())
}

/// Windows: フォルダを用意し、持ち主が SYSTEM・Administrators かを確かめ、ACL（利用者は読む・動かすだけ）を付ける
#[cfg(not(unix))]
fn ensure_safe_dir(dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir).with_context(|| format!("フォルダを作れません: {}", dir.display()))?;
    if !stiti_proto::winsec::owner_is_admin(dir)? {
        bail!("{} の持ち主が SYSTEM・Administrators ではないので、ここには置きません", dir.display());
    }
    stiti_proto::winsec::protect_program_dir(dir)
        .with_context(|| format!("フォルダの ACL を付けられません: {}", dir.display()))?;
    Ok(())
}

#[cfg(unix)]
fn check_admin() -> Result<()> {
    // SAFETY: 引数のない読むだけの関数
    if unsafe { libc::geteuid() } != 0 {
        bail!("管理者の権限が要ります（sudo stitid install / uninstall）");
    }
    Ok(())
}

#[cfg(not(unix))]
fn check_admin() -> Result<()> {
    // Windows: 管理者でなければ sc.exe が失敗する（そのときのエラーを出す）
    Ok(())
}

#[cfg(unix)]
fn group_exists(name: &str) -> bool {
    let Ok(c) = std::ffi::CString::new(name) else { return false };
    // SAFETY: NUL で終わる文字列. 結果は null かどうかだけを見る
    unsafe { !libc::getgrnam(c.as_ptr()).is_null() }
}

#[cfg(not(unix))]
fn group_exists(_name: &str) -> bool {
    false
}

// ---- Linux（systemd） ----

/// デーモンと CLI の置き場所. どちらも root だけが書けるフォルダ（置く前に確かめる）
#[cfg(target_os = "linux")]
const BIN: &str = "/usr/local/sbin/stitid";
#[cfg(target_os = "linux")]
const CLI: &str = "/usr/local/bin/stiti";
#[cfg(target_os = "linux")]
const GROUPADD: &str = "/usr/sbin/groupadd";
#[cfg(target_os = "linux")]
const USERMOD: &str = "/usr/sbin/usermod";

/// systemctl の場所（/usr/bin か /bin）
#[cfg(target_os = "linux")]
fn systemctl() -> &'static str {
    if Path::new("/usr/bin/systemctl").exists() { "/usr/bin/systemctl" } else { "/bin/systemctl" }
}

/// 実行ファイルを置く（Linux・macOS）
#[cfg(unix)]
fn copy_bins(f: &Files) -> Vec<Step> {
    let mut v = vec![Step::Copy { from: f.exe.clone(), to: BIN.into() }];
    if let Some(c) = &f.cli {
        v.push(Step::Copy { from: c.clone(), to: CLI.into() });
    }
    v
}
#[cfg(target_os = "linux")]
const UNIT: &str = "/etc/systemd/system/stitid.service";

/// systemd の unit（Linux のほかではテストだけが使う）
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn systemd_unit(bin: &str) -> String {
    format!(
        "[Unit]
Description=stiti（WireGuard の VPN）のデーモン
After=network-online.target
Wants=network-online.target
# 落ちたら何度でも立ち上げ直す（回数で止めない）
StartLimitIntervalSec=0

[Service]
Type=simple
ExecStart={bin}
Environment=RUST_LOG=info
Restart=always
RestartSec=2
# 状態のフォルダ（/var/lib/stiti. 0700）. ほかは読むだけにする
StateDirectory=stiti
StateDirectoryMode=0700
ProtectSystem=strict
ReadWritePaths=/run
ProtectHome=yes
PrivateTmp=yes
NoNewPrivileges=yes
# TUN と経路（NET_ADMIN）・ソケットのグループ（CHOWN）だけ
CapabilityBoundingSet=CAP_NET_ADMIN CAP_CHOWN CAP_FOWNER CAP_DAC_OVERRIDE
ProtectKernelModules=yes
ProtectControlGroups=yes
RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6 AF_NETLINK
LockPersonality=yes

[Install]
WantedBy=multi-user.target
"
    )
}

#[cfg(target_os = "linux")]
fn install_steps(f: &Files, user: Option<&str>, group: bool) -> Vec<Step> {
    let mut v = copy_bins(f);
    if !group {
        v.push(run(GROUPADD, &["--system", GROUP]));
    }
    if let Some(u) = user {
        v.push(run(USERMOD, &["-aG", GROUP, u]));
    }
    let sc = systemctl();
    v.push(Step::Write { path: UNIT.into(), body: systemd_unit(BIN) });
    v.push(run(sc, &["daemon-reload"]));
    v.push(run(sc, &["enable", "stitid.service"]));
    // 入れ直したときも、新しい実行ファイルで動かす
    v.push(run(sc, &["restart", "stitid.service"]));
    v
}

#[cfg(target_os = "linux")]
fn uninstall_steps() -> Vec<Step> {
    let sc = systemctl();
    vec![
        try_run(sc, &["disable", "--now", "stitid.service"]),
        Step::Remove(UNIT.into()),
        run(sc, &["daemon-reload"]),
        Step::Remove(BIN.into()),
        Step::Remove(CLI.into()),
    ]
}

// ---- macOS（launchd） ----

#[cfg(target_os = "macos")]
const PLIST: &str = "/Library/LaunchDaemons/jp.ondeoma.stiti.plist";
/// デーモンは root だけが書ける /Library/PrivilegedHelperTools に置く（/usr/local の下は、利用者が書けるフォルダになっていることがある）
#[cfg(target_os = "macos")]
const BIN: &str = "/Library/PrivilegedHelperTools/stitid";
/// CLI は /opt/stiti/bin に置き、/etc/paths.d で PATH に足す
#[cfg(target_os = "macos")]
const CLI_DIR: &str = "/opt/stiti/bin";
#[cfg(target_os = "macos")]
const CLI: &str = "/opt/stiti/bin/stiti";
#[cfg(target_os = "macos")]
const PATHS_D: &str = "/etc/paths.d/stiti";
#[cfg(target_os = "macos")]
const LOG: &str = "/var/log/stitid.log";
#[cfg(target_os = "macos")]
const LAUNCHCTL: &str = "/bin/launchctl";
#[cfg(target_os = "macos")]
const DSEDITGROUP: &str = "/usr/sbin/dseditgroup";

/// launchd の LaunchDaemon の plist（macOS のほかではテストだけが使う）
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn launchd_plist(bin: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{LAUNCHD_LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>{bin}</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>2</integer>
  <key>EnvironmentVariables</key>
  <dict>
    <key>RUST_LOG</key>
    <string>info</string>
  </dict>
  <key>StandardOutPath</key>
  <string>/var/log/stitid.log</string>
  <key>StandardErrorPath</key>
  <string>/var/log/stitid.log</string>
  <key>Umask</key>
  <integer>63</integer>
</dict>
</plist>
"#
    )
}

#[cfg(target_os = "macos")]
fn install_steps(f: &Files, user: Option<&str>, group: bool) -> Vec<Step> {
    let mut v = copy_bins(f);
    if f.cli.is_some() {
        v.push(Step::Write { path: PATHS_D.into(), body: format!("{CLI_DIR}\n") });
    }
    if !group {
        v.push(run(DSEDITGROUP, &["-o", "create", "-r", "stiti", GROUP]));
    }
    if let Some(u) = user {
        v.push(run(DSEDITGROUP, &["-o", "edit", "-a", u, "-t", "user", GROUP]));
    }
    let target = format!("system/{LAUNCHD_LABEL}");
    // 入れ直したときは、前のものを止めてから
    v.push(try_run(LAUNCHCTL, &["bootout", &target]));
    v.push(Step::Touch(LOG.into()));
    v.push(Step::Write { path: PLIST.into(), body: launchd_plist(BIN) });
    v.push(run(LAUNCHCTL, &["enable", &target]));
    v.push(run(LAUNCHCTL, &["bootstrap", "system", PLIST]));
    v
}

#[cfg(target_os = "macos")]
fn uninstall_steps() -> Vec<Step> {
    vec![
        try_run(LAUNCHCTL, &["bootout", &format!("system/{LAUNCHD_LABEL}")]),
        Step::Remove(PLIST.into()),
        Step::Remove(BIN.into()),
        Step::Remove(CLI.into()),
        Step::Remove(PATHS_D.into()),
        Step::RemoveEmptyDir(CLI_DIR.into()),
        Step::RemoveEmptyDir("/opt/stiti".into()),
    ]
}

// ---- Windows（サービス） ----

#[cfg(windows)]
fn sc() -> String {
    system32().join("sc.exe").display().to_string()
}

/// %ProgramFiles%\stiti（環境変数ではなく、OS に聞く）
#[cfg(windows)]
fn program_dir() -> PathBuf {
    stiti_proto::winsec::program_files().unwrap_or_else(|_| PathBuf::from(r"C:\Program Files")).join("stiti")
}

#[cfg(windows)]
fn install_steps(f: &Files, _user: Option<&str>, _group: bool) -> Vec<Step> {
    let dir = program_dir();
    let bin = dir.join("stitid.exe");
    let mut v = vec![try_run(&sc(), &["stop", SERVICE_NAME]), wait_stopped()];
    v.push(Step::Copy { from: f.exe.clone(), to: bin.clone() });
    // wintun.dll（TUN）は実行ファイルの隣に置く（install の前に、あることを確かめている）
    v.push(Step::Copy { from: f.exe.with_file_name("wintun.dll"), to: dir.join("wintun.dll") });
    // CLI を置き、フォルダをシステムの PATH に足す
    if let Some(c) = &f.cli {
        v.push(Step::Copy { from: c.clone(), to: dir.join("stiti.exe") });
        v.push(powershell(&path_script(&dir, true)));
    }
    let bin_path = format!("\"{}\" service", bin.display());
    v.push(try_run(&sc(), &["delete", SERVICE_NAME]));
    v.push(run(&sc(), &["create", SERVICE_NAME, "binPath=", &bin_path, "start=", "auto", "DisplayName=", "stiti"]));
    v.push(try_run(&sc(), &["description", SERVICE_NAME, "stiti（WireGuard の VPN）のデーモン"]));
    // 落ちたら 2 秒後に立ち上げ直す（失敗の数え直しは 1 日）
    v.push(run(
        &sc(),
        &["failure", SERVICE_NAME, "reset=", "86400", "actions=", "restart/2000/restart/2000/restart/2000"],
    ));
    v.push(run(&sc(), &["start", SERVICE_NAME]));
    v
}

#[cfg(windows)]
fn uninstall_steps() -> Vec<Step> {
    let dir = program_dir();
    vec![
        try_run(&sc(), &["stop", SERVICE_NAME]),
        wait_stopped(),
        run(&sc(), &["delete", SERVICE_NAME]),
        powershell(&path_script(&dir, false)),
        Step::Remove(dir.join("wintun.dll")),
        Step::Remove(dir.join("stiti.exe")),
        Step::Remove(dir.join("stitid.exe")),
        Step::RemoveEmptyDir(dir),
    ]
}

/// サービスが止まるのを 30 秒まで待つ（sc stop は待たない. 動いている exe は置き換えられない）
#[cfg(windows)]
fn wait_stopped() -> Step {
    powershell(&format!(
        "$s = Get-Service -Name {SERVICE_NAME} -ErrorAction SilentlyContinue; if ($s) {{ $s.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(30)) }}"
    ))
}

#[cfg(windows)]
fn powershell(script: &str) -> Step {
    // PATH に足せなくても、サービスの登録は続ける（足し方は install の後に表示する）
    let ps = system32().join(r"WindowsPowerShell\v1.0\powershell.exe").display().to_string();
    try_run(&ps, &["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-Command", script])
}

/// システムの PATH（レジストリの値. %SystemRoot% などは展開しないまま）に `dir` を足す・外す PowerShell.
/// 最後の SetEnvironmentVariable は、変わったことを知らせる（WM_SETTINGCHANGE. 新しく開くターミナルに効く）ためだけ
#[cfg_attr(not(windows), allow(dead_code))]
fn path_script(dir: &Path, add: bool) -> String {
    let d = dir.display().to_string().replace('\'', "''");
    let key = r"HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
    let change = if add {
        "if ($parts -notcontains $d) { $parts += $d }"
    } else {
        "$parts = @($parts | Where-Object { $_ -ne $d })"
    };
    format!(
        "$d = '{d}'; $k = Get-Item '{key}'; \
         $p = $k.GetValue('Path', '', 'DoNotExpandEnvironmentNames'); \
         $parts = @($p -split ';' | Where-Object {{ $_ -ne '' }}); {change}; \
         Set-ItemProperty -Path '{key}' -Name Path -Type ExpandString -Value ($parts -join ';'); \
         [Environment]::SetEnvironmentVariable('STITI_PATH_CHANGED', $null, 'Machine')"
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn install_steps(_f: &Files, _user: Option<&str>, _group: bool) -> Vec<Step> {
    Vec::new()
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn uninstall_steps() -> Vec<Step> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_restarts() {
        let u = systemd_unit("/usr/local/sbin/stitid");
        assert!(u.contains("ExecStart=/usr/local/sbin/stitid"));
        assert!(u.contains("Restart=always") && u.contains("WantedBy=multi-user.target"));
        let p = launchd_plist("/usr/local/sbin/stitid");
        assert!(p.contains("<string>jp.ondeoma.stiti</string>"));
        assert!(p.contains("<key>KeepAlive</key>\n  <true/>") && p.contains("<key>RunAtLoad</key>\n  <true/>"));
    }

    #[test]
    fn steps() {
        let f = Files { exe: "/tmp/stitid".into(), cli: Some("/tmp/stiti".into()) };
        let s = install_steps(&f, Some("alice"), false);
        assert!(!s.is_empty());
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            let text: Vec<String> = s.iter().map(|x| x.to_string()).collect();
            assert!(matches!(&s[0], Step::Copy { to, .. } if to == Path::new(BIN)));
            // CLI も一緒に入れ、uninstall で消す
            assert!(s.contains(&Step::Copy { from: "/tmp/stiti".into(), to: CLI.into() }));
            assert!(uninstall_steps().contains(&Step::Remove(CLI.into())));
            assert!(text.iter().any(|t| t.contains("alice") && t.contains(GROUP)), "{text:?}");
            // グループがあれば作らない. CLI がなければデーモンだけ
            let again = install_steps(&Files { exe: f.exe.clone(), cli: None }, None, true);
            assert!(again.len() < s.len());
            assert!(!again.iter().any(|x| matches!(x, Step::Copy { to, .. } if to == Path::new(CLI))));
        }
        #[cfg(windows)]
        {
            let u = uninstall_steps();
            assert!(matches!(u.last(), Some(Step::RemoveEmptyDir(_))), "フォルダは最後に、空なら消す");
            assert!(s.iter().any(|x| x.to_string().contains("stiti.exe")));
        }
        assert!(!uninstall_steps().is_empty());
        assert!(Opts::parse(&["--user".into(), "bad name".into()]).is_err());
        let o = Opts::parse(&["--dry-run".into(), "--user".into(), "bob".into()]).unwrap();
        assert!(o.dry_run && o.user.as_deref() == Some("bob"));
    }

    #[test]
    fn path_script_adds_and_removes() {
        let add = path_script(Path::new(r"C:\Program Files\stiti"), true);
        assert!(add.contains(r"$d = 'C:\Program Files\stiti'") && add.contains("-notcontains"));
        assert!(add.contains("DoNotExpandEnvironmentNames") && add.contains("ExpandString"));
        let rm = path_script(Path::new(r"C:\O'Brien\stiti"), false);
        assert!(rm.contains("'C:\\O''Brien\\stiti'") && rm.contains("Where-Object { $_ -ne $d }"), "{rm}");
    }

    #[cfg(unix)]
    #[test]
    fn refuses_dirs_writable_by_others() {
        // 利用者のフォルダ（root のものでない）には置かない
        let dir = crate::state::test_dir("install");
        std::fs::create_dir_all(&dir).unwrap();
        let e = put_file(&dir.join("stitid"), b"x", 0o755).unwrap_err();
        assert!(format!("{e:#}").contains("root 以外"), "{e:#}");
        assert!(!dir.join("stitid").exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn commands_are_absolute() {
        let f = Files { exe: "/tmp/stitid".into(), cli: None };
        for s in install_steps(&f, Some("alice"), false).iter().chain(uninstall_steps().iter()) {
            if let Step::Run { cmd, .. } = s {
                assert!(Path::new(cmd).is_absolute(), "{cmd}");
            }
        }
        assert!(!safe_path().is_empty());
    }
}
