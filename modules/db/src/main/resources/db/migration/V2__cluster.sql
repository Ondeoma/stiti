-- 複数台の構成: 中継のノードの登録（ハートビート）. 中継どうしは、ここに載っている生きたノードにつなぐ（sbirds-lib の Cluster）
create table cluster_node (
  node_id      text primary key,
  internal_url text not null,
  started_at   timestamptz not null default now(),
  heartbeat_at timestamptz not null default now()
);
