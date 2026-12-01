//! TUN の抽象. デーモンは本物の TUN を、テストは channel の偽の TUN を使う.

use std::future::Future;
use std::io;
use std::pin::Pin;
use tokio::sync::{Mutex, mpsc};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// IP のパケットを読み書きする口（1 回の read・write で 1 パケット）
pub trait Tun: Send + Sync + 'static {
    /// OS から届いた IP パケットを 1 つ読む（相手へ送るもの）
    fn read<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<usize>>;
    /// 相手から届いた IP パケットを OS に渡す
    fn write<'a>(&'a self, pkt: &'a [u8]) -> BoxFuture<'a, io::Result<()>>;
    /// 1 パケットの最大（読むバッファの大きさ）
    fn mtu(&self) -> usize {
        65535
    }
}

/// channel でできた偽の TUN（テスト用）
pub struct ChannelTun {
    from_os: Mutex<mpsc::Receiver<Vec<u8>>>,
    to_os: mpsc::Sender<Vec<u8>>,
}

/// 偽の TUN の「OS の側」. `send` で OS からパケットを出し、`recv` で OS に届いたパケットを受け取る
pub struct ChannelTunOs {
    pub send: mpsc::Sender<Vec<u8>>,
    pub recv: mpsc::Receiver<Vec<u8>>,
}

/// 偽の TUN と、その OS の側を作る
pub fn channel_tun() -> (ChannelTun, ChannelTunOs) {
    let (os_tx, from_os) = mpsc::channel(256);
    let (to_os, os_rx) = mpsc::channel(256);
    (ChannelTun { from_os: Mutex::new(from_os), to_os }, ChannelTunOs { send: os_tx, recv: os_rx })
}

impl Tun for ChannelTun {
    fn read<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(async move {
            let p = self.from_os.lock().await.recv().await.ok_or_else(|| io::Error::from(io::ErrorKind::BrokenPipe))?;
            let n = p.len().min(buf.len());
            buf[..n].copy_from_slice(&p[..n]);
            Ok(n)
        })
    }

    fn write<'a>(&'a self, pkt: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(
            async move { self.to_os.send(pkt.to_vec()).await.map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe)) },
        )
    }
}
