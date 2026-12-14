package stiti.db

import sbirds.db.*
import cats.data.EitherT
import cats.effect.*
import cats.syntax.all.*
import doobie.*
import doobie.implicits.*
import doobie.postgres.implicits.*
import stiti.core.*
import stiti.shared.*

import java.time.Instant
import java.util.UUID

/** 端末のトークンで分かる、端末と持ち主. */
final case class DeviceRow(id: UUID, userId: UUID, name: String, os: String, deviceKey: String, userName: String)

/** 相手の一覧にある相手. */
final case class PeerRow(deviceId: UUID,
                         name: String,
                         user: String,
                         os: String,
                         deviceKey: String,
                         address: String,
                         endpoints: List[String],
                         online: Boolean,
                         lastSeen: Option[Instant])

/** 相手の一覧に入るネットワーク（自分の仮想 IP と相手）. */
final case class NetRow(id: UUID, name: String, cidr: String, address: String, peers: List[PeerRow])

/** 登録の申し込みの結果. */
enum TokenResult {
  case Pending
  case Approved(deviceId: UUID, token: String)
  case NotFound
}

/** 承認の結果. joinFailed は、入れなかったネットワーク（メンバーでない・空いている仮想 IP がない）. */
final case class Approved(deviceId: UUID, affected: List[UUID], joinFailed: List[UUID])

object DeviceStore {

  /** 1 人が登録できる端末の数. */
  val MaxDevicesPerUser = 100

  /** 知らせ（端末の承認・メンバーに加えられた）を残す日数（既読にしなくても、これを過ぎたら消す）. */
  val NoticeDays = 30

  /** 一度に返す知らせの数（新しいものから）. */
  val MaxNotices = 50

  /** 同じ端末の鍵の登録・取り替えが同時に来て一意の制約に当たったら、DeviceKeyTaken にする. */
  def keyTaken[A]: PartialFunction[Throwable, Either[ErrorCode, A]] = {
    case e: java.sql.SQLException if e.getSQLState == "23505" => Left(ErrorCode.DeviceKeyTaken)
  }
}

/**
 * 端末・登録の申し込み・相手の一覧.
 * reauthDays は、持ち主が最後にログインしてから端末を使える日数（0 なら無期限. UserCols.active）.
 */
final class DeviceStore(xa: Transactor[IO], reauthDays: Int = 0) extends TxStore(xa) {

  private val rowCols = fr"d.id, d.user_id, d.name, d.os, d.node_key, u.name"

  /** 持ち主が使える状態か（無効にされていない・ログインの期限内）. */
  private val ownerActive: Fragment = UserCols.active("u", reauthDays)

  // ---------------------------------------------------------------- 登録の申し込み

  /**
   * 申し込みを記録する. 同じ鍵（clientKey. IPv6 は /64）の承認待ちは maxPending 件までにし、超える分は古いものから消す
   * （断ると、同じ NAT の後ろのだれかが溜めただけで、ほかの人が登録できなくなるため）.
   */
  def startAuth(codeHash: Array[Byte],
                userCode: String,
                name: String,
                os: String,
                deviceKey: String,
                clientIp: Option[String],
                clientKey: Option[String],
                expires: Instant,
                maxPending: Int): IO[Unit] = tx(
    clientKey.traverse_(k =>
      sql"""delete from device_auth where code_hash in (
              select code_hash from device_auth where client_key = $k and device_id is null and expires_at > now()
              order by created_at desc offset ${(maxPending - 1).max(0)})""".update.run
    ) *>
      sql"""insert into device_auth (code_hash, user_code, name, os, node_key, client_ip, client_key, expires_at)
          values ($codeHash, $userCode, $name, $os, $deviceKey, $clientIp, $clientKey, $expires)""".update.run.void
  )

  /** 承認を待っている申し込み（期限内で、まだ承認されていないもの）と、申し込んだ人の鍵（clientKey）. */
  def pendingAuth(userCode: String): IO[Option[(DeviceAuthDto, Option[String])]] = tx(
    sql"""select user_code, name, os, node_key, client_ip, created_at, expires_at, client_key from device_auth
          where user_code = $userCode and device_id is null and expires_at > now()"""
      .query[(String, String, String, String, Option[String], Instant, Instant, Option[String])].option.map(_.map(r =>
        (DeviceAuthDto(r._1, r._2, r._3, r._4, r._5, r._6.toString, r._7.toString), r._8)
      ))
  )

  /**
   * 承認する. 同じ端末の鍵の端末がすでにあれば断る（ほかの人のものも、自分のものも. 公開鍵は相手の一覧で
   * 同じネットワークの全員に見えるので、既存の端末のトークンを作り直させる手口を防ぐ）.
   * networks のうち、その人がメンバーのものに入れる（ID の順に入れて、同時の承認でデッドロックしない）.
   * (端末の ID, 相手の一覧を配り直す端末, 入れなかったネットワーク) を返す.
   */
  def approve(userCode: String,
              userId: UUID,
              name: Option[String],
              networks: List[UUID],
              join: (UUID, UUID) => ConnectionIO[Either[ErrorCode, List[UUID]]])
    : IO[Either[ErrorCode, Approved]] = tx(
    (for {
      req <- EitherT.fromOptionF(
        sql"""select name, os, node_key, client_ip from device_auth
              where user_code = $userCode and device_id is null and expires_at > now() for update"""
          .query[(String, String, String, Option[String])].option,
        ErrorCode.DeviceAuthNotFound
      )
      (reqName, os, key, ip) = req
      owner <- EitherT.liftF(sql"select user_id from device where node_key = $key".query[UUID].option)
      _ <- EitherT.fromEither[ConnectionIO](owner match {
        case Some(o) if o != userId => Left(ErrorCode.DeviceKeyTaken)
        case Some(_) => Left(ErrorCode.DeviceAlreadyRegistered)
        case None => Right(())
      })
      n <- EitherT.liftF(sql"select count(*)::int from device where user_id = $userId".query[Int].unique)
      _ <- EitherT.cond[ConnectionIO](n < DeviceStore.MaxDevicesPerUser, (), ErrorCode.DeviceLimitReached)
      a <- EitherT.liftF(createAndJoin(userCode, userId, name.getOrElse(reqName), os, key, ip, networks, join))
    } yield a).value
  ).recover(DeviceStore.keyTaken[Approved])

  private def createAndJoin(userCode: String,
                            userId: UUID,
                            name: String,
                            os: String,
                            key: String,
                            clientIp: Option[String],
                            networks: List[UUID],
                            join: (UUID, UUID) => ConnectionIO[Either[ErrorCode, List[UUID]]])
    : ConnectionIO[Approved] = {
    val id = UUID.randomUUID()
    // トークンは端末が受け取るときに作る. それまでは誰も知らない乱数のハッシュを入れておく.
    // 受け取りが期限の直前にならないよう、承認したら受け取りの期限を少し延ばす
    sql"""insert into device (id, user_id, name, os, node_key, token_hash)
          values ($id, $userId, $name, $os, $key, ${sbirds.auth.Crypto.sha256(
        sbirds.auth.Crypto.randomToken()
      )})""".update.run *>
      sql"""update device_auth set device_id = $id, expires_at = greatest(expires_at, now() + interval '2 minutes')
            where user_code = $userCode""".update.run *>
      // 持ち主への知らせ（ほかのブラウザ・端末で画面を開いたときにも出る. 他人の申し込みを承認させられたときに気付けるように）
      sql"""insert into device_notice (id, user_id, device_id, device_name, os, client_ip)
            values (${UUID.randomUUID()}, $userId, $id, $name, $os, $clientIp)""".update.run *>
      networks.distinct.sortBy(_.toString).traverse { net =>
        sql"select exists(select 1 from network_member where network_id = $net and user_id = $userId)"
          .query[Boolean].unique.flatMap(member =>
            if member then join(net, id).map(_.fold(_ => (Nil, Some(net)), ids => (ids, None)))
            else (List.empty[UUID], Option(net)).pure[ConnectionIO]
          )
      }.map(rs => Approved(id, (id :: rs.flatMap(_._1)).distinct, rs.flatMap(_._2)))
  }

  /**
   * 承認されていれば、端末のトークンを差し替えて申し込みを消す（受け取れるのは 1 回だけ）.
   * newToken は承認されていたときだけ呼ぶ（トークンとそのハッシュ）.
   */
  def takeToken(codeHash: Array[Byte])(newToken: => (String, Array[Byte])): IO[TokenResult] = tx(
    sql"select device_id from device_auth where code_hash = $codeHash and expires_at > now() for update"
      .query[Option[UUID]].option.flatMap {
        case None => TokenResult.NotFound.pure[ConnectionIO]
        case Some(None) => TokenResult.Pending.pure[ConnectionIO]
        case Some(Some(id)) =>
          val (token, hash) = newToken
          sql"update device set token_hash = $hash where id = $id".update.run *>
            sql"delete from device_auth where code_hash = $codeHash".update.run.as(TokenResult.Approved(id, token))
      }
  )

  // ---------------------------------------------------------------- 端末

  /** 端末のトークンで分かる端末（持ち主が使えない状態なら None）. */
  def byToken(hash: Array[Byte]): IO[Option[DeviceRow]] = tx(
    (fr"select" ++ rowCols ++
      fr"from device d join app_user u on u.id = d.user_id where d.token_hash = $hash and" ++ ownerActive)
      .query[DeviceRow].option
  )

  private def rowC(id: UUID): ConnectionIO[Option[DeviceRow]] =
    (fr"select" ++ rowCols ++ fr"from device d join app_user u on u.id = d.user_id where d.id = $id and" ++ ownerActive)
      .query[DeviceRow].option

  /**
   * 端末と持ち主（持ち主が使えない状態なら None）. つないでいる接続は、変更の知らせと定期の確かめ（ControlRoutes・RelayRoutes）で
   * これを読み直し、None なら切る.
   */
  def row(id: UUID): IO[Option[DeviceRow]] = tx(rowC(id))

  /** 端末の持ち主（持ち主の状態は見ない. 無効にされた人の端末を、ネットワークの管理者が外せるように）. */
  def ownerOf(id: UUID): IO[Option[UUID]] = tx(sql"select user_id from device where id = $id".query[UUID].option)

  /** その人の端末と、同じネットワークにいる端末（利用者を無効にしたときに相手の一覧を配り直す相手）. */
  def affectedByUser(userId: UUID): IO[List[UUID]] =
    tx(sql"select id from device where user_id = $userId".query[UUID].to[List].flatMap(affectedC))

  /** 自分の端末（入っているネットワークと仮想 IP も）. */
  def list(userId: UUID): IO[List[DeviceDto]] = tx(
    (fr"select d.id, d.name, d.os, d.node_key," ++ DeviceSql.online("d") ++
      fr", d.last_seen, d.created_at from device d where d.user_id = $userId order by d.name, d.created_at")
      .query[(UUID, String, String, String, Boolean, Option[Instant], Instant)].to[List].flatMap { ds =>
        sql"""select nd.device_id, n.id, n.name, host(nd.address) from network_device nd join network n on n.id = nd.network_id
              where nd.device_id = any(${ds.map(_._1).toArray}) order by n.name"""
          .query[(UUID, UUID, String, String)].to[List].map { ns =>
            val byDev = ns.groupMap(_._1)(r => DeviceNetDto(r._2, r._3, r._4))
            ds.map(d =>
              DeviceDto(d._1, d._2, d._3, d._4, d._5, d._6.map(_.toString), d._7.toString, byDev.getOrElse(d._1, Nil))
            )
          }
      }
  )

  // ---------------------------------------------------------------- 承認の知らせ

  /** まだ既読にしていない、承認の知らせ（NoticeDays 日以内. 新しいものから）. */
  def notices(userId: UUID): IO[List[DeviceNoticeDto]] = tx(
    sql"""select id, device_id, device_name, os, client_ip, approved_at from device_notice
          where user_id = $userId and read_at is null and approved_at > now() - make_interval(days => ${DeviceStore.NoticeDays})
          order by approved_at desc limit ${DeviceStore.MaxNotices}"""
      .query[(UUID, Option[UUID], String, String, Option[String], Instant)].to[List]
      .map(_.map(r => DeviceNoticeDto(r._1, r._2, r._3, r._4, r._5, r._6.toString)))
  )

  /** 知らせを既読にする（本人のものだけ）. 見つからなければ false. */
  def readNotice(id: UUID, userId: UUID): IO[Boolean] = tx(
    sql"update device_notice set read_at = now() where id = $id and user_id = $userId and read_at is null"
      .update.run.map(_ > 0)
  )

  /** 名前を変える（持ち主だけ）. 相手の一覧を配り直す端末を返す. */
  def rename(id: UUID, userId: UUID, name: String): IO[Option[List[UUID]]] = tx(
    sql"update device set name = $name where id = $id and user_id = $userId".update.run.flatMap(n =>
      if n == 0 then none[List[UUID]].pure[ConnectionIO] else affectedC(id).map(Some(_))
    )
  )

  /** 消す（持ち主だけ. userId が None なら確かめない）. 相手の一覧を配り直す端末（消した端末を含む）を返す. */
  def delete(id: UUID, userId: Option[UUID]): IO[Option[List[UUID]]] = tx(
    affectedC(id).flatMap(ds =>
      (fr"delete from device where id = $id" ++ userId.fold(Fragment.empty)(u => fr"and user_id = $u")).update.run
        .map(n => Option.when(n > 0)(ds))
    )
  )

  /** 端末の鍵を替える. ほかの端末が使っていれば断る. */
  def rotateKey(id: UUID, key: String): IO[Either[ErrorCode, List[UUID]]] = tx(
    sql"select exists(select 1 from device where node_key = $key and id <> $id)".query[Boolean].unique.flatMap {
      case true => ErrorCode.DeviceKeyTaken.asLeft[List[UUID]].pure[ConnectionIO]
      case false => sql"update device set node_key = $key where id = $id".update.run *> affectedC(id).map(_.asRight)
    }
  ).recover(DeviceStore.keyTaken[List[UUID]])

  /** エンドポイントを記録する. 変わったら、相手の一覧を配り直す端末を返す（変わらなければ空）. */
  def setEndpoints(id: UUID, eps: List[String]): IO[List[UUID]] = tx(
    sql"""update device set endpoints = ${eps.toArray}::text[]
          where id = $id and endpoints is distinct from ${eps.toArray}::text[]""".update.run.flatMap(affectedIf(_, id))
  )

  /**
   * コントロールの接続 conn がつながった（hello を受けた）. この接続を「いまの接続」として記録し、オンラインにする.
   * オフラインから変わったら、相手の一覧を配り直す端末を返す.
   */
  def connected(id: UUID, conn: UUID): IO[List[UUID]] = tx(
    becameOnline(id)(sql"update device set online = true, control_conn = $conn, last_seen = now() where id = $id")
  )

  /**
   * コントロールの接続 conn が切れた. いまの接続がこれのときだけオフラインにする
   * （端末がほかのノードにつなぎ直した後に、古い接続が切れても、オフラインにしない）.
   */
  def disconnected(id: UUID, conn: UUID): IO[List[UUID]] = tx(
    sql"""update device set online = false, control_conn = null, last_seen = now()
          where id = $id and control_conn = $conn""".update.run.flatMap(affectedIf(_, id))
  )

  /**
   * つないでいる間の印（ping のたび. 20 秒に 1 回まで）. 書くのは、生きている判定（90 秒）に余裕をもって 30 秒より古いときか、
   * いまの接続がこれでない・オフラインになっていたときだけ. オフラインから戻ったら、相手の一覧を配り直す端末を返す.
   */
  def touch(id: UUID, conn: UUID): IO[List[UUID]] = tx(
    becameOnline(id)(
      sql"""update device set online = true, control_conn = $conn, last_seen = now()
          where id = $id and (control_conn is distinct from $conn or not online or last_seen < now() - interval '30 seconds')"""
    )
  )

  /** update を走らせ、その前にオフラインだったら、相手の一覧を配り直す端末を返す. */
  private def becameOnline(id: UUID)(update: Fragment): ConnectionIO[List[UUID]] =
    (fr"select" ++ DeviceSql.online("d") ++ fr"from device d where id = $id").query[Boolean].option.flatMap(before =>
      update.update.run *> (if before.contains(true) then List.empty[UUID].pure[ConnectionIO] else affectedC(id))
    )

  /** n 行を変えていれば、相手の一覧を配り直す端末を返す（変えていなければ空）. */
  private def affectedIf(n: Int, id: UUID): ConnectionIO[List[UUID]] =
    if n == 0 then List.empty[UUID].pure[ConnectionIO] else affectedC(id)

  /** last_seen が古いのに online のままの端末（ノードが落ちたときなど）をオフラインにし、相手の一覧を配り直す端末を返す. */
  def sweepOffline: IO[List[UUID]] = tx(
    (sql"update device d set online = false, control_conn = null where online and not" ++ DeviceSql.online("d") ++
      fr"returning id").query[UUID].to[List].flatMap(ids => affectedC(ids))
  )

  /** その端末と、同じネットワークにいる端末（相手の一覧を配り直す相手）. */
  def affectedC(id: UUID): ConnectionIO[List[UUID]] = affectedC(List(id))

  /** その端末たちと、同じネットワークにいる端末. */
  def affectedC(ids: List[UUID]): ConnectionIO[List[UUID]] =
    if ids.isEmpty then List.empty[UUID].pure[ConnectionIO]
    else
      sql"""select distinct nd2.device_id from network_device nd1 join network_device nd2 on nd2.network_id = nd1.network_id
            where nd1.device_id = any(${ids.toArray})""".query[UUID].to[List].map(xs => (ids ++ xs).distinct)

  /** 中継で送ってよい相手（同じネットワークにいる端末の鍵）. */
  def peerKeys(id: UUID): IO[Set[String]] = tx(
    (fr"""select distinct d.node_key from network_device nd1
          join network_device nd2 on nd2.network_id = nd1.network_id and nd2.device_id <> nd1.device_id
          join device d on d.id = nd2.device_id join app_user u on u.id = d.user_id
          where nd1.device_id = $id and""" ++ ownerActive).query[String].to[Set]
  )

  // ---------------------------------------------------------------- PeerMap

  /**
   * その端末と相手の一覧（入っているネットワークと、それぞれの相手）を 1 つのトランザクションで読む.
   * 持ち主が使えない状態なら None.
   */
  def peerMapOf(id: UUID): IO[Option[(DeviceRow, List[NetRow])]] =
    tx(rowC(id).flatMap(_.traverse(r => peerMapC(id).map(r -> _))))

  private def peerMapC(id: UUID): ConnectionIO[List[NetRow]] =
    sql"""select n.id, n.name, n.cidr::text, host(nd.address) from network_device nd join network n on n.id = nd.network_id
          where nd.device_id = $id order by n.name, n.id"""
      .query[(UUID, String, String, String)].to[List].flatMap { nets =>
        (fr"select nd.network_id, d.id, d.name, u.name, d.os, d.node_key, host(nd.address), d.endpoints," ++
          DeviceSql.online("d") ++ fr""", d.last_seen
          from network_device nd join device d on d.id = nd.device_id join app_user u on u.id = d.user_id
          where nd.network_id = any(${nets.map(_._1).toArray}) and nd.device_id <> $id and""" ++ ownerActive ++
          fr"order by nd.address")
          .query[(UUID, PeerRow)].to[List].map { ps =>
            val by = ps.groupMap(_._1)(_._2)
            nets.map(n => NetRow(n._1, n._2, n._3, n._4, by.getOrElse(n._1, Nil)))
          }
      }
}
