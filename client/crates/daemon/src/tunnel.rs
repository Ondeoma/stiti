//! OS の TUN（ネットワークごとに 1 つ）. 仮想 IP を付け、ネットワークの CIDR を経路にする.

use crate::util::lock;
use anyhow::{Context, Result};
use std::collections::HashSet;
use std::io;
use std::net::Ipv4Addr;
use std::sync::Mutex;
use stiti_proto::cidr::Cidr;
use stiti_wg::{BoxFuture, Tun};
use tun::AbstractDevice;

/// 中継の 1 フレーム（2048 バイト）に WireGuard のパケットが収まる大きさ
pub const MTU: u16 = 1280;

pub struct OsTun {
    dev: tun::AsyncDevice,
    pub name: String,
    pub address: Ipv4Addr,
    pub cidr: Cidr,
}

/// このデーモンが作った TUN の名前（手元のネットワークを調べるとき、これだけを除く）
static OURS: Mutex<Option<HashSet<String>>> = Mutex::new(None);

/// 自分が作っている TUN の名前
pub fn our_interfaces() -> HashSet<String> {
    lock(&OURS).clone().unwrap_or_default()
}

impl Drop for OsTun {
    fn drop(&mut self) {
        if let Some(s) = lock(&OURS).as_mut() {
            s.remove(&self.name);
        }
    }
}

/// TUN を作る（管理者の権限が要る）. 落とすと消える
pub fn create(address: Ipv4Addr, cidr: Cidr) -> Result<OsTun> {
    let mut cfg = tun::Configuration::default();
    cfg.address(address).netmask(cidr.netmask()).mtu(MTU).up();
    // macOS の utun は 1 対 1 のインターフェースなので、相手側に自分のアドレスを入れて CIDR の経路を足させる
    #[cfg(target_os = "macos")]
    cfg.destination(address);
    // Windows: wintun.dll は実行ファイルの隣のものを絶対パスで読む（署名も確かめる. tun の verify_binary_signature）
    #[cfg(windows)]
    if let Ok(exe) = std::env::current_exe() {
        let dll = exe.with_file_name("wintun.dll");
        cfg.platform_config(|c| {
            c.wintun_file(dll);
        });
    }
    let dev = tun::create_as_async(&cfg).context("TUN を作れません（デーモンを管理者の権限で動かしてください）")?;
    let name = dev.tun_name().unwrap_or_default();
    tracing::info!("TUN {name} を作りました: {address}（{cidr}）");
    lock(&OURS).get_or_insert_with(HashSet::new).insert(name.clone());
    Ok(OsTun { dev, name, address, cidr })
}

impl Tun for OsTun {
    fn read<'a>(&'a self, buf: &'a mut [u8]) -> BoxFuture<'a, io::Result<usize>> {
        Box::pin(self.dev.recv(buf))
    }

    fn write<'a>(&'a self, pkt: &'a [u8]) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move { self.dev.send(pkt).await.map(|_| ()) })
    }

    fn mtu(&self) -> usize {
        usize::from(MTU)
    }
}
