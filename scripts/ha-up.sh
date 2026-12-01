#!/usr/bin/env bash
# 複数台の構成の試験環境を起動する（初回はイメージを作る. 端末のビルドに数分かかる）
set -euo pipefail
cd "$(dirname "$0")/.."
scripts/dist.sh
docker compose -f docker-compose.ha.yml build
docker compose -f docker-compose.ha.yml up -d
echo "HAProxy（http://localhost:8130/healthz）を待っています..."
for _ in $(seq 1 90); do curl -sf http://localhost:8130/healthz >/dev/null && break; sleep 2; done
curl -s http://localhost:8130/healthz; echo
