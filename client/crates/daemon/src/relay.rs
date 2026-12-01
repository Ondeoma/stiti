//! 中継（`/relay`）の WebSocket. デバイスの中継の出口（SEND のフレーム）と WebSocket の間でフレームを運ぶ.

use crate::ws;
use futures_util::{SinkExt, StreamExt};
use std::sync::Arc;
use std::time::Duration;
use stiti_proto::key;
use stiti_proto::relay::{self, Frame, FrameKind};
use stiti_wg::Device;
use tokio::sync::{Mutex, mpsc};
use tokio_tungstenite::tungstenite::Message;

/// 中継の出口（デバイスが作った SEND のフレーム）. 中継をつなぎ直しても同じものを使う
pub type RelayRx = Arc<Mutex<mpsc::Receiver<Vec<u8>>>>;

const KEEPALIVE: Duration = Duration::from_secs(20);
/// これだけ何も届かなければ、つなぎ直す（中継は 30 秒ごとに KEEPALIVE を送る）
const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// 中継につなぎ続ける（切れたら指数的に待ってつなぎ直す）. `url` は確かめたもの（urls::relay_url）
pub async fn run(url: String, token: String, dev: Device, out: RelayRx) {
    let mut out = out.lock().await;
    let mut backoff = ws::Backoff::default();
    let keepalive = Frame::keepalive().encode().expect("空のフレーム");
    loop {
        match ws::connect(&url, &token).await {
            Ok(mut s) => {
                tracing::info!("中継につなぎました: {url}");
                backoff.reset();
                let mut ka = tokio::time::interval(KEEPALIVE);
                let mut last_rx = tokio::time::Instant::now();
                loop {
                    tokio::select! {
                        m = s.next() => match m {
                            Some(Ok(Message::Binary(b))) => {
                                last_rx = tokio::time::Instant::now();
                                on_frame(&dev, &b);
                            }
                            Some(Ok(Message::Close(_))) | None => break,
                            Some(Ok(_)) => last_rx = tokio::time::Instant::now(),
                            Some(Err(e)) => {
                                tracing::debug!("中継の受信: {e}");
                                break;
                            }
                        },
                        f = out.recv() => {
                            let Some(f) = f else { return };
                            if s.send(Message::binary(f)).await.is_err() {
                                break;
                            }
                        }
                        _ = ka.tick() => {
                            if last_rx.elapsed() > READ_TIMEOUT {
                                tracing::info!("中継から {} 秒何も届かないので、つなぎ直します", READ_TIMEOUT.as_secs());
                                break;
                            }
                            if s.send(Message::binary(keepalive.clone())).await.is_err() {
                                break;
                            }
                        }
                    }
                }
                tracing::info!("中継が切れました: {url}");
            }
            Err(e) => tracing::warn!("中継につなげません（{url}）: {e:#}"),
        }
        tokio::time::sleep(backoff.next()).await;
        // 待つ間にたまったパケットは古いので捨てる
        while out.try_recv().is_ok() {}
    }
}

fn on_frame(dev: &Device, b: &[u8]) {
    match relay::parse(b) {
        Ok((FrameKind::Recv, from, payload)) => dev.relay_input(from, payload.to_vec()),
        Ok((FrameKind::PeerGone, k, _)) => tracing::debug!("中継: 相手がつないでいません: {}", key::short(&k)),
        Ok(_) => {}
        Err(e) => tracing::debug!("中継: {e}"),
    }
}
