#!/usr/bin/env bash
# 複数台の構成の試験（scripts/ha-up.sh の後に）:
#   2 台の端末を登録して同じネットワークに入れ、中継でつながることを確かめる.
#   続けて、サーバーを 1 台ずつ止めては戻しながら、ping が通り続けるかを確かめる.
# 端末は別々のネットワークにいるので、直接はつながらず、必ず中継（どのノードかは HAProxy しだい）を通る.
# 端末どうしの ping という固有の流れなので、lib.sh の ha_check は使わず、道具（ha_login・ha_api・ha_retry など）だけを使う
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/lib.sh
HA_BASE=${BASE:-$(ha_base)}
ha_login ha-test
net=$(ha_api POST /api/networks '{"name":"ha"}' | ha_json 'd["id"]')
for c in client1 client2; do
  code=$($HA_DC exec -T "$c" stiti login http://haproxy:8080 --no-wait --allow-insecure-http | sed -n 's/^確認用のコード: //p')
  ha_api POST /api/device/approve "{\"userCode\":\"$code\",\"networks\":[\"$net\"],\"name\":\"$c\"}" >/dev/null
  echo "${c} を承認しました（${code}）"
done

# 端末の仮想 IP（つながるまで出ない）
ip_of() { $HA_DC exec -T "$1" stiti status --json | ha_json '[n["address"] for s in d["servers"] for n in s.get("networks",[]) if n.get("active")][0]'; }
ha_retry ip_of client1 >/dev/null
ip2=$(ha_retry ip_of client2)
echo "client2 の仮想 IP: $ip2"

ping_ok() { $HA_DC exec -T client1 ping -c "$1" -i 0.5 -W 1 "$ip2" | tail -2; }
echo "== すべてのノードが動いているとき"
ha_retry $HA_DC exec -T client1 ping -c 1 -W 1 "$ip2" >/dev/null
ping_ok 10
$HA_DC exec -T client1 stiti status | grep -E "client2|中継|直接" || true

nodes=$(ha_nodes)
for n in $nodes; do
  echo "== $n を止める"
  $HA_DC stop "$n" >/dev/null 2>&1
  ping_ok 40
  $HA_DC start "$n" >/dev/null 2>&1
  # 戻ったノードが HAProxy に入り、中継どうしでつながるまで待つ
  sleep 12
done
echo "== 中継どうしのつながり"
for n in $nodes; do $HA_DC logs "$n" 2>&1 | grep "relay mesh" | tail -2; done
echo "ALL OK"
