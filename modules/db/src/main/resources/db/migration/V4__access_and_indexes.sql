-- 登録の申し込みを数える鍵（sbirds.http.RateLimit.keyOf. IPv6 は /64 ごとにまとめる）. 同じ鍵の承認待ちの数を絞るのに使う
alter table device_auth add column client_key text;
create index device_auth_client_key_idx on device_auth (client_key) where device_id is null;

-- 作成の上限を数える（NetworkStore.create）
create index network_created_by_idx on network (created_by);

-- つながっていないのに online のままの端末を探す（DeviceStore.sweepOffline）
create index device_online_last_seen_idx on device (last_seen) where online;
