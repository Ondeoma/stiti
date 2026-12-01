//! 小さな道具.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use tokio::task::JoinHandle;

/// Mutex を取る. ほかのスレッドがパニックして毒されていても、中身を使い続ける（パニックを広げない）
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 落とすとタスクを止める
pub struct AbortOnDrop(Option<JoinHandle<()>>);

impl AbortOnDrop {
    pub fn new(h: JoinHandle<()>) -> AbortOnDrop {
        AbortOnDrop(Some(h))
    }

    /// 止めずに手放す（タスクの中から自分を外すとき）
    pub fn detach(mut self) {
        self.0.take();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(h) = self.0.take() {
            h.abort();
        }
    }
}

/// この端末の名前（登録のときにサーバーに送る）
pub fn hostname() -> String {
    for v in ["STITI_DEVICE_NAME", "COMPUTERNAME", "HOSTNAME"] {
        if let Ok(h) = std::env::var(v)
            && !h.trim().is_empty()
        {
            return h.trim().to_string();
        }
    }
    #[cfg(target_os = "macos")]
    if let Some(n) = command("/usr/sbin/scutil", &["--get", "ComputerName"]) {
        return n;
    }
    ["/bin/hostname", "/usr/bin/hostname"]
        .iter()
        .find(|p| std::path::Path::new(p).exists())
        .and_then(|p| command(p, &[]))
        .unwrap_or_else(|| "stiti".to_string())
}

fn command(cmd: &str, args: &[&str]) -> Option<String> {
    let o = std::process::Command::new(cmd).args(args).output().ok()?;
    let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
    (o.status.success() && !s.is_empty()).then_some(s)
}

/// TLS の設定（HTTP と WebSocket で同じもの）. 暗号は ring、証明書は OS の仕組みで確かめる（platform verifier）
pub fn tls_config() -> anyhow::Result<Arc<rustls::ClientConfig>> {
    use rustls_platform_verifier::ConfigVerifierExt;
    static CFG: OnceLock<Result<Arc<rustls::ClientConfig>, String>> = OnceLock::new();
    CFG.get_or_init(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
        rustls::ClientConfig::with_platform_verifier().map(Arc::new).map_err(|e| format!("TLS の設定を作れません: {e}"))
    })
    .clone()
    .map_err(|e| anyhow::anyhow!(e))
}

/// サーバーに送る OS の名前
pub fn os_name() -> &'static str {
    std::env::consts::OS
}
