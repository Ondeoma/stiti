//! stiti の端末側で使うメッセージの定義.
//!
//! - [`control`] コントロールの WebSocket（`/api/control`）の JSON と、端末の登録の API
//! - [`relay`] 中継（`/relay`）のバイナリのフレーム
//! - [`stun`] STUN の Binding Request の作成と Binding Success の解析
//! - [`local`] デーモンのローカルの API の要求・応答
//! - [`key`] ノード鍵（WireGuard の X25519）
//! - [`cidr`] IPv4 の CIDR
//! - [`urls`] サーバーの URL・承認の URL・中継の URL を確かめる

pub mod cidr;
pub mod control;
#[cfg(feature = "ipc")]
pub mod ipc;
pub mod key;
pub mod local;
pub mod relay;
pub mod stun;
pub mod urls;
#[cfg(windows)]
pub mod winsec;

/// 端末側のアプリの版（hello で送る）
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
