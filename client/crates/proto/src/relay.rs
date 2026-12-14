//! 中継（`/relay`）のバイナリのフレーム: `[種類 1 バイト][相手の端末の鍵 32 バイト][中身]`.

use crate::key::DeviceKey;

/// 1 フレームの中身の上限
pub const MAX_PAYLOAD: usize = 2048;
/// 種類と鍵の分
pub const HEADER_LEN: usize = 1 + 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// 端末 → 中継: 相手へ中身を送る
    Send = 0x01,
    /// 中継 → 端末: 相手（送り主）から中身が届いた
    Recv = 0x02,
    /// 中継 → 端末: 相手が中継につないでいない
    PeerGone = 0x03,
    /// どちらも: 何もしない
    Keepalive = 0x04,
}

impl FrameKind {
    fn from_u8(b: u8) -> Option<FrameKind> {
        Some(match b {
            0x01 => FrameKind::Send,
            0x02 => FrameKind::Recv,
            0x03 => FrameKind::PeerGone,
            0x04 => FrameKind::Keepalive,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub kind: FrameKind,
    pub key: DeviceKey,
    pub payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    TooShort,
    UnknownKind(u8),
    TooLarge(usize),
}

impl std::fmt::Display for FrameError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FrameError::TooShort => write!(f, "中継のフレームが短すぎます"),
            FrameError::UnknownKind(k) => write!(f, "中継のフレームの種類が分かりません: {k:#04x}"),
            FrameError::TooLarge(n) => write!(f, "中継のフレームの中身が大きすぎます: {n} バイト"),
        }
    }
}

impl std::error::Error for FrameError {}

impl Frame {
    pub fn send(key: DeviceKey, payload: Vec<u8>) -> Frame {
        Frame { kind: FrameKind::Send, key, payload }
    }

    pub fn keepalive() -> Frame {
        Frame { kind: FrameKind::Keepalive, key: [0; 32], payload: Vec::new() }
    }

    pub fn encode(&self) -> Result<Vec<u8>, FrameError> {
        encode(self.kind, &self.key, &self.payload)
    }

    pub fn decode(b: &[u8]) -> Result<Frame, FrameError> {
        let (kind, key, payload) = parse(b)?;
        Ok(Frame { kind, key, payload: payload.to_vec() })
    }
}

/// フレームを作る（中身を 1 回だけ写す）
pub fn encode(kind: FrameKind, key: &DeviceKey, payload: &[u8]) -> Result<Vec<u8>, FrameError> {
    if payload.len() > MAX_PAYLOAD {
        return Err(FrameError::TooLarge(payload.len()));
    }
    let mut v = Vec::with_capacity(HEADER_LEN + payload.len());
    v.push(kind as u8);
    v.extend_from_slice(key);
    v.extend_from_slice(payload);
    Ok(v)
}

/// フレームを読む（中身は写さずに借りる）
pub fn parse(b: &[u8]) -> Result<(FrameKind, DeviceKey, &[u8]), FrameError> {
    if b.len() < HEADER_LEN {
        return Err(FrameError::TooShort);
    }
    let kind = FrameKind::from_u8(b[0]).ok_or(FrameError::UnknownKind(b[0]))?;
    let payload = &b[HEADER_LEN..];
    if payload.len() > MAX_PAYLOAD {
        return Err(FrameError::TooLarge(payload.len()));
    }
    let key: DeviceKey = b[1..HEADER_LEN].try_into().expect("32 バイト");
    Ok((kind, key, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let f = Frame::send([9; 32], vec![1, 2, 3]);
        let b = f.encode().unwrap();
        assert_eq!(b.len(), 36);
        assert_eq!(b[0], 0x01);
        assert_eq!(Frame::decode(&b).unwrap(), f);
        let k = Frame::keepalive().encode().unwrap();
        assert_eq!(k, [&[4u8][..], &[0; 32]].concat());
        assert_eq!(Frame::decode(&k).unwrap().kind, FrameKind::Keepalive);
    }

    #[test]
    fn errors() {
        assert_eq!(Frame::decode(&[1, 2]), Err(FrameError::TooShort));
        assert_eq!(Frame::decode(&[9; 33]), Err(FrameError::UnknownKind(9)));
        assert_eq!(Frame::send([0; 32], vec![0; MAX_PAYLOAD + 1]).encode(), Err(FrameError::TooLarge(MAX_PAYLOAD + 1)));
        let mut big = vec![2u8; HEADER_LEN + MAX_PAYLOAD + 1];
        big[0] = 2;
        assert!(matches!(Frame::decode(&big), Err(FrameError::TooLarge(_))));
        assert!(Frame::decode(&[&[3u8][..], &[1; 32]].concat()).unwrap().payload.is_empty());
    }
}
