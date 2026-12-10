package stiti.api

import cats.effect.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import stiti.core.ErrorCode
import stiti.db.*

import java.util.UUID

/**
 * サーバー全体の管理（ApiConfig.admins の人だけ. 画面の Cookie のセッションからだけ受け付ける）.
 * 利用をやめた人（IdP で外した人など）を無効にすると、セッション・API トークンが使えなくなり、
 * その人の端末はコントロール・中継から切られ、同じネットワークの相手の Netmap からも消える.
 */
final class AdminRoutes(users: UserStore,
                        devices: DeviceStore,
                        bus: NetmapBus,
                        val sessions: SessionAuth,
                        cfg: ApiConfig)
  extends RouteSupport {

  val routes: HttpRoutes[IO] = HttpRoutes.of[IO] {
    case req @ GET -> Root / "api" / "admin" / "users" => getUsers(req)
    case req @ POST -> Root / "api" / "admin" / "users" / UuidVar(id) / "disable" => postDisable(req, id)
    case req @ POST -> Root / "api" / "admin" / "users" / UuidVar(id) / "enable" => postEnable(req, id)
  }

  private def getUsers(req: Request[IO]): IO[Response[IO]] =
    admin(req)(_ => users.listForAdmin.flatMap(Ok(_)))

  private def postDisable(req: Request[IO], id: UUID): IO[Response[IO]] =
    admin(req)(u => if u.id == id then err(ErrorCode.CannotDisableSelf) else setDisabled(id, disabled = true))

  private def postEnable(req: Request[IO], id: UUID): IO[Response[IO]] =
    admin(req)(_ => setDisabled(id, disabled = false))

  /** 無効にする・戻す. どちらも、その人の端末と同じネットワークの端末に Netmap を配り直す（無効なら接続も切れる）. */
  private def setDisabled(id: UUID, disabled: Boolean): IO[Response[IO]] =
    users.setDisabled(id, disabled).ifM(
      devices.affectedByUser(id).flatMap(bus.publish) *> NoContent(),
      err(ErrorCode.UserNotFound)
    )

  private def admin(req: Request[IO])(f: User => IO[Response[IO]]): IO[Response[IO]] =
    interactive(req)(u => if cfg.admins(u.sub) then f(u) else err(ErrorCode.AdminOnly))
}
