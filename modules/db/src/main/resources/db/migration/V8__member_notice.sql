-- ネットワークのメンバーに加えられたことの知らせ（加えられた人が次に画面を開いたときに出す. 同意なしに加えられるので、気付けるように）.
-- ネットワークの名前・加えた人の名前・役割は加えたときの値を写しておく（あとで名前を変えたり、ネットワークを消したりしても分かるように）.
-- ネットワークを消したら network_id は空になる. 加えてから 30 日で消す（DeviceStore.NoticeDays. 端末の承認の知らせと同じ）
create table member_notice (
  id           uuid primary key,
  user_id      uuid not null references app_user(id) on delete cascade,
  network_id   uuid references network(id) on delete set null,
  network_name text not null,
  added_by     text not null,
  role         text not null,
  added_at     timestamptz not null default now(),
  read_at      timestamptz
);
create index member_notice_unread_idx on member_notice (user_id, added_at) where read_at is null;
create index member_notice_added_idx on member_notice (added_at);
