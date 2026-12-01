//! stiti の WireGuard の部分.
//!
//! サーバー 1 つにつき [`Device`] を 1 つ持つ（ノード鍵と UDP のソケットはサーバーごと）.
//! 相手（ノード鍵）ごとに boringtun の `Tunn` を 1 つ持ち、相手が入っているネットワーク（TUN）へ
//! 中身の送り元のアドレスで振り分ける. 経路は相手ごとに、直接の UDP と中継を切り替える（[`PathTimers`]）.

mod device;
mod tun;

pub use device::{Device, DeviceConfig, NetworkConfig, PathTimers, PeerConfig, PeerStat, RelayOut};
pub use tun::{BoxFuture, ChannelTun, ChannelTunOs, Tun, channel_tun};
