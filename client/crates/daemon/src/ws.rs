//! WebSocket の接続（`Authorization: Bearer`）と、つなぎ直しの待ち時間.

use anyhow::{Result, anyhow};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::AUTHORIZATION;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// 1 メッセージの上限（Netmap が大きくなっても足り、壊れたサーバーにメモリを使い切られない大きさ）
const MAX_MESSAGE: usize = 4 * 1024 * 1024;

/// 端末のトークンでつなぐ
pub async fn connect(url: &str, token: &str) -> Result<Ws> {
    let tls = tokio_tungstenite::Connector::Rustls(crate::util::tls_config()?);
    let mut req = url.into_client_request()?;
    req.headers_mut().insert(AUTHORIZATION, format!("Bearer {token}").parse()?);
    let cfg = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    // 3 つ目の true で Nagle を切る. 中継は小さなパケットを 1 つずつ運ぶので
    // （フレームの頭と中身が別々に書かれ、遅延 ACK と重なって約 40ms 待つため）
    let fut = tokio_tungstenite::connect_async_tls_with_config(req, Some(cfg), true, Some(tls));
    match tokio::time::timeout(Duration::from_secs(20), fut).await {
        Err(_) => Err(anyhow!("時間内につながりません")),
        Ok(Ok((ws, _))) => Ok(ws),
        Ok(Err(tokio_tungstenite::tungstenite::Error::Http(r))) if r.status().as_u16() == 401 => Err(anyhow!(
            "端末のトークンが無効です（端末が消されたか、持ち主が無効にされたか、持ち主がしばらくサーバーにログインしていません. \
                 ブラウザでサーバーにログインし直すか、端末でログインし直してください）"
        )),
        Ok(Err(e)) => Err(e.into()),
    }
}

/// 指数的に伸びる待ち時間（1 秒から 60 秒まで. 少しずらす）
pub struct Backoff {
    next: Duration,
}

impl Default for Backoff {
    fn default() -> Self {
        Backoff { next: Duration::from_secs(1) }
    }
}

impl Backoff {
    pub fn reset(&mut self) {
        self.next = Duration::from_secs(1);
    }

    pub fn next(&mut self) -> Duration {
        let d = self.next;
        self.next = (self.next * 2).min(Duration::from_secs(60));
        let mut r = [0u8; 2];
        let _ = getrandom::fill(&mut r);
        // 0〜25% 足す（全端末が同時につなぎ直さないように）
        d + d.mul_f64(f64::from(u16::from_le_bytes(r)) / f64::from(u16::MAX) / 4.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_grows() {
        let mut b = Backoff::default();
        let d: Vec<Duration> = (0..10).map(|_| b.next()).collect();
        assert!(d[0] >= Duration::from_secs(1) && d[0] <= Duration::from_millis(1250));
        assert!(d[1] >= Duration::from_secs(2));
        assert!(d[9] >= Duration::from_secs(60) && d[9] <= Duration::from_secs(75));
        b.reset();
        assert!(b.next() < Duration::from_secs(2));
    }
}
