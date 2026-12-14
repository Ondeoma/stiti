//! 端末の鍵（WireGuard の X25519 の鍵ペア）. 秘密鍵は状態ファイルの外に出さない.

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
pub use boringtun::x25519::{PublicKey, StaticSecret};

/// 公開鍵（32 バイト）. 中継のフレーム・相手の一覧にある相手を見分けるのに使う
pub type DeviceKey = [u8; 32];

/// 新しい秘密鍵を作る（WireGuard と同じく clamp する）
pub fn generate(random: [u8; 32]) -> StaticSecret {
    let mut b = random;
    b[0] &= 248;
    b[31] &= 127;
    b[31] |= 64;
    StaticSecret::from(b)
}

/// 乱数で新しい秘密鍵を作る
pub fn random() -> Result<StaticSecret, String> {
    let mut r = [0u8; 32];
    getrandom::fill(&mut r).map_err(|e| format!("鍵を作れません: {e}"))?;
    Ok(generate(r))
}

/// 秘密鍵（base64）から公開鍵（base64）を求める
pub fn public_b64(secret_b64: &str) -> Option<String> {
    secret_from_b64(secret_b64).map(|s| encode(&public_of(&s)))
}

/// 秘密鍵を base64 にする（状態ファイル用）
pub fn secret_b64(secret: &StaticSecret) -> String {
    encode(&secret.to_bytes())
}

/// 秘密鍵から公開鍵を求める
pub fn public_of(secret: &StaticSecret) -> DeviceKey {
    PublicKey::from(secret).to_bytes()
}

/// 状態ファイルの秘密鍵（base64）から秘密鍵を作る
pub fn secret_from_b64(s: &str) -> Option<StaticSecret> {
    decode(s).map(StaticSecret::from)
}

/// base64（標準. 32 バイト）にする
pub fn encode(key: &[u8; 32]) -> String {
    STANDARD.encode(key)
}

/// base64 から 32 バイトの鍵に戻す
pub fn decode(s: &str) -> Option<[u8; 32]> {
    STANDARD.decode(s.trim()).ok()?.try_into().ok()
}

/// 鍵を短く表示する（ログ用. 公開鍵だけに使う）
pub fn short(key: &DeviceKey) -> String {
    encode(key).chars().take(8).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let s = generate([7; 32]);
        let p = public_of(&s);
        let e = encode(&p);
        assert_eq!(e.len(), 44);
        assert_eq!(decode(&e), Some(p));
        assert_eq!(decode("abc"), None);
        // 秘密鍵は clamp されている
        assert_eq!(s.to_bytes()[0] & 7, 0);
    }
}
