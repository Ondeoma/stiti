# stiti

端末どうしを WireGuard のトンネルでつなぎ、仮想の LAN（ネットワーク）を作るメッシュ型の VPN です。sbirds シリーズの 1 つです。

- **サーバー**（`modules/`）: コーディネーション（端末の登録・ネットワーク・仮想 IP・Netmap の配布）、中継（直接つながらないときの保険. TLS の 443 上の WebSocket）、STUN（UDP 3478）。sbirds シリーズと同じ技術（Scala 3.9・http4s・doobie・PostgreSQL・Scalactive）。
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

## 複数台で動かすとき

- 中継の接続は、それぞれのノードの中にだけあります。中継は 1 台で動かし（`STITI_ROLES=relay` のノード）、ほかのノードには `RELAY_URL` でその URL を設定してください。設定しないと各ノードが自分の `/relay` を配るので、相手が別のノードにつないでいると中継が届きません。
- Netmap の変更は PostgreSQL の LISTEN/NOTIFY で全ノードに伝わるので、コントロール（`coord`）は何台でも並べられます。
