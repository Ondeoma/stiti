# 開発用の環境変数（source scripts/dev-env.sh）。docker-compose.dev.yml の DB を使う
export DATABASE_URL=jdbc:postgresql://localhost:54445/stiti DATABASE_USER=stiti DATABASE_PASSWORD=stiti
# 画面は Vite の開発サーバー（:5203. /api・/auth を :8124 へ中継する）から開くので、公開 URL もそちらにする
export PUBLIC_URL=${PUBLIC_URL:-http://localhost:5203} HTTP_PORT=${HTTP_PORT:-8124}
# 端末（client/）からは Vite を通さず、サーバーに直接つなぐ（コントロール・中継の WebSocket）. 中継の URL もサーバーを指す
export RELAY_URL=${RELAY_URL:-ws://localhost:8124/relay}
# STUN（UDP）. 開発では手元の端末から試すので localhost
export STUN_PORT=${STUN_PORT:-3478} STUN_PUBLIC=${STUN_PUBLIC:-127.0.0.1:3478}
# 認証: OIDC=dev なら開発用の IdP（scripts/dev-idp.sh、:9097）で OIDC のログインを試す。それ以外は名前だけの開発用ログイン
if [ "${OIDC:-}" = "dev" ]; then
  export OIDC_ISSUER=http://localhost:9097 OIDC_CLIENT_ID=stiti OIDC_CLIENT_SECRET=stiti-dev-secret-0123456789 OIDC_ALLOW_ANY_USER=true
  unset DEV_LOGIN
else
  export DEV_LOGIN=true
  unset OIDC_ISSUER OIDC_CLIENT_ID OIDC_CLIENT_SECRET
fi
