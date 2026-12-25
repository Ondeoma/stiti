package stiti.db

import sbirds.db.*
import cats.effect.*
import cats.syntax.all.*
import doobie.*
import doobie.implicits.*
import doobie.postgres.implicits.*
import sbirds.auth.{IdpProfile, IdpUser}
import stiti.shared.*

import java.time.Instant
import java.util.UUID

/**
 * avatarUrl は表示するアイコン（保存したものがあればその URL、なければ IdP の画像）.
 * disabled は使えない人か（管理者が無効にした、または IdP（sruru）で止めた. UserCols.usable）.
 */
final case class User(id: UUID,
                      sub: String,
                      name: String,
                      email: Option[String],
                      avatarUrl: Option[String],
                      timezone: String,
                      disabled: Boolean,
                      avatarUploaded: Boolean) {
  def me: MeDto = MeDto(id, name, email, avatarUrl, timezone, avatarUploaded, avatarSynced = IdpAvatar.synced)
  def brief: UserBrief = me.brief
}

/** app_user の列（別名 a）. */
object UserCols {

  /** 表示するアイコンの URL（保存したもの、なければ IdP の画像）. */
  def avatar(a: String): Fragment = SavedAvatar.url(a)

  /** 自分のアイコンを保存して、それを表示しているか（連携中は false）. */
  def uploaded(a: String): Fragment = SavedAvatar.uploaded(a)

  /** UserBrief の列（id, name, email, アイコン）. */
  def brief(a: String): Fragment = Fragment.const(s"$a.id, $a.name, $a.email,") ++ avatar(a)

  /** 管理者が無効にしておらず、IdP（sruru）でも止めていない利用者か. */
  def usable(a: String): Fragment = Fragment.const(s"(not $a.disabled and $a.idp_revoked_at is null)")

  /**
   * 使える状態の利用者か: 無効にされておらず（usable）、reauthDays が正なら、最後にログインしてからその日数以内.
   * IdP（sruru）で外された人はログインできないので、端末のトークン・API トークンもこの日数で使えなくなる.
   */
  def active(a: String, reauthDays: Int): Fragment =
    if reauthDays <= 0 then usable(a)
    else usable(a) ++ Fragment.const(s"and $a.last_login_at > now() - make_interval(days => $reauthDays)")
}

/**
 * ユーザー・セッション・ログイン途中の状態・API トークン.
 * reauthDays は、最後にログインしてから API トークンを使える日数（0 なら無期限. UserCols.active）.
 */
final class UserStore(xa: Transactor[IO], reauthDays: Int = 0) extends SessionTxStore(xa)
  with sbirds.db.ApiTokenRows
  with sbirds.db.SavedAvatar
  with sbirds.db.UserAdmin {

  // アイコンの連携の有無で変わるので、使うたびに組む
  private def cols = fr"app_user.id, sub, name, email," ++ UserCols.avatar("app_user") ++
    fr", timezone, not" ++ UserCols.usable("app_user") ++ fr"," ++ UserCols.uploaded("app_user")

  /**
   * ログインのたびに作成・更新する（名前・メール・アイコンは IdP の値に合わせる）.
   * IdP で止めた印も外す（ログインできたのは、IdP が使ってよいと判断したため. 管理者の disabled は変えない）.
   */
  def upsert(sub: String, name: String, email: Option[String], avatar: Option[String]): IO[User] = tx(
    (fr"""insert into app_user (id, sub, name, email, avatar_url, last_login_at) values (${UUID.randomUUID()}, $sub, $name, $email, $avatar, now())
          on conflict (sub) do update set name = excluded.name, email = excluded.email,
            avatar_url = excluded.avatar_url, last_login_at = now(), idp_revoked_at = null, idp_revoked_reason = null
          returning""" ++ cols).query[User].unique
  )

  /**
   * まだ一度もログインしたことのない IdP（sruru）の利用者を、ネットワークのメンバーに加えられるよう先に登録する（すでにあれば何もしない）.
   * sub だけで結び付け、last_login_at は空のまま. ログインしたときに upsert が同じ行の名前・メール・アイコンを IdP の値に合わせる.
   */
  def preRegister(u: IdpUser): IO[Unit] = tx(
    sql"""insert into app_user (id, sub, name, email) values (${UUID.randomUUID()}, ${u.sub}, ${u.name}, ${u.email})
          on conflict (sub) do nothing""".update.run
  ).void

  def find(id: UUID): IO[Option[User]] = tx(findC(id))

  def findC(id: UUID)
    : ConnectionIO[Option[User]] = (fr"select" ++ cols ++ fr"from app_user where id = $id").query[User].option

  /** メールアドレス・ID で1人を決める（共有の相手の指定）. */
  def resolve(s: String): IO[Option[User]] = tx {
    val t = s.trim
    scala.util.Try(UUID.fromString(t)).toOption match {
      case Some(id) => findC(id).map(_.filterNot(_.disabled))
      // 同じメールアドレスの人が複数いるときは、どの人か決められないので見つからないことにする
      case None => (fr"select" ++ cols ++ fr"from app_user where" ++ UserCols.usable("app_user") ++
          fr"and lower(email) = lower($t) limit 2")
          .query[User].to[List].map {
            case List(u) => Some(u)
            case _ => None
          }
    }
  }

  // ---------------------------------------------------------------- アイコン

  /** 保存したアイコン. 見られるのは本人と、同じネットワークのメンバーだけ（ID を知っているだけの人には見せない）. */
  def avatar(id: UUID, viewer: UUID): IO[Option[(String, Array[Byte])]] = tx(
    sql"""select content_type, data from user_avatar where user_id = $id and ($id = $viewer or exists(
            select 1 from network_member a join network_member b on b.network_id = a.network_id
            where a.user_id = $viewer and b.user_id = $id))""".query[(String, Array[Byte])].option
  )

  // ---------------------------------------------------------------- セッション

  /** claims: LoginResult.sessionClaims（アプリの一覧・アカウントの確かめに要る項目だけ. ID トークンそのものは持たない）. */
  def createSession(hash: Array[Byte], userId: UUID, claims: Option[String], expires: Instant): IO[Unit] = tx(
    sessions.create(hash, userId, expires, claims)
  )

  def findSession(hash: Array[Byte], now: Instant): IO[Option[User]] = tx(
    sessions.userId(hash, now).flatMap {
      case None => none[User].pure[ConnectionIO]
      case Some(uid) => findC(uid).map(_.filterNot(_.disabled))
    }
  )

  /**
   * 期限の切れたセッション・ログイン途中の状態・端末の登録の申し込みと、失効させてから30日たった API トークン、
   * 古くなった端末の承認の知らせ・メンバーに加えられた知らせ（DeviceStore.NoticeDays）を消す.
   */
  def purgeExpired(now: Instant): IO[Unit] = tx(sessions.purge(now) *>
    sql"delete from api_token where revoked_at < now() - interval '30 days'".update.run *>
    sql"delete from device_auth where expires_at < $now".update.run *>
    sql"delete from device_notice where approved_at < now() - make_interval(days => ${DeviceStore.NoticeDays})".update.run *>
    sql"delete from member_notice where added_at < now() - make_interval(days => ${DeviceStore.NoticeDays})".update.run.void)

  // ---------------------------------------------------------------- API トークン

  /** 有効なトークンの持ち主とスコープ. 最後に使った日時は1分に1回だけ書く. */
  def findToken(hash: Array[Byte], now: Instant): IO[Option[(User, UUID, String)]] = tx(
    sql"""select id, user_id, scope from api_token
          where token_hash = $hash and revoked_at is null and (expires_at is null or expires_at > $now)"""
      .query[(UUID, UUID, String)].option.flatMap {
        case None => none[(User, UUID, String)].pure[ConnectionIO]
        case Some((id, uid, scope)) =>
          sql"update api_token set last_used_at = $now where id = $id and (last_used_at is null or last_used_at < $now - interval '1 minute')".update.run *>
            (fr"select" ++ cols ++ fr"from app_user where id = $uid and" ++ UserCols.active("app_user", reauthDays))
              .query[User].option.map(_.map(u => (u, id, scope)))
      }
  )

  // ---------------------------------------------------------------- サーバー全体の管理

  /** 利用者の一覧（サーバー全体の管理者の画面）. */
  def listForAdmin: IO[List[AdminUserDto]] = tx(
    sql"""select a.id, a.name, a.email, a.disabled, a.idp_revoked_at is not null, a.last_login_at,
                 (select count(*) from device d where d.user_id = a.id)::int
          from app_user a order by a.disabled or a.idp_revoked_at is not null, a.name, a.created_at"""
      .query[(UUID, String, Option[String], Boolean, Boolean, Option[Instant], Int)].to[List]
      .map(_.map(r => AdminUserDto(r._1, r._2, r._3, r._4, r._5, r._6.map(_.toString), r._7)))
  )

  /**
   * 利用者を無効にする・戻す. 無効にするときは、セッションを消し、API トークンを失効させる（端末は残すが、
   * 持ち主が無効の間は使えない）. 見つからなければ false.
   */
  def setDisabled(id: UUID, disabled: Boolean): IO[Boolean] = tx(
    sql"update app_user set disabled = $disabled where id = $id".update.run.flatMap(n =>
      if n == 0 then false.pure[ConnectionIO]
      else if !disabled then true.pure[ConnectionIO]
      else
        sql"delete from session where user_id = $id".update.run *>
          sql"update api_token set revoked_at = now() where user_id = $id and revoked_at is null".update.run.as(true)
    )
  )

  // ---------------------------------------------------------------- IdP（sruru）で止める・戻す

  /** IdP で止める・戻す SQL（sbirds-lib の IdpRevokeSql）. */
  private val idp = IdpRevokeSql()

  /**
   * IdP で止める: 印を付け（付いていれば時刻は変えない）、セッションを消す. API トークン・端末のトークンは消さず、使うたびに印を見て断る.
   * 何度呼んでも同じ結果になる. 止めた人の ID を返す（知らない sub は None）.
   */
  def idpRevoke(sub: String, reason: String): IO[Option[UUID]] = tx(idp.revoke(sub, reason)).map(_.map(_.id))

  /** IdP で止めた印だけを外す（管理者の disabled は変えない）. 印を外した人の ID を返す（知らない sub・止めていない人は None）. */
  def idpRestore(sub: String): IO[Option[UUID]] = tx(idp.restore(sub))

  /** IdP で値が変わった: 名前・メールアドレス・アイコンの URL を合わせる（無い値は今のまま. 知らない sub は何もしない）. 合わせた人の ID を返す. */
  def updateFromIdp(sub: String, p: IdpProfile): IO[Option[UUID]] = tx(idp.update(sub, p))

  /** IdP（sruru）の利用者の sub の一覧（照らし合わせ用. 止めた人も含める. 開発用のログインの人は除く）. */
  def idpSubs: IO[List[String]] = tx(idp.subs())
}
