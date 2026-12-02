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
    #[cfg(target_os = "macos")]
    add_route(&name, cidr)?;
    tracing::info!("TUN {name} を作りました: {address}（{cidr}）");
    lock(&OURS).get_or_insert_with(HashSet::new).insert(name.clone());
    Ok(OsTun { dev, name, address, cidr })
}

/// macOS: CIDR の経路を utun に向ける. tun の経路の追加（相手のアドレス宛て）は失敗してもログに出ないことがあり、
/// そのときは仮想 IP 宛てが既定の経路（LAN）に流れてしまうので、インターフェースを名指しして自分で足す.
/// インターフェースが消えると経路も消える
#[cfg(target_os = "macos")]
fn add_route(name: &str, cidr: Cidr) -> Result<()> {
    let route = |op: &str| {
        std::process::Command::new("/sbin/route")
            .args(["-n", op, "-net", &cidr.to_string(), "-interface", name])
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .output()
    };
    let out = route("add").context("route を実行できません")?;
    if out.status.success() {
        return Ok(());
    }
    // tun が先に足せていたとき・前の utun の経路が残っていたときは、向け先を替える
    let out = route("change").context("route を実行できません")?;
    if out.status.success() {
        return Ok(());
    }
    anyhow::bail!("経路 {cidr} を {name} に向けられません: {}", String::from_utf8_lossy(&out.stderr).trim())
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
