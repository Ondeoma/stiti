//! stitid: stiti の常駐のデーモン. root（Windows はサービス）で動かす.
//!
//! TUN を作り、サーバーとつなぎ、画面と CLI にはローカルの API で答える.

mod api;
mod cidr_policy;
mod claims;
mod daemon;
mod endpoints;
mod local;
mod login;
mod relay;
mod rotate;
mod server;
mod service;
mod state;
mod tunnel;
mod util;
#[cfg(windows)]
mod winsvc;
mod ws;

use std::future::Future;
use std::path::PathBuf;

const USAGE: &str = "使い方: stitid [--state <状態ファイル>] [--socket <ローカルの API の場所>]
       stitid install|uninstall [--dry-run] [--user <利用者>]

  --state   既定: macOS /Library/Application Support/stiti/state.json
                  Linux /var/lib/stiti/state.json
                  Windows %ProgramData%\\stiti\\state.json（環境変数 STITI_STATE でも変えられる）
  --socket  既定: /var/run/stiti.sock、Windows \\\\.\\pipe\\stiti（環境変数 STITI_SOCKET でも変えられる）
  install   OS のサービスとして登録する（systemd・launchd・Windows のサービス）. uninstall で消す
  ログの細かさは RUST_LOG（例 RUST_LOG=stitid=debug,stiti_wg=debug）
  STITI_ALLOW_HTTP=1 で、localhost 以外への平文の http・ws を許す（試験用）";

/// デーモンとして動くときの設定
pub struct RunOpts {
    pub state: PathBuf,
    pub socket: String,
}

impl RunOpts {
    /// 引数を読む. `--help`・`--version` なら None
    fn parse(args: &[String]) -> anyhow::Result<Option<RunOpts>> {
        let mut o = RunOpts { state: state::default_path(), socket: stiti_proto::ipc::socket_path() };
        let mut it = args.iter();
        while let Some(a) = it.next() {
            match a.as_str() {
                "--state" => o.state = PathBuf::from(it.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"))?),
                "--socket" => o.socket = it.next().ok_or_else(|| anyhow::anyhow!("{USAGE}"))?.clone(),
                "-h" | "--help" => {
                    println!("{USAGE}");
                    return Ok(None);
                }
                "-V" | "--version" => {
                    println!("stitid {}", stiti_proto::VERSION);
                    return Ok(None);
                }
                _ => anyhow::bail!("分からない引数です: {a}\n{USAGE}"),
            }
        }
        Ok(Some(o))
    }
}

fn main() -> anyhow::Result<()> {
    // 作るファイル・ソケットは、はじめは自分（root）だけが読み書きできるようにする（あとで必要な分だけ広げる）.
    // スレッドを作る前に設定する（umask はプロセス全体のもの）
    #[cfg(unix)]
    // SAFETY: 引数を渡すだけの関数
    unsafe {
        libc::umask(0o077);
    }
    // Windows: DLL は実行ファイルのフォルダと System32 からだけ読む
    #[cfg(windows)]
    stiti_proto::winsec::restrict_dll_search();
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("install") => {
            init_log(None);
            return service::install(&service::Opts::parse(&args[1..])?);
        }
        Some("uninstall") => {
            init_log(None);
            return service::uninstall(&service::Opts::parse(&args[1..])?);
        }
        // Windows のサービスとして起動された（サービスの制御に答える）
        #[cfg(windows)]
        Some("service") => return winsvc::run(),
        _ => {}
    }
    let Some(opts) = RunOpts::parse(&args)? else { return Ok(()) };
    init_log(None);
    runtime()?.block_on(serve(opts, shutdown_signal()))
}

pub fn runtime() -> std::io::Result<tokio::runtime::Runtime> {
    tokio::runtime::Builder::new_multi_thread().enable_all().build()
}

/// ログを始める. `file` があればそこに足していく（Windows のサービス）
pub fn init_log(file: Option<std::fs::File>) {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let b = tracing_subscriber::fmt().with_env_filter(filter);
    match file {
        Some(f) => b.with_ansi(false).with_writer(std::sync::Mutex::new(f)).init(),
        None => b.init(),
    }
}

/// デーモンとして動く. `shutdown` が終わったら止める（TUN は落とすと消える）
pub async fn serve(opts: RunOpts, shutdown: impl Future<Output = ()>) -> anyhow::Result<()> {
    #[cfg(unix)]
    // SAFETY: 引数のない読むだけの関数
    if unsafe { libc::geteuid() } != 0 {
        tracing::warn!(
            "root で動いていません. TUN を作れないので、ネットワークは使えません（sudo stitid で起動してください）"
        );
    }
    tracing::info!("stitid {} を起動します（状態ファイル {}）", stiti_proto::VERSION, opts.state.display());
    let d = daemon::Daemon::start(opts.state).await?;
    tokio::select! {
        r = local::listen(d, &opts.socket) => r?,
        _ = shutdown => tracing::info!("止めます"),
    }
    #[cfg(unix)]
    let _ = std::fs::remove_file(&opts.socket);
    Ok(())
}

/// Ctrl-C と、サービスの停止（SIGTERM）を待つ
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            },
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
