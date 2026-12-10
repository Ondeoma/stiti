package stiti.api

import cats.effect.*
import cats.syntax.all.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import sbirds.auth.IdpDirectory
import stiti.core.{Cidr, ErrorCode, Ip4}
import stiti.db.*
import stiti.shared.*

import java.util.UUID

/** ネットワーク・メンバー・ネットワークの中の端末（仮想 IP）. 変更したら、関係する端末に Netmap を配り直す. */
final class NetworkRoutes(networks: NetworkStore,
                          devices: DeviceStore,
                          users: UserStore,
                          bus: NetmapBus,
                          idp: IdpDirectory,
                          val sessions: SessionAuth)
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

  private def postMember(req: Request[IO], id: UUID): IO[Response[IO]] =
    owner(req, id)(_ =>
      body[MemberReq](req)(r =>
        if !NetRole.all.contains(r.role) then err(ErrorCode.RoleInvalid)
        else
          resolveMember(r.user).flatMap {
            case None => err(ErrorCode.MemberUserNotFound)
            case Some(target) =>
              networks.role(id, target.id).flatMap {
                // すでにメンバーなら役割を変える（最後の管理者を外さないよう setRole で確かめる）
                case Some(_) => networks.setRole(id, target.id, r.role).flatMap(_.fold(err(_), _ => NoContent()))
                case None => networks.addMember(id, target.id, r.role) *> NoContent()
              }
          }
      )
    )

  /**
   * 加える人を決める. stiti にいなければ、メールアドレスで sruru を探し、まだログインしたことのない人を先に登録してから探し直す.
   * sruru は部分一致で探すので、メールアドレスがそのまま一致する人だけを登録する（別人を登録しない）.
   */
  private def resolveMember(who: String): IO[Option[User]] =
    users.resolve(who).flatMap {
      case None if who.contains("@") =>
        val email = who.trim
        idp.preload(email)(u => IO.whenA(u.email.exists(_.equalsIgnoreCase(email)))(users.preRegister(u))) *>
          users.resolve(email)
      case found => IO.pure(found)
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
