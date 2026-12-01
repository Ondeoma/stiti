//! Windows のサービスとして動く入口（`stitid service`）. サービスの制御（停止・シャットダウン）に答える.
//!
//! ログは `%ProgramData%\stiti\stitid.log` に足していく.

use crate::service::SERVICE_NAME;
use crate::{RunOpts, init_log, runtime, serve, state};
use std::ffi::OsString;
use std::time::Duration;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

define_windows_service!(ffi_service_main, service_main);

/// サービスの制御の仕組みに入る（サービスとして起動されたときだけ使える）
pub fn run() -> anyhow::Result<()> {
    service_dispatcher::start(SERVICE_NAME, ffi_service_main)?;
    Ok(())
}

fn service_main(_args: Vec<OsString>) {
    // 状態のフォルダ（%ProgramData%\stiti）: SYSTEM・Administrators だけの ACL. 持ち主がほかなら起動しない
    let dir = state::default_path().parent().map(|d| d.to_path_buf());
    let file = match dir.as_deref().map(open_log) {
        Some(Ok(f)) => Some(f),
        Some(Err(e)) => {
            // ログに書けないので、サービスの終わり方（失敗）で知らせる
            let _ = report_failure(&format!("{e:#}"));
            return;
        }
        None => None,
    };
    init_log(file);
    if let Err(e) = run_service() {
        tracing::error!("サービスが止まりました: {e:#}");
    }
}

/// ログのファイルを開く（フォルダとファイルに ACL を付け、持ち主を確かめる）
fn open_log(dir: &std::path::Path) -> anyhow::Result<std::fs::File> {
    state::prepare_dir(dir)?;
    let p = dir.join("stitid.log");
    let f = std::fs::OpenOptions::new().create(true).append(true).open(&p)?;
    stiti_proto::winsec::protect(&p, false)?;
    if !stiti_proto::winsec::owner_is_admin(&p)? {
        anyhow::bail!("ログのファイルの持ち主が SYSTEM・Administrators ではありません: {}", p.display());
    }
    Ok(f)
}

/// 起動できなかったことを、サービスの状態（失敗）で返す
fn report_failure(msg: &str) -> anyhow::Result<()> {
    let h = service_control_handler::register(SERVICE_NAME, |_| ServiceControlHandlerResult::NoError)?;
    // ログのファイルに書けないので、イベントログ（Application）に残す
    stiti_proto::winsec::event_log_error(SERVICE_NAME, &format!("stitid を起動できません: {msg}"));
    h.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), 1))?;
    Ok(())
}

fn status(state: ServiceState, accept: ServiceControlAccept, code: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: accept,
        exit_code: ServiceExitCode::Win32(code),
        checkpoint: 0,
        wait_hint: Duration::from_secs(10),
        process_id: None,
    }
}

fn run_service() -> anyhow::Result<()> {
    let (stop_tx, stop_rx) = tokio::sync::watch::channel(false);
    let handler = move |c| match c {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = stop_tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    };
    let h = service_control_handler::register(SERVICE_NAME, handler)?;
    h.set_service_status(status(
        ServiceState::Running,
        ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        0,
    ))?;
    let opts = RunOpts { state: state::default_path(), socket: stiti_proto::ipc::socket_path() };
    let mut rx = stop_rx;
    let r = runtime()?.block_on(serve(opts, async move {
        let _ = rx.wait_for(|stop| *stop).await;
    }));
    if let Err(e) = &r {
        tracing::error!("{e:#}");
    }
    // 失敗で止まったときは 1 を返す（サービスの「失敗したら立ち上げ直す」が効く）
    h.set_service_status(status(ServiceState::Stopped, ServiceControlAccept::empty(), u32::from(r.is_err())))?;
    r
}
