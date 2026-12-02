package stiti.api

import cats.effect.*
import cats.syntax.all.*
import io.circe.Json
import io.circe.syntax.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import sbirds.auth.Crypto
import stiti.auth.DeviceTokens
import stiti.core.{DeviceCode, ErrorCode, NodeKey}
import stiti.db.*
import stiti.shared.*

import java.security.SecureRandom
import java.time.Instant
import java.util.UUID

/**
 * 端末: 登録（申し込み・承認・トークンの受け取り）, 端末のトークンで呼ぶ API, 自分の端末の一覧・名前・削除.
 * 登録の流れは docs/design.md の「端末の登録」.
 */
final class DeviceRoutes(devices: DeviceStore,
                         networks: NetworkStore,
                         deviceAuth: DeviceAuth,
                         bus: NetmapBus,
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
  }

  private val rnd = new SecureRandom()

  /** 申し込みの有効期間（秒）と、端末が確かめに来る間隔（秒）. */
  private val ExpiresIn = 600
  private val Interval = 2

  /** 1 つの IP から、承認を待っていてよい申し込みの数. */
  private val MaxPendingPerIp = 10

  /** 承認で一度に入れるネットワークの数の上限（1 つずつ行をロックして調べるので、大量に送らせない）. */
  private val MaxApproveNetworks = 100

  private def postStart(req: Request[IO]): IO[Response[IO]] =
    body[Json](req) { j =>
      val c = j.hcursor
      val os = c.get[String]("os").getOrElse("").filter(ch => ch.isLetterOrDigit || ch == '-' || ch == '_').take(20)
      (
        DeviceName.check(c.get[String]("name").getOrElse("")).left.map(_ => ErrorCode.DeviceNameInvalid),
        NodeKey.normalize(c.get[String]("nodeKey").getOrElse("")).left.map(_ => ErrorCode.DeviceAuthInvalid)
      ).tupled match {
        case Left(e) => err(e)
        case Right((name, key)) =>
          val deviceCode = Crypto.randomToken(32)
          val ip = sbirds.http.RateLimit.clientIp(req, cfg.rateLimit.trustedProxies)
          val expires = Instant.now().plusSeconds(ExpiresIn)
          // userCode が既存のものと重なったら作り直す（32^8 なので、まず重ならない）
          def attempt(n: Int): IO[String] = {
            val userCode = DeviceCode.userCode(rnd)
            devices.startAuth(Crypto.sha256(deviceCode), userCode, name, os, key, ip, expires).as(userCode)
              .recoverWith { case e: java.sql.SQLException if e.getSQLState == "23505" && n < 5 => attempt(n + 1) }
          }
          ip.fold(IO.pure(0))(devices.pendingFrom).flatMap { pending =>
            if pending >= MaxPendingPerIp then err(ErrorCode.DeviceAuthTooMany)
            else
              attempt(1).flatMap(userCode =>
                Ok(Json.obj(
                  "deviceCode" -> deviceCode.asJson,
                  "userCode" -> userCode.asJson,
                  "verifyUrl" -> s"${cfg.publicUrl}/device?code=$userCode".asJson,
                  "interval" -> Interval.asJson,
                  "expiresIn" -> ExpiresIn.asJson
                ))
              )
          }
      }
    }

  private def postToken(req: Request[IO]): IO[Response[IO]] =
    body[Json](req) { j =>
      val code = j.hcursor.get[String]("deviceCode").getOrElse("")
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
      body[Json](req)(j =>
        j.hcursor.get[String]("userCode").toOption.flatMap(DeviceCode.normalize) match {
          case None => err(ErrorCode.DeviceAuthNotFound)
          case Some(c) => devices.pendingAuth(c).flatMap(_.fold(err(ErrorCode.DeviceAuthNotFound))(Ok(_)))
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
      body[Json](req) { j =>
        NodeKey.normalize(j.hcursor.get[String]("nodeKey").getOrElse("")) match {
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

  /** 端末のトークンで呼ばれたもの. */
  private def device(req: Request[IO])(f: DeviceRow => IO[Response[IO]]): IO[Response[IO]] =
    deviceAuth.fromRequest(req).flatMap(_.fold(err(ErrorCode.DeviceTokenInvalid))(f))
}
