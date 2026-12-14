package stiti.api

import cats.effect.*
import cats.syntax.all.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import sbirds.auth.IdpDirectory
import sbirds.http.RateCounter
import stiti.core.{Cidr, ErrorCode, Ip4}
import stiti.db.*
import stiti.shared.*

import java.util.UUID

/**
 * ネットワーク・メンバー・ネットワークの中の端末（仮想 IP）. 変更したら、関係する端末に相手の一覧を配り直す.
 * addLimit は、メンバーの追加を利用者ごとに数える枠（None なら数えない. IP ごとの枠は ApiRoutes で別に数える）.
 */
final class NetworkRoutes(networks: NetworkStore,
                          devices: DeviceStore,
                          users: UserStore,
                          bus: PeerMapBus,
                          idp: IdpDirectory,
                          val sessions: SessionAuth,
                          addLimit: Option[RateCounter] = None)
  extends RouteSupport {

  val routes: HttpRoutes[IO] = HttpRoutes.of[IO] {
    case req @ GET -> Root / "api" / "networks" => getNetworks(req)
    case req @ POST -> Root / "api" / "networks" => postNetwork(req)
    case req @ GET -> Root / "api" / "networks" / UuidVar(id) => getNetwork(req, id)
    case req @ PATCH -> Root / "api" / "networks" / UuidVar(id) => patchNetwork(req, id)
    case req @ DELETE -> Root / "api" / "networks" / UuidVar(id) => deleteNetwork(req, id)
    case req @ POST -> Root / "api" / "networks" / UuidVar(id) / "members" => postMember(req, id)
    case req @ PATCH -> Root / "api" / "networks" / UuidVar(id) / "members" / UuidVar(uid) => patchMember(req, id, uid)
    case req @ DELETE -> Root / "api" / "networks" / UuidVar(id) / "members" / UuidVar(uid) =>
      deleteMember(req, id, uid)
    case req @ POST -> Root / "api" / "networks" / UuidVar(id) / "devices" => postDevice(req, id)
    case req @ DELETE -> Root / "api" / "networks" / UuidVar(id) / "devices" / UuidVar(did) =>
      deleteDevice(req, id, did)
    case req @ PUT -> Root / "api" / "networks" / UuidVar(id) / "devices" / UuidVar(did) / "address" =>
      putAddress(req, id, did)
    case req @ GET -> Root / "api" / "member-notices" => getNotices(req)
    case req @ POST -> Root / "api" / "member-notices" / UuidVar(id) / "read" => postNoticeRead(req, id)
  }

  private def getNetworks(req: Request[IO]): IO[Response[IO]] =
    authed(req)(u => networks.list(u.id).flatMap(Ok(_)))

  private def postNetwork(req: Request[IO]): IO[Response[IO]] =
    authed(req)(u =>
      body[NetworkReq](req)(r =>
        valid(input(r)) { (name, cidr) =>
          networks.create(u.id, name, cidr).flatMap(_.fold(err(_), Created(_)))
        }
      )
    )

  private def getNetwork(req: Request[IO], id: UUID): IO[Response[IO]] =
    authed(req)(u =>
      networks.find(id, u.id).flatMap {
        case None => err(ErrorCode.NetworkNotFound)
        case Some(n) => (networks.members(id), networks.devices(id)).flatMapN((m, d) => Ok(NetworkDetailDto(n, m, d)))
      }
    )

  private def patchNetwork(req: Request[IO], id: UUID): IO[Response[IO]] =
    owner(req, id)(_ =>
      body[NetworkReq](req)(r =>
        valid(input(r)) { (name, cidr) =>
          published(bus)(networks.update(id, name, cidr))
        }
      )
    )

  private def deleteNetwork(req: Request[IO], id: UUID): IO[Response[IO]] =
    owner(req, id)(_ => networks.delete(id).flatMap(ids => bus.publish(ids) *> NoContent()))

  /**
   * メンバーを加える（すでにメンバーなら役割を変える）. 本人の同意は求めない（社内の使い方）. 加えられた人には画面で知らせる.
   * だれがいるかを探る手段にならないよう、加えられなかったとき（sruru にも stiti にもいない・無効にされている・メールアドレスが重なる）も
   * 加えたときと同じ 204 を返す. 管理者に見えるのは、実際に加えられた人（メンバーの一覧）だけ.
   * 1 回ごとに sruru へ問い合わせるので、利用者ごとに回数を数える（addLimit. 超えたら 429）.
   */
  private def postMember(req: Request[IO], id: UUID): IO[Response[IO]] =
    owner(req, id)(u =>
      limited(u)(
        body[MemberReq](req)(r =>
          if !NetRole.all.contains(r.role) then err(ErrorCode.RoleInvalid)
          else
            resolveMember(r.user).flatMap {
              case None => NoContent()
              case Some(target) =>
                networks.addMember(id, target.id, r.role, u.name).flatMap(_.fold(err(_), _ => NoContent()))
            }
        )
      )
    )

  /** メンバーの追加を、利用者ごとの枠で数える. 超えたら 429（Retry-After 付き）. */
  private def limited(u: User)(f: => IO[Response[IO]]): IO[Response[IO]] =
    addLimit.fold(f)(_.hit(u.id.toString).flatMap {
      case None => f
      case Some(wait) => err(ErrorCode.MemberAddTooMany).map(_.putHeaders("Retry-After" -> wait.toString))
    })

  /**
   * 加える人を決める. メールアドレスなら、sruru で探して、まだログインしたことのない人を先に登録してから stiti を探す.
   * stiti にすでにいても sruru に問い合わせる（応答にかかる時間で、sruru・stiti にいるかが分からないように）.
   * sruru は部分一致で探すので、メールアドレスがそのまま一致する人だけを登録する（別人を登録しない）.
   */
  private def resolveMember(who: String): IO[Option[User]] = {
    val t = who.trim
    IO.whenA(t.contains("@"))(
      idp.preload(t)(u => IO.whenA(u.email.exists(_.equalsIgnoreCase(t)))(users.preRegister(u)))
    ) *> users.resolve(t)
  }

  private def patchMember(req: Request[IO], id: UUID, uid: UUID): IO[Response[IO]] =
    owner(req, id)(_ =>
      body[RoleReq](req)(r =>
        if !NetRole.all.contains(r.role) then err(ErrorCode.RoleInvalid)
        else networks.setRole(id, uid, r.role).flatMap(_.fold(err(_), _ => NoContent()))
      )
    )

  /** 管理者は誰でも外せる. メンバーは自分だけ（ネットワークから抜ける）. */
  private def deleteMember(req: Request[IO], id: UUID, uid: UUID): IO[Response[IO]] =
    member(req, id)((u, role) =>
      if role != NetRole.Owner && u.id != uid then err(ErrorCode.NetworkOwnerOnly)
      else published(bus)(networks.removeMember(id, uid))
    )

  /** 自分の端末を入れる. */
  private def postDevice(req: Request[IO], id: UUID): IO[Response[IO]] =
    member(req, id)((u, _) =>
      body[JoinReq](req)(r =>
        devices.row(r.deviceId).flatMap {
          case Some(d) if d.userId == u.id =>
            published(bus)(networks.join(id, d.id))
          case _ => err(ErrorCode.DeviceNotFound)
        }
      )
    )

  /** 端末を外す. 管理者はどの端末も（持ち主が無効にされていても）、メンバーは自分の端末だけ. */
  private def deleteDevice(req: Request[IO], id: UUID, did: UUID): IO[Response[IO]] =
    member(req, id)((u, role) =>
      devices.ownerOf(did).flatMap {
        case Some(owner) if role == NetRole.Owner || owner == u.id =>
          published(bus)(networks.leave(id, did))
        case _ => err(ErrorCode.DeviceNotFound)
      }
    )

  private def putAddress(req: Request[IO], id: UUID, did: UUID): IO[Response[IO]] =
    owner(req, id)(_ =>
      body[AddressReq](req)(r =>
        Ip4.parse(r.address) match {
          case None => err(ErrorCode.AddressInvalid)
          case Some(ip) =>
            published(bus)(networks.setAddress(id, did, ip))
        }
      )
    )

  /** 自分がメンバーに加えられたことの知らせ（まだ既読にしていないもの）. */
  private def getNotices(req: Request[IO]): IO[Response[IO]] =
    authed(req)(u => networks.notices(u.id).flatMap(Ok(_)))

  private def postNoticeRead(req: Request[IO], id: UUID): IO[Response[IO]] =
    authed(req)(u =>
      networks.readNotice(id, u.id).flatMap(if _ then NoContent() else err(ErrorCode.MemberNoticeNotFound))
    )

  private def input(r: NetworkReq): Either[String, (String, Option[Cidr])] =
    for {
      name <- Check.name(r.name, "ネットワークの名前")
      cidr <- r.cidr.map(_.trim).filter(_.nonEmpty).traverse(Cidr.parse)
    } yield (name, cidr)

  /** メンバーなら、ユーザーと役割. メンバーでなければ見つからないことにする（ネットワークの有無を知らせない）. */
  private def member(req: Request[IO], id: UUID)(f: (User, String) => IO[Response[IO]]): IO[Response[IO]] =
    authed(req)(u => networks.role(id, u.id).flatMap(_.fold(err(ErrorCode.NetworkNotFound))(r => f(u, r))))

  private def owner(req: Request[IO], id: UUID)(f: User => IO[Response[IO]]): IO[Response[IO]] =
    member(req, id)((u, r) => if r == NetRole.Owner then f(u) else err(ErrorCode.NetworkOwnerOnly))
}
