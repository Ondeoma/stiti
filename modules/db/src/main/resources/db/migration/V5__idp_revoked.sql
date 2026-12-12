-- IdP（sruru）で使えなくなった利用者の印（管理者が手で付ける disabled とは別. IdP で戻したら・ログインしたら外す）.
-- 印がある間は、セッション・API トークン・端末のトークンを断る（トークンは消さないので、戻せばそのまま使える）
alter table app_user add column idp_revoked_at timestamptz, add column idp_revoked_reason text;
