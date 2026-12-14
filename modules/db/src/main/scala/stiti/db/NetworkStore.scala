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

object NetworkStore {

  /** 1 人が作れるネットワークの数. */
  val MaxNetworksPerUser = 50
}

/** ネットワーク・メンバー・ネットワークの中の端末（仮想 IP）. 変更の結果に、相手の一覧を配り直す端末の ID を返すものがある. */
final class NetworkStore(xa: Transactor[IO]) extends TxStore(xa) {

  // ---------------------------------------------------------------- ネットワーク

  /** ネットワークの行と数（メンバー・端末・つないでいる端末・自分の端末）. 端末の数は 1 回の集計でまとめて数える. */
  private def networkSel(userId: UUID): Fragment =
    fr"""select n.id, n.name, n.cidr::text, m.role, mc.n, dc.total, dc.online, dc.mine, n.created_at
         from network n join network_member m on m.network_id = n.id and m.user_id = $userId
         cross join lateral (select count(*)::int as n from network_member x where x.network_id = n.id) mc
         cross join lateral (select count(*)::int as total,
                                    (count(*) filter (where""" ++ DeviceSql.online("d") ++ fr"""))::int as online,
                                    (count(*) filter (where d.user_id = $userId))::int as mine
                             from network_device x join device d on d.id = x.device_id where x.network_id = n.id) dc"""

  private def toDto(r: NetworkTuple): NetworkDto =
    NetworkDto(r._1, r._2, r._3, r._4, r._5, r._6, r._7, r._8, r._9.toString)

  private type NetworkTuple = (UUID, String, String, String, Int, Int, Int, Int, Instant)

  /** 自分がメンバーのネットワーク. */
  def list(userId: UUID): IO[List[NetworkDto]] =
    tx((networkSel(userId) ++ fr"order by n.name, n.created_at").query[NetworkTuple].to[List].map(_.map(toDto)))

  def findC(id: UUID, userId: UUID): ConnectionIO[Option[NetworkDto]] =
    (networkSel(userId) ++ fr"where n.id = $id").query[NetworkTuple].option.map(_.map(toDto))

  def find(id: UUID, userId: UUID): IO[Option[NetworkDto]] = tx(findC(id, userId))

  /**
   * 作成者を管理者にして作る. 1 人が作れるのは MaxNetworksPerUser 個まで.
   * cidr がなければ、作る人が入っているネットワークと重ならない 100.80.<n>.0/24 を選ぶ
   * （ほかの人のネットワークとは重なってもよい. 同じ端末で同時に使うものどうしが重ならなければ足りる）.
   */
  def create(userId: UUID, name: String, cidr: Option[Cidr]): IO[Either[ErrorCode, NetworkDto]] = tx(
    // 同じ人の作成を 1 つずつにして、数の上限と CIDR の選び方を取り合わない
    sql"select pg_advisory_xact_lock(hashtext('stiti.network.create'), hashtext(${userId.toString}))".query[Unit].unique *>
      sql"select count(*)::int from network where created_by = $userId".query[Int].unique.flatMap { n =>
        if n >= NetworkStore.MaxNetworksPerUser then ErrorCode.NetworkLimitReached.asLeft[Cidr].pure[ConnectionIO]
        else
          cidr.fold(
            sql"""select n.cidr::text from network n join network_member m on m.network_id = n.id
                  where m.user_id = $userId""".query[String].to[List].map(cs =>
              Cidr.nextDefault(cs.flatMap(c => Cidr.parse(c).toOption)).toRight(ErrorCode.NoFreeCidr)
            )
          )(c => c.asRight[ErrorCode].pure[ConnectionIO])
      }.flatMap {
        case Left(e) => e.asLeft[NetworkDto].pure[ConnectionIO]
        case Right(c) =>
          val id = UUID.randomUUID()
          sql"insert into network (id, name, cidr, created_by) values ($id, $name, ${c.toString}::cidr, $userId)".update.run *>
            sql"insert into network_member (network_id, user_id, role) values ($id, $userId, 'owner')".update.run *>
            findC(id, userId).map(_.toRight(ErrorCode.NetworkNotFound))
      }
  )

  /**
   * 名前と CIDR を変える. CIDR は端末がいる間は変えない. 変えたら、入っている端末を返す.
   * 端末の参加（joinC）と同じ行をロックしてから端末の有無を見る（同時に参加されて、範囲の外の仮想 IP が残らないように）.
   */
  def update(id: UUID, name: String, cidr: Option[Cidr]): IO[Either[ErrorCode, List[UUID]]] = tx(
    sql"select cidr::text from network where id = $id for update".query[String].option.flatMap {
      case None => ErrorCode.NetworkNotFound.asLeft[List[UUID]].pure[ConnectionIO]
      case Some(cur) =>
        devicesC(id).flatMap { ds =>
          if cidr.exists(_.toString != cur) && ds.nonEmpty then
            ErrorCode.CidrLocked.asLeft[List[UUID]].pure[ConnectionIO]
          else
            sql"update network set name = $name, cidr = ${cidr.fold(cur)(_.toString)}::cidr where id = $id".update.run
              .as(ds.asRight[ErrorCode])
        }
    }
  )

  /** 消す. 入っていた端末を返す. */
  def delete(id: UUID): IO[List[UUID]] =
    tx(devicesC(id).flatTap(_ => sql"delete from network where id = $id".update.run))

  def role(id: UUID, userId: UUID): IO[Option[String]] =
    tx(sql"select role from network_member where network_id = $id and user_id = $userId".query[String].option)

  private def devicesC(id: UUID): ConnectionIO[List[UUID]] =
    sql"select device_id from network_device where network_id = $id".query[UUID].to[List]

  // ---------------------------------------------------------------- メンバー

  def members(id: UUID): IO[List[MemberDto]] = tx(
    (fr"select" ++ UserCols.brief("u") ++
      fr", m.role, m.added_at from network_member m join app_user u on u.id = m.user_id" ++
      fr"where m.network_id = $id order by m.role desc, u.name")
      .query[(UUID, String, Option[String], Option[String], String, Instant)].to[List]
      .map(_.map(r => MemberDto(UserBrief(r._1, r._2, r._3, r._4), r._5, r._6.toString)))
  )

  /**
   * 加える. すでにメンバーなら役割を変える（最後の管理者は member にできない）.
   * 新しく加えたときは、同じトランザクションで加えられた人への知らせ（member_notice）を残す. byName は加えた人の名前.
   */
  def addMember(id: UUID, userId: UUID, role: String, byName: String): IO[Either[ErrorCode, Unit]] = tx(
    lockMembers(id) *> roleC(id, userId).flatMap {
      case Some(cur) => setRoleC(id, userId, cur, role)
      case None =>
        sql"insert into network_member (network_id, user_id, role) values ($id, $userId, $role)".update.run *>
          sql"""insert into member_notice (id, user_id, network_id, network_name, added_by, role)
                select ${UUID.randomUUID()}, $userId, id, name, $byName, $role from network where id = $id""".update.run
            .as(().asRight[ErrorCode])
    }
  )

  /** 役割を変える. 最後の管理者は member にできない. */
  def setRole(id: UUID, userId: UUID, role: String): IO[Either[ErrorCode, Unit]] = tx(
    lockMembers(id) *> roleC(id, userId).flatMap {
      case None => ErrorCode.MemberNotFound.asLeft[Unit].pure[ConnectionIO]
      case Some(cur) => setRoleC(id, userId, cur, role)
    }
  )

  private def roleC(id: UUID, userId: UUID): ConnectionIO[Option[String]] =
    sql"select role from network_member where network_id = $id and user_id = $userId".query[String].option

  /** 役割を cur から role に変える（lockMembers の中で呼ぶ）. 最後の管理者は外せない. */
  private def setRoleC(id: UUID, userId: UUID, cur: String, role: String): ConnectionIO[Either[ErrorCode, Unit]] = {
    val update = sql"update network_member set role = $role where network_id = $id and user_id = $userId"
      .update.run.as(().asRight[ErrorCode])
    if cur == NetRole.Owner && role != NetRole.Owner then
      ownersC(id).flatMap(n => if n <= 1 then ErrorCode.LastOwner.asLeft[Unit].pure[ConnectionIO] else update)
    else update
  }

  // ---------------------------------------------------------------- メンバーに加えられた知らせ

  /** まだ既読にしていない、メンバーに加えられた知らせ（端末の承認の知らせと同じく NoticeDays 日以内. 新しいものから）. */
  def notices(userId: UUID): IO[List[MemberNoticeDto]] = tx(
    sql"""select id, network_id, network_name, added_by, role, added_at from member_notice
          where user_id = $userId and read_at is null and added_at > now() - make_interval(days => ${DeviceStore.NoticeDays})
          order by added_at desc limit ${DeviceStore.MaxNotices}"""
      .query[(UUID, Option[UUID], String, String, String, Instant)].to[List]
      .map(_.map(r => MemberNoticeDto(r._1, r._2, r._3, r._4, r._5, r._6.toString)))
  )

  /** 知らせを既読にする（本人のものだけ）. 見つからなければ false. */
  def readNotice(id: UUID, userId: UUID): IO[Boolean] = tx(
    sql"update member_notice set read_at = now() where id = $id and user_id = $userId and read_at is null"
      .update.run.map(_ > 0)
  )

  /** メンバーを外す. その人の端末もネットワークから抜ける. 相手の一覧を配り直す端末（外した人の端末と、残る端末）を返す. */
  def removeMember(id: UUID, userId: UUID): IO[Either[ErrorCode, List[UUID]]] = tx(
    lockMembers(id) *>
      sql"select role from network_member where network_id = $id and user_id = $userId".query[String]
        .option.flatMap {
          case None => ErrorCode.MemberNotFound.asLeft[List[UUID]].pure[ConnectionIO]
          case Some(r) =>
            ownersC(id).flatMap { n =>
              if r == NetRole.Owner && n <= 1 then ErrorCode.LastOwner.asLeft[List[UUID]].pure[ConnectionIO]
              else
                devicesC(id).flatMap(ds =>
                  sql"""delete from network_device where network_id = $id
                      and device_id in (select id from device where user_id = $userId)""".update.run *>
                    sql"delete from network_member where network_id = $id and user_id = $userId".update.run
                      .as(ds.asRight[ErrorCode])
                )
            }
        }
  )

  private def lockMembers(id: UUID): ConnectionIO[Unit] =
    sql"select id from network where id = $id for update".query[UUID].option.void

  private def ownersC(id: UUID): ConnectionIO[Int] =
    sql"select count(*)::int from network_member where network_id = $id and role = 'owner'".query[Int].unique

  // ---------------------------------------------------------------- ネットワークの中の端末

  def devices(id: UUID): IO[List[NetDeviceDto]] = tx(
    (fr"select d.id, d.name, d.os," ++ UserCols.brief("u") ++ fr", host(nd.address)," ++ DeviceSql.online("d") ++
      fr", d.last_seen from network_device nd join device d on d.id = nd.device_id join app_user u on u.id = d.user_id" ++
      fr"where nd.network_id = $id order by nd.address")
      .query[(
        UUID,
        String,
        String,
        UUID,
        String,
        Option[String],
        Option[String],
        String,
        Boolean,
        Option[Instant]
      )]
      .to[List].map(_.map(r =>
        NetDeviceDto(r._1, r._2, r._3, UserBrief(r._4, r._5, r._6, r._7), r._8, r._9, r._10.map(_.toString))
      ))
  )

  /**
   * 端末をネットワークに入れ、空いている最小の仮想 IP を割り当てる（入っていれば今の IP のまま）.
   * 端末の持ち主がメンバーでなければ入れない. 相手の一覧を配り直す端末を返す.
   */
  def joinC(id: UUID, deviceId: UUID): ConnectionIO[Either[ErrorCode, List[UUID]]] =
    (for {
      c <- lockedCidr(id)
      member <- EitherT.liftF(
        sql"""select exists(select 1 from network_member m join device d on d.user_id = m.user_id
              where m.network_id = $id and d.id = $deviceId)""".query[Boolean].unique
      )
      _ <- EitherT.cond[ConnectionIO](member, (), ErrorCode.NotNetworkMember)
      joined <- EitherT.liftF(
        sql"select exists(select 1 from network_device where network_id = $id and device_id = $deviceId)"
          .query[Boolean].unique
      )
      _ <- if joined then EitherT.rightT[ConnectionIO, ErrorCode](()) else assign(id, deviceId, c)
      ds <- EitherT.liftF(devicesC(id))
    } yield ds).value

  /** ネットワークの CIDR（行をロックする. 参加・CIDR の変更・仮想 IP の変更を 1 つずつにする）. */
  private def lockedCidr(id: UUID): EitherT[ConnectionIO, ErrorCode, String] =
    EitherT.fromOptionF(
      sql"select cidr::text from network where id = $id for update".query[String].option,
      ErrorCode.NetworkNotFound
    )

  /** 空いている最小の仮想 IP を割り当てる. */
  private def assign(id: UUID, deviceId: UUID, cidr: String): EitherT[ConnectionIO, ErrorCode, Unit] =
    for {
      used <- EitherT.liftF(sql"select host(address) from network_device where network_id = $id".query[String].to[List])
      ip <- EitherT.fromOption[ConnectionIO](
        Cidr.parse(cidr).toOption.flatMap(_.firstFree(used.flatMap(Ip4.parse).toSet)),
        ErrorCode.NetworkFull
      )
      _ <- EitherT.liftF(
        sql"insert into network_device (network_id, device_id, address) values ($id, $deviceId, ${ip.toString}::inet)"
          .update.run
      )
    } yield ()

  def join(id: UUID, deviceId: UUID): IO[Either[ErrorCode, List[UUID]]] = tx(joinC(id, deviceId))

  /** 端末をネットワークから外す（仮想 IP は空く）. 相手の一覧を配り直す端末（外した端末を含む）を返す. */
  def leave(id: UUID, deviceId: UUID): IO[Either[ErrorCode, List[UUID]]] = tx(
    devicesC(id).flatMap(ds =>
      sql"delete from network_device where network_id = $id and device_id = $deviceId".update.run.map(n =>
        if n == 0 then ErrorCode.DeviceNotInNetwork.asLeft[List[UUID]] else ds.asRight[ErrorCode]
      )
    )
  )

  /** 仮想 IP を手で変える（範囲内で、割り当てられ、空いているもの）. */
  def setAddress(id: UUID, deviceId: UUID, ip: Ip4): IO[Either[ErrorCode, List[UUID]]] = tx(
    (for {
      c <- lockedCidr(id)
      _ <- EitherT.cond[ConnectionIO](Cidr.parse(c).toOption.exists(_.assignable(ip)), (), ErrorCode.AddressInvalid)
      other <- EitherT.liftF(
        sql"select device_id from network_device where network_id = $id and address = ${ip.toString}::inet"
          .query[UUID].option
      )
      _ <- EitherT.cond[ConnectionIO](other.forall(_ == deviceId), (), ErrorCode.AddressTaken)
      n <- EitherT.liftF(
        sql"update network_device set address = ${ip.toString}::inet where network_id = $id and device_id = $deviceId"
          .update.run
      )
      _ <- EitherT.cond[ConnectionIO](n > 0, (), ErrorCode.DeviceNotInNetwork)
      ds <- EitherT.liftF(devicesC(id))
    } yield ds).value
  )
}
