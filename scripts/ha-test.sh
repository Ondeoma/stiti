#!/usr/bin/env bash
# 複数台の構成の試験（scripts/ha-up.sh の後に）:
#   2 台の端末を登録して同じネットワークに入れ、中継でつながることを確かめる.
#   続けて、サーバーを 1 台ずつ止めては戻しながら、ping が通り続けるかを確かめる.
# 端末は別々のネットワークにいるので、直接はつながらず、必ず中継（どのノードかは HAProxy しだい）を通る.
set -euo pipefail
cd "$(dirname "$0")/.."
dc() { docker compose -f docker-compose.ha.yml "$@"; }
base=http://localhost:8130
jar=$(mktemp); trap 'rm -f "$jar"' EXIT
api() { curl -sf -b "$jar" -c "$jar" -H 'X-Stiti: 1' -H 'Content-Type: application/json' "$@"; }
json() { python3 -c "import json,sys; d=json.load(sys.stdin); print($1)"; }

api -X POST "$base/auth/dev-login" -d '{"name":"ha-test"}' >/dev/null
net=$(api -X POST "$base/api/networks" -d '{"name":"ha"}' | json 'd["id"]')
for c in client1 client2; do
  code=$(dc exec -T "$c" stiti login http://haproxy:8080 --no-wait --allow-insecure-http | sed -n 's/^確認用のコード: //p')
  api -X POST "$base/api/device/approve" -d "{\"userCode\":\"$code\",\"networks\":[\"$net\"],\"name\":\"$c\"}" >/dev/null
  echo "${c} を承認しました（${code}）"
done

ip_of() { dc exec -T "$1" stiti status --json | json '[n["address"] for s in d["servers"] for n in s.get("networks",[]) if n.get("active")][0]' 2>/dev/null; }
for _ in $(seq 1 30); do ip2=$(ip_of client2 || true); [ -n "$ip2" ] && [ -n "$(ip_of client1 || true)" ] && break; sleep 1; done
echo "client2 の仮想 IP: $ip2"

ping_ok() { dc exec -T client1 ping -c "$1" -i 0.5 -W 1 "$ip2" | tail -2; }
echo "== すべてのノードが動いているとき"
for _ in $(seq 1 20); do dc exec -T client1 ping -c 1 -W 1 "$ip2" >/dev/null 2>&1 && break; done
ping_ok 10
dc exec -T client1 stiti status | grep -E "client2|中継|直接" || true

for n in app1 app2 app3; do
  echo "== $n を止める"
  dc stop "$n" >/dev/null
  ping_ok 40
  dc start "$n" >/dev/null
  # 戻ったノードが HAProxy に入り、中継どうしでつながるまで待つ
  sleep 12
done
echo "== 中継どうしのつながり"
for n in app1 app2 app3; do dc logs "$n" 2>&1 | grep "relay mesh" | tail -2; done
