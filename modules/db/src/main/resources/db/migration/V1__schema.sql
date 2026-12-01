-- stiti のスキーマ（適用済みのファイルは書き換えず、変更は新しい番号の V<n>__*.sql を追加する）

create table app_user (
  id             uuid primary key,
  sub            text not null unique,           -- OIDC の sub（開発用ログインは dev:名前）
  name           text not null,
  email          text,
  avatar_url     text,                           -- IdP の画像
  avatar_version int,                            -- 保存したアイコンの版（null なら IdP の画像）
  timezone       text not null default 'Asia/Tokyo',
  disabled       boolean not null default false,
  created_at     timestamptz not null default now(),
  last_login_at  timestamptz
);
create index app_user_email_idx on app_user (lower(email));

-- ユーザーが保存したアイコン（画面で 256×256 にした画像）. あれば IdP の avatar_url より優先する
create table user_avatar (
  user_id      uuid primary key references app_user(id) on delete cascade,
  content_type text not null check (content_type in ('image/png', 'image/jpeg', 'image/gif', 'image/webp')),
  data         bytea not null,
  updated_at   timestamptz not null default now()
);

create table session (
  token_hash bytea primary key,                  -- Cookie の値の SHA-256（値そのものは保存しない）
  user_id    uuid not null references app_user(id) on delete cascade,
  id_token   text,                               -- IdP からログアウトするときの id_token_hint
  created_at timestamptz not null default now(),
  expires_at timestamptz not null
);
create index session_expires_idx on session (expires_at);

-- OIDC のログイン途中の状態（複数ノードのどこに戻ってきてもよいよう DB に置く）
create table login_state (
  state      text primary key,
  verifier   text not null,
  nonce      text not null,
  return_to  text not null default '/',
  created_at timestamptz not null default now()
);

-- API トークン（REST API を Bearer で呼ぶため）. 値は SHA-256 だけを保存する
create table api_token (
  id           uuid primary key,
  user_id      uuid not null references app_user(id) on delete cascade,
  name         text not null,
  prefix       text not null,                    -- 画面に出す先頭部分（stiti_xxxxxx）
  token_hash   bytea not null unique,
  scope        text not null check (scope in ('read', 'write')),
  created_at   timestamptz not null default now(),
  expires_at   timestamptz,
  last_used_at timestamptz,
  revoked_at   timestamptz
);
create index api_token_user_idx on api_token (user_id);

-- ---------------------------------------------------------------- ネットワーク

-- 仮想の LAN. cidr は IPv4（/16〜/30）. 端末がいる間は変えない
create table network (
  id         uuid primary key,
  name       text not null,
  cidr       cidr not null,
  created_by uuid references app_user(id) on delete set null,
  created_at timestamptz not null default now()
);

create table network_member (
  network_id uuid not null references network(id) on delete cascade,
  user_id    uuid not null references app_user(id) on delete cascade,
  role       text not null check (role in ('owner', 'member')),
  added_at   timestamptz not null default now(),
  primary key (network_id, user_id)
);
create index network_member_user_idx on network_member (user_id);

-- ---------------------------------------------------------------- 端末

-- 端末（サーバーごとに登録する）. node_key は WireGuard の公開鍵（base64. 秘密鍵は端末の外に出さない）.
-- token_hash は端末のトークン（stitid_）の SHA-256. endpoints は端末が知らせた UDP のアドレス（ip:port）
create table device (
  id          uuid primary key,
  user_id     uuid not null references app_user(id) on delete cascade,
  name        text not null,
  os          text not null default '',
  node_key    text not null unique,
  token_hash  bytea not null unique,
  endpoints   text[] not null default '{}',
  online      boolean not null default false,
  control_conn uuid,                             -- いまつないでいるコントロールの接続（オフラインにするのは、この接続が切れたときだけ）
  last_seen   timestamptz,
  created_at  timestamptz not null default now()
);
create index device_user_idx on device (user_id);

-- 端末が入っているネットワークと、その中の仮想 IP（入ったときに割り当て、抜けるまで変えない）
create table network_device (
  network_id uuid not null references network(id) on delete cascade,
  device_id  uuid not null references device(id) on delete cascade,
  address    inet not null,
  joined_at  timestamptz not null default now(),
  primary key (network_id, device_id),
  unique (network_id, address)
);
create index network_device_device_idx on network_device (device_id);

-- 端末の登録の申し込み（RFC 8628 に似た流れ）. device_code は SHA-256 だけを保存する.
-- 承認されたら device_id が入る. 端末がトークンを受け取るときに、トークンを作って端末にハッシュを残し、この行を消す
create table device_auth (
  code_hash  bytea primary key,
  user_code  text not null unique,
  name       text not null,
  os         text not null default '',
  node_key   text not null,
  client_ip  text,                               -- 申し込んだ IP（承認の画面に出す. 他人の申し込みを承認させる手口に気付けるように）
  device_id  uuid references device(id) on delete cascade,
  created_at timestamptz not null default now(),
  expires_at timestamptz not null
);
create index device_auth_expires_idx on device_auth (expires_at);
