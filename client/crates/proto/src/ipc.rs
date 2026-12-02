//! ローカルの API につなぐ（CLI と画面から使う）. Unix ドメインソケット / Windows の名前付きパイプ.

use crate::local::{Request, Response};
use std::io;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};

/// 応答の 1 行の上限（status が大きくなっても足りるように）
pub const MAX_RESPONSE_LINE: usize = 4 * 1024 * 1024;
/// 要求の 1 行の上限（デーモンが読む. 大きすぎる入力でメモリを使わせない）
pub const MAX_REQUEST_LINE: usize = 64 * 1024;

/// ローカルの API の場所. 環境変数 `STITI_SOCKET` で変えられる（開発用）
pub fn socket_path() -> String {
    if let Ok(p) = std::env::var("STITI_SOCKET")
        && !p.is_empty()
    {
        return p;
    }
    if cfg!(windows) { r"\\.\pipe\stiti".to_string() } else { "/var/run/stiti.sock".to_string() }
}

type Reader = BufReader<Box<dyn AsyncRead + Unpin + Send>>;
type Writer = Box<dyn AsyncWrite + Unpin + Send>;

/// ローカルの API への接続
pub struct Client {
    reader: Reader,
    writer: Writer,
}

impl Client {
    /// デーモンにつなぐ
    pub async fn connect() -> io::Result<Client> {
        let path = socket_path();
        let (r, w): (Box<dyn AsyncRead + Unpin + Send>, Writer) = open(&path).await.map_err(|e| {
            io::Error::new(e.kind(), format!("デーモン（stitid）につなげません（{path}）: {e}{}", hint(&e)))
        })?;
        Ok(Client { reader: BufReader::new(r), writer: w })
    }

    /// 要求を送る
    pub async fn send(&mut self, req: &Request) -> io::Result<()> {
        let mut line = serde_json::to_vec(req).map_err(io::Error::other)?;
        line.push(b'\n');
        self.writer.write_all(&line).await?;
        self.writer.flush().await
    }

    /// 応答を 1 つ受け取る. 閉じられたら None
    pub async fn recv(&mut self) -> io::Result<Option<Response>> {
        match read_line(&mut self.reader, MAX_RESPONSE_LINE).await? {
            None => Ok(None),
            Some(l) => serde_json::from_str(&l).map(Some).map_err(io::Error::other),
        }
    }

    /// 要求を送って応答を待つ
    pub async fn request(&mut self, req: &Request) -> io::Result<Response> {
        self.send(req).await?;
        self.recv().await?.ok_or_else(|| io::Error::new(io::ErrorKind::UnexpectedEof, "デーモンが接続を閉じました"))
    }
}

/// 1 回だけ要求を送る
pub async fn call(req: &Request) -> io::Result<Response> {
    Client::connect().await?.request(req).await
}

/// 1 回だけ要求を送り、`ok` でない応答はエラーの文にする（CLI・画面用）
pub async fn call_ok(req: &Request) -> Result<Response, String> {
    let r = call(req).await.map_err(|e| e.to_string())?;
    if r.ok { Ok(r) } else { Err(r.error.unwrap_or_else(|| "失敗しました".into())) }
}

/// 1 行を読む（改行は除く）. `max` バイトを超える行は、読み切る前にエラーにする. 閉じられたら None
pub async fn read_line<R: AsyncRead + Unpin>(r: &mut BufReader<R>, max: usize) -> io::Result<Option<String>> {
    let mut buf = Vec::new();
    loop {
        let chunk = r.fill_buf().await?;
        if chunk.is_empty() {
            return if buf.is_empty() { Ok(None) } else { Ok(Some(String::from_utf8_lossy(&buf).into_owned())) };
        }
        let (take, done) = match chunk.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (chunk.len(), false),
        };
        if buf.len() + take > max {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("1 行が長すぎます（{max} バイトまで）")));
        }
        buf.extend_from_slice(&chunk[..take]);
        r.consume(if done { take + 1 } else { take });
        if done {
            let mut s = String::from_utf8_lossy(&buf).into_owned();
            if s.ends_with('\r') {
                s.pop();
            }
            return Ok(Some(s));
        }
    }
}

#[cfg(unix)]
async fn open(path: &str) -> io::Result<(Box<dyn AsyncRead + Unpin + Send>, Writer)> {
    let s = tokio::net::UnixStream::connect(path).await?;
    let (r, w) = s.into_split();
    Ok((Box::new(r), Box::new(w)))
}

/// 断られたときに次にやること（ソケットは root とグループ stiti だけが使える）
fn hint(e: &io::Error) -> &'static str {
    if cfg!(unix) && e.kind() == io::ErrorKind::PermissionDenied {
        "（グループ stiti に入っていないか、入った後にログインし直していません）"
    } else {
        ""
    }
}

#[cfg(windows)]
async fn open(path: &str) -> io::Result<(Box<dyn AsyncRead + Unpin + Send>, Writer)> {
    use tokio::net::windows::named_pipe::ClientOptions;
    let c = ClientOptions::new().open(path)?;
    // 相手が SYSTEM のサービス（か管理者の権限のプロセス）でなければ、要求を送らない（なりすまし対策）
    if !crate::winsec::pipe_server_is_trusted(&c)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "ローカルの API の相手が stiti のサービスではありません",
        ));
    }
    let (r, w) = tokio::io::split(c);
    Ok((Box::new(r), Box::new(w)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines() {
        let data: &[u8] = b"{\"ok\":true}\n{\"ok\":false,\"error\":\"x\"}\r\nlast";
        let mut r = BufReader::new(data);
        assert_eq!(read_line(&mut r, 100).await.unwrap().as_deref(), Some("{\"ok\":true}"));
        assert_eq!(read_line(&mut r, 100).await.unwrap().as_deref(), Some("{\"ok\":false,\"error\":\"x\"}"));
        assert_eq!(read_line(&mut r, 100).await.unwrap().as_deref(), Some("last"));
        assert_eq!(read_line(&mut r, 100).await.unwrap(), None);
    }

    #[tokio::test]
    async fn too_long() {
        // 改行のない大きな入力は、上限を超えたところで止める（全部は読まない）
        let big = vec![b'a'; 1 << 20];
        let mut r = BufReader::with_capacity(1024, &big[..]);
        assert!(read_line(&mut r, 4096).await.is_err());
        let ok = b"0123456789\n";
        assert_eq!(read_line(&mut BufReader::new(&ok[..]), 10).await.unwrap().as_deref(), Some("0123456789"));
        assert!(read_line(&mut BufReader::new(&ok[..]), 9).await.is_err());
    }
}
