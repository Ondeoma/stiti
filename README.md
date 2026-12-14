# stiti

端末どうしを WireGuard のトンネルでつなぎ、仮想の LAN（ネットワーク）を作るメッシュ型の VPN です。sbirds シリーズの 1 つです。

- **サーバー**（`modules/`）: コーディネーション（端末の登録・ネットワーク・仮想 IP・相手の一覧の配布）、中継（直接つながらないときの保険. TLS の 443 上の WebSocket）、STUN（UDP 3478）。sbirds シリーズと同じ技術（Scala 3.9・http4s・doobie・PostgreSQL・Scalactive）。
- **端末側**（`client/`）: 常駐のデーモン・CLI・画面のアプリ（Rust・Tauri 2）。

設計は [docs/design.md](docs/design.md) にあります。

## サーバーの開発

```bash
docker compose -f docker-compose.dev.yml up -d
source scripts/dev-env.sh
scripts/dev-restart.sh
```

- API: http://localhost:8124 、画面: `cd frontend && npm install && npm run dev`（http://localhost:5203）
- STUN: UDP 3478
- テスト: `sbt test`（開発用の DB が必要）

## 主な設定（環境変数）

| 変数 | 内容 |
|---|---|
| `PUBLIC_URL` | 公開 URL（画面・端末の登録の URL） |
| `DATABASE_URL`・`DATABASE_USER`・`DATABASE_PASSWORD` | PostgreSQL |
| `OIDC_ISSUER`・`OIDC_CLIENT_ID`・`OIDC_CLIENT_SECRET`・`OIDC_ALLOWED_GROUPS` | sruru（OIDC）でのログイン |
| `STITI_ROLES` | 動かす役目（既定 `coord,relay,stun`） |
| `RELAY_URL` | 端末に配る中継の URL（既定は `PUBLIC_URL` の `/relay`） |
| `STUN_PORT`・`STUN_BIND`・`STUN_PUBLIC` | STUN の待ち受け（既定 3478）と、端末に配る宛先（既定は `PUBLIC_URL` のホスト） |
| `RELAY_RATE_KB` | 中継で端末ごとに送れる量（KB/秒. 既定 2048） |
| `SERVER_NAME` | 端末に見せるサーバーの名前 |
| `TRUSTED_PROXIES` | 前段のリバースプロキシの IP か CIDR（カンマ区切り）。ここから来た要求だけ `X-Forwarded-For` を信じる。設定しないと、全部の要求がプロキシの IP で数えられ、回数の制限にすぐ当たる |
| `RATE_LIMIT_AUTH`・`RATE_LIMIT_PUBLIC` | IP ごとの 1 分あたりの回数（既定 20・120）。WebSocket をつなぐ回数は、別に 1 分 600 回まで |
| `RATE_LIMIT_MEMBER_ADD` | メンバーの追加を利用者ごとに数える 1 分あたりの回数（既定 10. 0 なら数えない。`RATE_LIMIT_NODES` で割る）。超えたら 429 |
| `SESSION_DAYS` | ログインを保つ日数（既定 14） |
| `DEVICE_REAUTH_DAYS` | 持ち主が最後にログインしてから、端末のトークン・API トークンを使える日数（既定 30. 0 なら無期限）。IdP の知らせが届かないときの保険 |
| `ADMIN_SUBS` | サーバー全体の管理者（IdP の `sub`. カンマ区切り. 開発用のログインは `dev:名前`）。画面の「利用者の管理」で、利用をやめた人を無効にできる（ログイン・API トークン・端末がすぐに使えなくなる） |

- ネットワークのメンバーはメールアドレスで加えます。IdP が sruru なら、sruru で stiti を使える人を、まだ一度もログインしていなくても加えられます（メールアドレスがそのまま一致する人だけ）。加えられた人には、次に画面を開いたときに知らせが出ます。加えられなかったとき（見つからないなど）も応答は同じなので、メンバーの一覧で確かめてください。
- 端末があなたの名前で承認されると、次に画面を開いたとき（承認したのとは別のブラウザ・端末でも）「新しい端末が加わりました」と出ます。心当たりがなければ「自分ではない（削除する）」でその場で消せます。知らせは既読にするか、30 日で消えます。
- sruru で無効にした・アクセスを許すグループから外した・同意を取り消した・削除した人は、stiti でも自動で止まります（セッションを消し、端末の接続を切り、API トークン・端末のトークンを断る）。sruru で戻すと自動で戻ります（端末は登録し直さずにつながる）。sruru のアプリの設定で `user_update_uri` に `https://<stiti>/auth/user-events` を登録してください。取りこぼしに備え、1 日 1 回 sruru と照らし合わせます。

## 複数台で動かすとき（冗長化）

同じものを何台でも並べ、前段のロードバランサー（WebSocket を通す. タイムアウトは長めに）で振り分けます。各ノードに次を設定してください。

| 変数 | 内容 |
|---|---|
| `NODE_URL` | ほかのノードから届くこのノードの URL（内側のネットワーク. 例 `http://10.0.0.11:8080`）。設定すると、中継どうしでつなぎます |
| `NODE_ID` | ノードの名前（既定はホスト名. ノードごとに違う値） |
| `CLUSTER_SECRET` | 中継どうしの接続の秘密値（16 文字以上のランダムな値. 全ノード共通） |
| `STUN_PUBLIC` | 全ノードの STUN の宛先（例 `vpn1.example.com:3478,vpn2.example.com:3478`） |

- 端末はどのノードの中継につないでもよく、相手がほかのノードにいれば、中継どうしで運びます。ノードが落ちても、端末はほかのノードにつなぎ直します。
- 中継どうしの接続は 1 本で両向きに運びます。再起動したノードは起動してすぐにほかのノードへつなぐので、ほかのノードがハートビートで気づいてつなぎ返すのを待たずに運べます。前段のロードバランサーは、止まったノードにつなげなかった要求をほかのノードへ送り直す設定（HAProxy の `option redispatch`）にしてください。
- 相手の一覧の変更は PostgreSQL の LISTEN/NOTIFY で全ノードに伝わります。PostgreSQL も冗長にしてください（Patroni など）。
- `/relay/mesh`（中継どうしの入口）は、ロードバランサーで外に出さないでください（秘密値で守っていますが、外から使うものではありません）。
- 試験環境: `scripts/ha-up.sh` で 3 台 + HAProxy + 試験用の端末 2 台を起動し、`scripts/ha-test.sh` でノードを 1 台ずつ止めながら ping を確かめます（`docker compose -f docker-compose.ha.yml down -v` で片付け）。
