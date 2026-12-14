-- 端末を承認したことの知らせ（持ち主が次に画面を開いたときに出す. 承認したのとは別のブラウザ・端末でも出るよう DB に置く）.
-- 名前・OS・申し込んだ IP は承認したときの値を写しておく（端末を外したり名前を変えたりしても、何が加わったかは分かるように）.
-- 端末を外したら device_id は空になる. 承認してから 30 日で消す（DeviceStore.NoticeDays）
create table device_notice (
  id          uuid primary key,
  user_id     uuid not null references app_user(id) on delete cascade,
  device_id   uuid references device(id) on delete set null,
  device_name text not null,
  os          text not null default '',
  client_ip   text,
  approved_at timestamptz not null default now(),
  read_at     timestamptz
);
create index device_notice_unread_idx on device_notice (user_id, approved_at) where read_at is null;
create index device_notice_approved_idx on device_notice (approved_at);
