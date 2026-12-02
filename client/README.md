# stiti の端末側（client/）

端末に入れる、常駐のデーモン（`stitid`）・CLI（`stiti`）・画面のアプリ（Tauri）です。
全体の設計とサーバーとの約束は [`../docs/design.md`](../docs/design.md) にあります。

## 構成

```
client/
├── Cargo.toml              # Rust のワークスペース（edition 2024）
├── crates/
│   ├── proto/              # コントロールの JSON・中継のフレーム・STUN・ローカルの API の型（feature ipc で接続も）
│   ├── wg/                 # WireGuard（boringtun の Tunn を相手ごとに持つ. 直接と中継の経路の切り替え. TUN は trait）
│   ├── daemon/             # stitid（root で常駐. 状態ファイル・登録・コントロール・STUN・中継・TUN・ローカルの API）
│   └── cli/                # stiti（ローカルの API を呼ぶ）
└── app/
    ├── src-tauri/          # 画面のアプリ（Tauri 2. トレイに常駐. 識別子 jp.ondeoma.stiti）
    └── frontend/           # 画面（Scalactive / Scala.js 3.9.0, sbt + Vite）
```

## 必要なもの

| 用途 | ツール |
|---|---|
| Rust | Rust 1.90 以降（edition 2024） |
| 画面 | sbt 1.12・JDK・Node.js 24 |
| Linux | [Tauri 2 の前提条件](https://v2.tauri.app/start/prerequisites/)（`libwebkit2gtk-4.1-dev` など） |
| Windows | `wintun.dll`（[wintun.net](https://www.wintun.net/)）を `stitid.exe` と同じフォルダに置く |

## 配布物（GitHub のリリース）

タグ（`v*`）を push すると、`.github/workflows/release.yml` が 6 つの環境向けにビルドし、下書きのリリースに載せます（確かめてから公開する）。

| 環境 | デーモンと CLI | 画面のアプリ |
|---|---|---|
| macOS（Apple Silicon） | `stiti-<版>-macos-arm64.tar.gz` | `stiti_<版>_aarch64.dmg` |
| macOS（Intel） | `stiti-<版>-macos-x64.tar.gz` | `stiti_<版>_x64.dmg` |
| Windows（x64） | `stiti-<版>-windows-x64.zip`（`wintun.dll` を同梱） | `.msi`・`-setup.exe` |
| Windows（ARM64） | `stiti-<版>-windows-arm64.zip`（`wintun.dll` を同梱） | `-setup.exe` |
| Linux（x64） | `stiti-<版>-linux-x64.tar.gz` | `.deb`・`.AppImage` |
| Linux（ARM64） | `stiti-<版>-linux-arm64.tar.gz` | `.deb`・`.AppImage` |

デーモンと CLI を展開し、`sudo ./stitid install`（Windows は管理者の PowerShell で `.\stitid.exe install`）でサービスとして登録してから、画面のアプリを入れます。
署名・公証はしていないので、macOS でブラウザから落としたものが開けないときは、`xattr -dr com.apple.quarantine <展開したフォルダ> /Applications/stiti.app` を実行します。
`SHA256SUMS` で配布物を確かめられます。

## ビルド

画面を先にビルドします（アプリは `app/frontend/dist` を埋め込みます）。

```bash
cd app/frontend && npm install && npm run build && cd ../..
cargo build --workspace            # stitid・stiti・stiti-app
cargo build --workspace --release  # 配布用
```

確認:

```bash
cargo test --workspace
cargo fmt --check
cargo clippy --workspace --all-targets
```

`crates/wg/tests/two_devices.rs` は、2 つの端末を同じプロセスで動かし、偽の TUN（channel）どうしで IP パケットが通るかを確かめます
（直接の UDP・直接を塞いで偽の中継・中継 → 直接 → 中継の切り替え・WireGuard のソケットからの STUN）。

## 起動

### デーモン（stitid）

TUN を作るので、管理者の権限で動かします。

```bash
sudo ./target/debug/stitid
```

| もの | 場所 |
|---|---|
| 状態ファイル（サーバー・トークン・ノード鍵の秘密鍵. 0600） | macOS `/Library/Application Support/stiti/state.json`、Linux `/var/lib/stiti/state.json`、Windows `%ProgramData%\stiti\state.json` |
| ローカルの API | `/var/run/stiti.sock`（root と、グループ `stiti` に読み書きを許す. macOS で `stiti` がなければ `admin`. どちらもなければ root だけ）、Windows `\\.\pipe\stiti`（SYSTEM・Administrators と、あればローカルのグループ `stiti` だけを許す DACL を明示して作る. ほかの機械からは断る. CLI・画面は、相手が SYSTEM か管理者の権限のプロセスかを確かめる） |

- `--state <パス>`・`--socket <パス>`（環境変数 `STITI_STATE`・`STITI_SOCKET` でも同じ）で場所を変えられます。CLI と画面も `STITI_SOCKET` を読みます。
- ログの細かさは `RUST_LOG`（例 `RUST_LOG=info,stiti_wg=debug`）。秘密鍵とトークンはログに出しません。
- 一般のユーザーから CLI・画面を使うときは、`stiti` グループに入れます。`sudo stitid install` が、グループを作り、sudo した利用者を入れます（下の「サービスとして登録する」）。
  手でするときは Linux `sudo groupadd --system stiti && sudo usermod -aG stiti $USER`、macOS `sudo dseditgroup -o create -r stiti stiti && sudo dseditgroup -o edit -a $USER -t user stiti`。入り直すと効きます。
  macOS の `staff` はすべての利用者が入っているので使いません。
- root でないと TUN を作れません。そのときもサーバーにはつなぎ、ネットワークの理由に「TUN を作れません」と出します。

### サービスとして登録する（stitid install）

```bash
sudo ./target/release/stitid install            # 登録して起動する（--user <利用者> でグループに入れる人を変える）
./target/release/stitid install --dry-run       # することを表示するだけ（root でなくてよい. sudo は要らない）
sudo stitid uninstall                           # 止めて登録を消す（状態ファイルとグループは残す）
```

| OS | 置く場所 | 内容 |
|---|---|---|
| Linux | `/usr/local/sbin/stitid`、`/usr/local/bin/stiti`、`/etc/systemd/system/stitid.service` | `Restart=always`（2 秒後）・`WantedBy=multi-user.target`。グループ `stiti` を作る |
| macOS | `/Library/PrivilegedHelperTools/stitid`、`/opt/stiti/bin/stiti`（`/etc/paths.d/stiti` で PATH に足す）、`/Library/LaunchDaemons/jp.ondeoma.stiti.plist` | `RunAtLoad`・`KeepAlive`。ログは `/var/log/stitid.log`（0600）。グループ `stiti` を作る。 |
| Windows | `%ProgramFiles%\stiti\stitid.exe`・`stiti.exe`（隣に `wintun.dll` があれば一緒に）。フォルダをシステムの PATH に足す | サービス `stitid`（自動起動. 落ちたら 2 秒後に立ち上げ直す）。`stitid service` で動き、停止・シャットダウンに答える。ログは `%ProgramData%\stiti\stitid.log` |

CLI（`stiti`・`stiti.exe`）は、`stitid` と同じフォルダにあれば一緒に入れます（`cargo build --release` なら `target/release` に両方ある）。uninstall で CLI も消します。
Windows では `%ProgramFiles%\stiti` をシステムの PATH に足し（新しく開いたターミナルから `stiti` が使える）、uninstall で外して、空になったフォルダも消します。
入れ直し（`install` をもう一度）は、実行ファイルを置き換えて立ち上げ直します。状態ファイル（登録したサーバー・鍵）はそのまま使います。

#### Linux（systemd）での試し方

```bash
cargo build --release -p stiti-daemon -p stiti-cli
sudo ./target/release/stitid install --dry-run   # 手順を見る
sudo ./target/release/stitid install
systemctl status stitid                          # active (running)・enabled
getent group stiti                               # グループができ、sudo した利用者が入っている
ls -l /var/run/stiti.sock                        # srw-rw---- root stiti
sudo ./target/release/stiti status               # （入り直した後は sudo なしで）
sudo systemctl kill -s KILL stitid; sleep 3; systemctl status stitid   # 落ちても立ち上がる
sudo reboot                                      # 再起動しても上がる（systemctl is-enabled stitid）
journalctl -u stitid -f                          # ログ
sudo ./target/release/stitid uninstall
systemctl status stitid                          # Unit stitid.service could not be found
ls /usr/local/sbin/stitid /etc/systemd/system/stitid.service   # どちらもない
```

### CLI（stiti）

```bash
stiti login https://vpn.example.com     # 承認の URL を表示し、承認されるまで待つ（--no-wait で待たない）
stiti login --allow-insecure-http http://192.0.2.10:8124   # 試験用: localhost 以外への平文の http を許す
stiti status                            # サーバー・ネットワーク・相手・経路（直接/中継）. --json で JSON
stiti network https://vpn.example.com <ネットワークの ID> off   # ネットワークを使わない（on で使う）
stiti down                              # 全体を無効にする（TUN を消す）
stiti up                                # 全体を有効にする
stiti logout https://vpn.example.com    # サーバーから抜ける（サーバーの端末も消す）
stiti rotate-key https://vpn.example.com   # ノード鍵を取り替える
stiti auto-rotate 90                    # ノード鍵を 90 日ごとに自動で取り替える（off で切る. 既定は切）
stiti allow-cidr 10.8.0.0/16            # 受け入れる仮想のネットワークの範囲を足す（全体. 既定は 100.64.0.0/10 だけ）
stiti allow-cidr --server https://vpn.example.com 10.9.0.0/16   # このサーバーだけに足す（何も書かなければ戻す）
```

### 画面（stiti-app）

```bash
./target/debug/stiti-app
```

トレイに常駐し、ウィンドウを閉じてもトレイに残ります（終了はトレイのメニュー）。

- 画面: サーバーの追加（ログイン. 承認の画面をブラウザで開く. 確認用のコードのコピー）、ネットワークの使う/使わない（この端末だけで止める）、
  相手の一覧（オンラインのものから. 仮想 IP は押すとコピー. 状態は「直接」「中継」「つないでいます…」「応答なし」「相手がオフライン」. 行を開くと送った量・受け取った量）、
  使えていないネットワークの理由と次にやること・管理画面へのリンク（登録したサーバーと同じオリジンだけ開く）、
  「…」メニューの「ノード鍵を取り替える」「このサーバーから外す（端末を削除）」（画面の中で確かめる）、「詳細設定」の自動の取り替えの間隔と受け入れる範囲。
  デーモンにつながらないときは、OS ごとの起動のコマンド（コピーできる）を出します。
- トレイ: 状態でアイコンが変わります（緑: 有効でつながっている・橙: つないでいる途中か承認待ち・灰: 無効かデーモンにつながらない）。
  ネットワークごとの「〈名前〉 〈仮想 IP〉 をコピー」、承認待ちの「承認の画面を開く」を並べます。Windows・Linux では左クリックでウィンドウを開きます。
  承認が済んだとき・接続が切れたときは、OS の通知で知らせます。
デーモンの `watch` で状態を受け取り続けます（デーモンが止まっていれば 2 秒ごとにつなぎ直す）。

画面を書き換えながら確かめるときは、Vite の開発サーバー（ポート 5204）を起動し、埋め込みをやめてアプリを起動します。

```bash
cd app/frontend && npm run dev
cargo run -p stiti-app --no-default-features
```

## 安全のための決まり

- **平文の http・ws を断る**: localhost・127.0.0.0/8・::1 以外への http（トークンを平文で送る）はつなぎません。
  試験のときだけ、`stiti login --allow-insecure-http`（状態ファイルの `allowInsecureHttp` に残る）か、デーモンの環境変数 `STITI_ALLOW_HTTP=1` で許せます。
- **承認の URL**（サーバーが返す `verifyUrl`）は http・https だけを受け付けます。登録するサーバーと同じオリジンでなければ警告を付け、画面は自動で開かず、URL を表示するだけにします。
  画面のアプリの `open_url` は、デーモンが確かめた（警告のない）承認の URL しか開きません。
- **中継の URL**（Netmap の `relay.url`）には端末のトークンを送るので、サーバーと違うホストなら wss だけにします（ws は localhost どうしか、同じホストで平文を許しているときだけ）。
- サーバーの URL は利用者が入れたものを使い、`/api/device/token` の応答の `server.url` では変えません。HTTP の転送（リダイレクト）は追いません。
- WebSocket の 1 メッセージは 4MiB まで、ローカルの API の要求は 1 行 64KiB・同時の接続は 64 本までです。
- 状態ファイルは、一時ファイルを作るときから 0600（O_NOFOLLOW）で書き、fsync してから rename で置き換えます。デーモンは umask 077 で動きます。
  親のフォルダは、自分で作ったときだけ 0700（Windows は継承を切った SYSTEM・Administrators だけの ACL）にします。
  すでにあるフォルダは確かめるだけにし、持ち主がほかの利用者か、ほかの利用者が書ける（sticky でない）なら起動しません（sticky の /tmp などは警告）。
  Windows は、持ち主が SYSTEM・Administrators でなければ起動せず、`%ProgramData%\stiti` とログのファイルには毎回 ACL を付け直します。
  壊れた状態ファイルは `state.json.broken-<時刻>` に退避して空で始め、status の `message` に出します。
- **サーバーから来るネットワークを確かめる**: CIDR は /16〜/30。0/8・ループバック・リンクローカル・マルチキャスト・240/4 は、設定に関わらず断ります。
  受け入れる範囲は既定で 100.64.0.0/10 だけで、`stiti allow-cidr` で全体・サーバーごとに足せます（状態ファイルの `allowedCidrs`）。
  手元のインターフェースの範囲（Linux は経路も）と重なるもの、サーバー・中継・STUN のアドレスを含むもの、ネットワークのアドレス・ブロードキャストの仮想 IP は断ります。理由は status のネットワークの `reason` に出ます。
- サーバーが配る相手のエンドポイントと STUN の宛先から、ループバック・未指定・マルチキャスト・ブロードキャスト・ポート 0 を外します。STUN は 4 つまで、エンドポイントは 16 個まで使います。
  サーバーに知らせるエンドポイントからは、すべてのサーバーの仮想のネットワークのアドレスを外します。
- 直接届いたハンドシェイクの開始は、mac1（多いときは cookie）を確かめてから公開鍵を取り出します（偽のハンドシェイクで DH を計算させない）。
- `stitid install` は、決まった場所のコマンド（`/bin/launchctl`・`/usr/bin/systemctl`・`%SystemRoot%\System32\sc.exe` など）を、決まった PATH で動かします。
  置く先のフォルダが root のもので、上のフォルダまでほかの利用者が書けないことを確かめ、一時ファイルを create_new・O_NOFOLLOW で作り、root:root（macOS は root:wheel）にしてから rename します。
- ローカルの API は、つないだまま 60 秒何も送らない接続と、10 秒たっても応答を読まない接続を閉じます。
- status（ローカルの API）とログに、トークンと秘密鍵は出しません。CLI は、サーバーから来た文字の制御文字を伏せて表示します。

## ノード鍵の取り替え

`stiti rotate-key <server>`・ローカルの API の `{"cmd":"rotateKey","server":"..."}`・画面の「鍵を取り替える」で、次の順に行います。

1. 新しい鍵を作り、`pendingPrivateKey` として状態ファイルに先に保存する
2. サーバーに送る（`POST /api/device/rotate-key`）. 断られたら（409 はほかの端末と鍵が重なったとき）pending を消し、今の鍵で使い続ける.
   つながらず届いたか分からないときは pending を残す
3. 送れたら `privateKey` と入れ替えて保存する
4. WireGuard は同じ UDP のソケット（ポート）・TUN のまま鍵だけを替え、コントロール・中継を新しい鍵でつなぎ直す
   （ポートは変わらない. down・up などでサーバーの動きを作り直すときは、同じデーモンの中でそのサーバーが前に 41641 を使っていたなら、
   空くのを 3 秒まで待つ. デーモン自体を立ち上げ直したときは待たない）

自動の取り替えは、`stiti auto-rotate <日数>`（`{"cmd":"autoRotate","days":90}`. `null`・`off` で切る）で選べます（既定は切）。
1 時間ごとに、鍵を作ってからの日数を確かめ、過ぎたサーバーの鍵を取り替えます。失敗したら次の確かめで試し直します。
pending が残っているときは、起動したときにもう一度送ります（同じ鍵を送り直すのは安全）。
コントロールが `STITI-4001`（鍵がサーバーの記録と違う）で閉じられたときは、pending の鍵で試し、Netmap が届けばそれを正式にします。
それもだめなら元の鍵に戻し、ログインし直すよう status に出します。

## 動き（design.md の補足）

- **サーバーごと**に、ノード鍵・トークン・コントロールの接続・WireGuard の UDP のソケット（41641、使われていれば空いているポート）・中継の接続を 1 つずつ持ちます。
  エンドポイントは端末ごと（`endpoints` は 1 つの一覧）なので、UDP のソケットもネットワークごとではなくサーバーごとにしています。
- **ネットワークごと**に TUN を 1 つ作ります（仮想 IP を付け、CIDR を経路にする. MTU 1280. WireGuard のパケットが中継の 1 フレーム 2048 バイトに収まる）。
  同じ相手が複数のネットワークにいるときは、WireGuard のセッションは 1 つで、復号した IP パケットの送り元（相手の仮想 IP）でネットワークを決めます。
- 同時に使うネットワークの CIDR が重なるとき（サーバーをまたいでも確かめる）は、先着順にはしません.
  前に使っていたネットワーク（状態ファイルの `activeNetworks`）が片方だけならそれを使い、それ以外は両方を止めます. 理由は status の `reason` に出ます。
  使わないようにしたネットワーク・Netmap から消えたネットワーク・抜けたサーバーの分は、優先からも外します（down では外さない）。
- 経路は相手ごと: 全エンドポイントに送る → 5 秒で直接の返事がなければ中継（すぐ中継でハンドシェイクし直す）→ 中継の間も 10 秒ごとに直接でハンドシェイクを試す → 直接で受けたらそのアドレスに切り替え → 5 秒受けなければ中継に戻す。
  WireGuard の keepalive は 2 秒（直接の経路が切れたことを 5 秒で気づけるように）。
- 直接届いたパケットの相手は、ハンドシェイクの開始なら `parse_handshake_anon` で公開鍵を、ほかは受け手の index（`receiver_idx >> 8`）で見分けます。
- STUN は WireGuard と同じ UDP のソケットから送ります（NAT の外のポートが WireGuard と同じになる）。エンドポイントは STUN の結果と手元のインターフェースの IPv4（仮想 IP は除く）で、接続のたびと 60 秒ごとに調べ、変わったら送ります。
- コントロールは `hello` → `endpoints` → 25 秒ごとに `ping`。70 秒何も届かなければつなぎ直します。切れたら 1 秒から 60 秒まで指数的に待ちます（中継も同じ）。切れている間も TUN と WireGuard は動かし続けます。
- 中継には 20 秒ごとに KEEPALIVE を送り、60 秒何も届かなければつなぎ直します（中継は 30 秒ごとに KEEPALIVE を送る）。中継の WebSocket は Nagle を切っています（小さなパケットの遅延を避ける）。
- TLS の暗号は ring だけを使います（boringtun も ring を使う. aws-lc-sys の C・cmake のビルドが要らない）。
- デーモンは Ctrl-C と SIGTERM（systemd・launchd の停止）で、ソケットを消して止まります。

## ローカルの API の応答

1 行に JSON を 1 つ（要求は 64KiB まで）。型は `crates/proto/src/local.rs`。

| 要求 | 内容 |
|---|---|
| `{"cmd":"status"}` | 全体の状態 |
| `{"cmd":"watch"}` | 状態が変わるたびに status を送り続ける（画面用） |
| `{"cmd":"login","url":"https://..."}` | 登録を始める（試験用に `"allowInsecureHttp": true` を足せる） |
| `{"cmd":"logout","server":"<url>"}` | そのサーバーから外す（端末を削除） |
| `{"cmd":"up"}`・`{"cmd":"down"}` | 全体を有効・無効にする |
| `{"cmd":"network","server":"<url>","id":"<ID>","enabled":false}` | ネットワークをこの端末だけで使う・使わない（ID は 128 文字まで） |
| `{"cmd":"rotateKey","server":"<url>"}` | ノード鍵を取り替える |
| `{"cmd":"autoRotate","days":90}` | ノード鍵を自動で取り替える間隔（`null` で切る） |
| `{"cmd":"allowCidrs","server":"<url>","cidrs":["10.8.0.0/16"]}` | 受け入れる範囲を足す（`server` がなければ全体. 空で戻す） |

応答は次の形です。

```json
{ "ok": true, "status": { "up": true, "version": "0.1.0", "servers": [
  { "url": "https://vpn.example.com", "name": "会社", "state": "connected", "deviceId": "...", "deviceName": "laptop", "user": "山田",
    "endpoints": ["203.0.113.5:41641"],
    "networks": [ { "id": "...", "name": "開発", "cidr": "100.80.1.0/24", "address": "100.80.1.2", "enabled": true, "active": true,
                    "interface": "utun5",
                    "peers": [ { "deviceId": "...", "name": "server-1", "user": "佐藤", "os": "linux", "address": "100.80.1.3",
                                 "online": true, "route": "direct", "endpoint": "198.51.100.7:41641",
                                 "handshakeSecs": 12, "txBytes": 1234, "rxBytes": 5678 } ] } ] } ] } }
{ "ok": true, "verifyUrl": "https://vpn.example.com/device?code=ABCD-EFGH", "userCode": "ABCD-EFGH" }   ← login
{ "ok": true, "verifyUrl": "...", "userCode": "...", "verifyUrlWarning": "承認の URL（...）が、登録するサーバー（...）と違います..." }   ← login（違うオリジン）
{ "ok": false, "error": "登録していないサーバーです: ..." }
```

`state` は `pending`（承認待ち）・`stopped`（無効）・`connecting`・`connected`、`route` は `none`・`direct`・`relay`。
`watch` は、状態が変わるたびに `status` の応答を送り続けます。

## Windows でのビルド

Windows 10・11（x64）で、管理者の PowerShell から行います。

1. Rust（`rustup default stable-msvc`）と、Visual Studio Build Tools の「C++ によるデスクトップ開発」を入れる。
2. `cargo build --release -p stiti-daemon -p stiti-cli`
3. [wintun.net](https://www.wintun.net/) の `wintun-0.14.1.zip` の `bin\amd64\wintun.dll`（開発元の署名付き. stitid は読み込むときに署名を確かめる）を `target\release\` に置く。
4. `target\release\stitid.exe install` で、サービスとして登録する（`stitid.exe`・`stiti.exe`・`wintun.dll` を `%ProgramFiles%\stiti\` に入れ、システムの PATH に足す）。

## まだないもの

- 中継に、用途を絞ったトークンを使う（今は端末のトークンを中継にも送る. サーバー側の変更も要る）
- macOS・Windows の経路の表（インターフェースの範囲だけを確かめている. Linux は /proc/net/route も見る）
- IPv6 のエンドポイント・仮想 IP
- デーモンも入れるインストーラー（今の .msi・.dmg などは画面のアプリだけ. デーモンは stitid install で入れる）
- macOS の署名・公証、Windows のコード署名
- アプリ（画面）の自動起動の登録
