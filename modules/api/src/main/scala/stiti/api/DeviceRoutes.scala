package stiti.api

import cats.effect.*
import cats.syntax.all.*
import io.circe.Json
import io.circe.syntax.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import sbirds.auth.Crypto
import sbirds.http.RateLimit
import stiti.auth.DeviceTokens
import stiti.core.{DeviceCode, DeviceKey, ErrorCode}
import stiti.db.*
import stiti.shared.*

import java.security.SecureRandom
import java.time.Instant
import java.util.UUID

/**
 * 端末: 登録（申し込み・承認・トークンの受け取り）, 端末のトークンで呼ぶ API, 自分の端末の一覧・名前・削除,
 * 承認したことの知らせ（一覧・既読）.
 * 登録の流れは docs/design.md の「端末の登録」.
 */
final class DeviceRoutes(devices: DeviceStore,
                         networks: NetworkStore,
                         deviceAuth: DeviceAuth,
                         bus: PeerMapBus,
                         val sessions: SessionAuth,
                         cfg: ApiConfig)
  extends RouteSupport {

  val routes: HttpRoutes[IO] = HttpRoutes.of[IO] {
    case req @ POST -> Root / "api" / "device" / "start" => postStart(req)
    case req @ POST -> Root / "api" / "device" / "token" => postToken(req)
    case req @ POST -> Root / "api" / "device" / "auth" => postAuth(req)
    case req @ POST -> Root / "api" / "device" / "approve" => postApprove(req)
    case req @ POST -> Root / "api" / "device" / "rotate-key" => postRotateKey(req)
    case req @ POST -> Root / "api" / "device" / "logout" => postLogout(req)
    case req @ GET -> Root / "api" / "devices" => getDevices(req)
    case req @ PATCH -> Root / "api" / "devices" / UuidVar(id) => patchDevice(req, id)
    case req @ DELETE -> Root / "api" / "devices" / UuidVar(id) => deleteDevice(req, id)
    case req @ GET -> Root / "api" / "device-notices" => getNotices(req)
    case req @ POST -> Root / "api" / "device-notices" / UuidVar(id) / "read" => postNoticeRead(req, id)
  }

  private val rnd = new SecureRandom()

  /** 申し込みの有効期間（秒）と、端末が確かめに来る間隔（秒）. */
  private val ExpiresIn = 600
  private val Interval = 2

  /** 1 つの IP（IPv6 は /64）から、承認を待っていてよい申し込みの数（超えたら古いものから消す）. */
  private val MaxPendingPerIp = 10

  /** 承認で一度に入れるネットワークの数の上限（1 つずつ行をロックして調べるので、大量に送らせない）. */
  private val MaxApproveNetworks = 100

  private def postStart(req: Request[IO]): IO[Response[IO]] =
    body[DeviceStartReq](req) { r =>
      val os = r.os.filter(ch => ch.isLetterOrDigit || ch == '-' || ch == '_').take(20)
      (
        DeviceName.check(r.name).left.map(_ => ErrorCode.DeviceNameInvalid),
        DeviceKey.normalize(r.deviceKey).left.map(_ => ErrorCode.DeviceAuthInvalid)
      ).tupled match {
        case Left(e) => err(e)
        case Right((name, key)) =>
          val deviceCode = Crypto.randomToken(32)
          val ip = clientIp(req)
          val expires = Instant.now().plusSeconds(ExpiresIn)
          // userCode が既存のものと重なったら作り直す（32^8 なので、まず重ならない）
          def attempt(n: Int): IO[String] = {
            val userCode = DeviceCode.userCode(rnd)
            devices.startAuth(
              Crypto.sha256(deviceCode),
              userCode,
              name,
              os,
              key,
              ip,
              ip.map(RateLimit.keyOf),
              expires,
              MaxPendingPerIp
            ).as(userCode)
              .recoverWith { case e: java.sql.SQLException if e.getSQLState == "23505" && n < 5 => attempt(n + 1) }
          }
          attempt(1).flatMap(userCode =>
            Ok(Json.obj(
              "deviceCode" -> deviceCode.asJson,
              "userCode" -> userCode.asJson,
              // 確認用のコードは URL に入れない（申し込みの URL を他人に踏ませて、コードを見比べずに承認させる手口を防ぐ）.
              // 承認する人は、端末に出ているコードを自分で打つ
              "verifyUrl" -> s"${cfg.publicUrl}/device".asJson,
              "interval" -> Interval.asJson,
              "expiresIn" -> ExpiresIn.asJson
            ))
          )
      }
    }

  private def postToken(req: Request[IO]): IO[Response[IO]] =
    body[DeviceTokenReq](req) { r =>
      val code = r.deviceCode
      if code.isEmpty || code.length > 100 then err(ErrorCode.DeviceAuthInvalid)
      else {
        // トークンは承認されていたときだけ作る
        devices.takeToken(Crypto.sha256(code)) {
          val (token, _) = DeviceTokens.generate()
          (token, Crypto.sha256(token))
        }.flatMap {
          case TokenResult.Pending => Ok(Json.obj("status" -> "pending".asJson))
          case TokenResult.NotFound => err(ErrorCode.DeviceAuthNotFound)
          case TokenResult.Approved(id, token) =>
            Ok(Json.obj(
              "status" -> "approved".asJson,
              "deviceId" -> id.asJson,
              "token" -> token.asJson,
              "server" -> Json.obj("name" -> cfg.serverName.asJson, "url" -> cfg.publicUrl.asJson)
            ))
        }
      }
    }

  /** 確認用のコードで、承認を待っている申し込みを見る（コードは URL に載せず、本文で受け取る）. */
  private def postAuth(req: Request[IO]): IO[Response[IO]] =
    interactive(req)(_ =>
      body[UserCodeReq](req)(r =>
        DeviceCode.normalize(r.userCode) match {
          case None => err(ErrorCode.DeviceAuthNotFound)
          case Some(c) =>
            devices.pendingAuth(c).flatMap {
              case None => err(ErrorCode.DeviceAuthNotFound)
              // 申し込んだ人と承認する人が同じネットワーク（IP. IPv6 は /64）か. 違えば画面で強く注意する
              case Some((a, key)) =>
                Ok(a.copy(sameNetwork = key.isDefined && key == clientIp(req).map(RateLimit.keyOf)))
            }
        }
      )
    )

  private def postApprove(req: Request[IO]): IO[Response[IO]] =
    interactive(req)(u =>
      body[ApproveReq](req) { r =>
        (DeviceCode.normalize(r.userCode), r.name.map(DeviceName.check).sequence) match {
          case _ if r.networks.distinct.sizeIs > MaxApproveNetworks => err(ErrorCode.InvalidInput)
          case (None, _) => err(ErrorCode.DeviceAuthNotFound)
          case (_, Left(_)) => err(ErrorCode.DeviceNameInvalid)
          case (Some(c), Right(name)) =>
            devices.approve(c, u.id, name, r.networks, networks.joinC).flatMap {
              case Left(e) => err(e)
              case Right(a) =>
                bus.publish(a.affected) *>
                  Ok(Json.obj("deviceId" -> a.deviceId.asJson, "joinFailed" -> a.joinFailed.asJson))
            }
        }
      }
    )

  private def postRotateKey(req: Request[IO]): IO[Response[IO]] =
    device(req)(d =>
      body[DeviceKeyReq](req) { r =>
        DeviceKey.normalize(r.deviceKey) match {
          case Left(e) => err(ErrorCode.DeviceAuthInvalid, e)
          case Right(k) => published(bus)(devices.rotateKey(d.id, k))
        }
      }
    )

  private def postLogout(req: Request[IO]): IO[Response[IO]] =
    device(req)(d => devices.delete(d.id, None).flatMap(ids => bus.publish(ids.getOrElse(Nil)) *> NoContent()))

  private def getDevices(req: Request[IO]): IO[Response[IO]] =
    authed(req)(u => devices.list(u.id).flatMap(Ok(_)))

  private def patchDevice(req: Request[IO], id: UUID): IO[Response[IO]] =
    authed(req)(u =>
      body[RenameReq](req)(r =>
        DeviceName.check(r.name) match {
          case Left(_) => err(ErrorCode.DeviceNameInvalid)
          case Right(n) =>
            devices.rename(id, u.id, n).flatMap(_.fold(err(ErrorCode.DeviceNotFound))(ids =>
              bus.publish(ids) *> NoContent()
            ))
        }
      )
    )

  private def deleteDevice(req: Request[IO], id: UUID): IO[Response[IO]] =
    authed(req)(u =>
      devices.delete(id, Some(u.id)).flatMap(_.fold(err(ErrorCode.DeviceNotFound))(ids =>
        bus.publish(ids) *> NoContent()
      ))
    )

  private def getNotices(req: Request[IO]): IO[Response[IO]] =
    authed(req)(u => devices.notices(u.id).flatMap(Ok(_)))

  private def postNoticeRead(req: Request[IO], id: UUID): IO[Response[IO]] =
    authed(req)(u =>
      devices.readNotice(id, u.id).flatMap(if _ then NoContent() else err(ErrorCode.DeviceNoticeNotFound))
    )

  private def clientIp(req: Request[IO]): Option[String] = RateLimit.clientIp(req, cfg.rateLimit.trustedProxies)

  /** 端末のトークンで呼ばれたもの. */
  private def device(req: Request[IO])(f: DeviceRow => IO[Response[IO]]): IO[Response[IO]] =
    deviceAuth.fromRequest(req).flatMap(_.fold(err(ErrorCode.DeviceTokenInvalid))(f))
}
