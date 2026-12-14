package stiti.api

import cats.effect.*
import cats.syntax.all.*
import fs2.{Pipe, Stream}
import org.http4s.*
import org.http4s.dsl.Http4sDsl
import org.http4s.server.websocket.WebSocketBuilder
import org.http4s.websocket.WebSocketFrame
import sbirds.http.Errors
import sbirds.observe.Log
import stiti.core.{DeviceKey, Endpoint, ErrorCode}
import stiti.db.*

import java.util.UUID
import scala.concurrent.duration.*

/**
 * コントロールの WebSocket（/api/control）. 端末が常時つなぎ、hello・endpoints・ping を送り、相手の一覧を受け取る.
 * 同じ端末が 2 本目をつないだら、古いほうを切る.
 */
final class ControlRoutes private (devices: DeviceStore,
                                   auth: DeviceAuth,
                                   bus: PeerMapBus,
                                   cfg: ApiConfig,
                                   conns: Connections[UUID, String])
  extends Http4sDsl[IO] {

  def routes(wsb: WebSocketBuilder[IO]): HttpRoutes[IO] = HttpRoutes.of[IO] {
    case req @ GET -> Root / "api" / "control" => getControl(req, wsb)
  }

  /** つないでいる端末の数. */
  def connected: IO[Int] = conns.size

  private def getControl(req: Request[IO], wsb: WebSocketBuilder[IO]): IO[Response[IO]] =
    auth.fromRequest(req).flatMap {
      case None => Errors.respond(ErrorCode.DeviceTokenInvalid)
      case Some(dev) =>
        for {
          out <- Outbox.create[String](32)
          conn <- Ref.of[IO, Option[UUID]](None)
          reg <- Ref.of[IO, Option[UUID]](None)
          now <- IO.monotonic
          lastIn <- Ref.of[IO, FiniteDuration](now)
          lastTouch <- Ref.of[IO, FiniteDuration](now)
          lastCheck <- Ref.of[IO, FiniteDuration](now)
          pending <- Ref.of[IO, Option[List[String]]](None)
          epGap <- Ref.of[IO, (FiniteDuration, FiniteDuration)]((now - ControlRoutes.EndpointsQuiet, 1.second))
          ip = sbirds.http.RateLimit.clientIp(req, cfg.rateLimit.trustedProxies)
          s = Session(dev, ip, now, out, conn, reg, lastIn, lastTouch, lastCheck, pending, epGap)
          resp <- wsb.build(send(s), receive(s))
        } yield resp
    }

  /**
   * 1 本の接続の状態. ip はつないできた IP（知らせるエンドポイントの確かめに使う）. opened はつないだ時刻.
   * conn は hello を受けてから決まる（オンラインの判定に使う接続の印）. reg は Connections に登録した印（hello の後）.
   * lastCheck は端末・持ち主がまだ使える状態かを最後に確かめた時刻.
   * pending はまだ反映していないエンドポイント. epGap は（最後に反映した時刻, 次に反映してよいまでの間隔）.
   */
  private final case class Session(dev: DeviceRow,
                                   ip: Option[String],
                                   opened: FiniteDuration,
                                   out: Outbox[String],
                                   conn: Ref[IO, Option[UUID]],
                                   reg: Ref[IO, Option[UUID]],
                                   lastIn: Ref[IO, FiniteDuration],
                                   lastTouch: Ref[IO, FiniteDuration],
                                   lastCheck: Ref[IO, FiniteDuration],
                                   pending: Ref[IO, Option[List[String]]],
                                   epGap: Ref[IO, (FiniteDuration, FiniteDuration)]) {

    /** 送る. あふれたら遅い相手として切る. */
    def say(s: String): IO[Unit] = out.offer(s).flatMap(ok => IO.unlessA(ok)(out.close(None)))

    def close(e: ErrorCode, detail: Option[String] = None): IO[Unit] = out.close(Some(Wire.error(e, detail)))
  }

  private def sendPeerMap(s: Session): IO[Unit] =
    devices.peerMapOf(s.dev.id).flatMap {
      case None => s.close(ErrorCode.DeviceTokenInvalid)
      case Some((row, n)) => s.say(Wire.peerMap(row, n, cfg.relayUrl, cfg.stun))
    }

  /**
   * まとめておいたエンドポイントを反映する. 続けて変わる端末は、反映の間隔を 1 秒から 30 秒まで倍にしていく
   * （変わるたびに同じネットワークの全員へ配り直すので、1 台が絶えず変えてもサーバーを重くさせない）.
   * EndpointsQuiet の間変わらなければ、間隔を 1 秒に戻す.
   */
  private def flushEndpoints(s: Session, now: FiniteDuration): IO[Unit] =
    s.epGap.get.flatMap { (last, gap) =>
      IO.whenA(now - last >= gap)(s.pending.getAndSet(None).flatMap(_.traverse_(eps =>
        devices.setEndpoints(s.dev.id, eps).flatMap(ids =>
          IO.whenA(ids.nonEmpty)(
            s.epGap.set((
              now,
              if now - last < ControlRoutes.EndpointsQuiet then (gap * 2).min(ControlRoutes.EndpointsMaxGap)
              else 1.second
            )) *> bus.publish(ids)
          )
        )
      )))
    }

  /**
   * 端末・持ち主がまだ使える状態か（無効にされた・ログインの期限が切れた・端末が消された）を CheckEvery ごとに確かめ、
   * 使えなければ切る（変更の知らせを取りこぼしても、つなぎ続けさせない）.
   */
  private def recheck(s: Session, now: FiniteDuration): IO[Unit] =
    s.lastCheck.get.flatMap(last =>
      IO.whenA(now - last >= ControlRoutes.CheckEvery)(s.lastCheck.set(now) *> devices.row(s.dev.id).flatMap(r =>
        IO.whenA(r.isEmpty)(s.close(ErrorCode.DeviceTokenInvalid))
      ))
    )

  private def logged(what: String, s: Session)(io: IO[Unit]): IO[Unit] =
    io.handleErrorWith(e => Log.report(ErrorCode.Unexpected, s"$what (${s.dev.id}): ${e.getMessage}", e))

  private def send(s: Session): Stream[IO, WebSocketFrame] = {
    // 後片付け: 登録を外し、この接続が「いまの接続」ならオフラインにする
    val cleanup = logged("control cleanup", s)(
      s.reg.get.flatMap(_.traverse_(id => conns.unregister(s.dev.id, id))) *>
        s.conn.get.flatMap(_.traverse_(c => devices.disconnected(s.dev.id, c).flatMap(bus.publish)))
    )
    val updates = bus.changes(s.dev.id).evalMap(_ =>
      logged("peerMap", s)(s.conn.get.flatMap(c => IO.whenA(c.isDefined)(sendPeerMap(s))))
    )
    val tick = Stream.awakeEvery[IO](1.second).evalMap { _ =>
      val step = (IO.monotonic, s.lastIn.get, s.conn.get).flatMapN { (now, last, c) =>
        // 60 秒何も届かなければ切る（端末は 25 秒ごとに ping を送る）
        if now - last > 60.seconds then s.close(ErrorCode.ControlTimeout)
        // つないでから HelloTimeout のうちに hello が来なければ切る（hello の前の接続を数の上限なく保たせない）
        else if c.isEmpty then
          IO.whenA(now - s.opened > ControlRoutes.HelloTimeout)(s.close(ErrorCode.ControlTimeout, Some("hello が来ません")))
        else flushEndpoints(s, now) *> recheck(s, now)
      }
      logged("control tick", s)(step)
    }
    Stream.bracket(IO.unit)(_ => cleanup) >>
      s.out.stream.map(WebSocketFrame.Text(_)).concurrently(updates).concurrently(tick)
  }

  private def receive(s: Session): Pipe[IO, WebSocketFrame, Unit] = _.evalMap {
    case WebSocketFrame.Text(text, _) =>
      (IO.monotonic.flatMap(s.lastIn.set) *> onMessage(s, text)).handleErrorWith(e =>
        // 1 つのメッセージの処理に失敗しても、接続は切らない（端末は次の変化でまた送ってくる）
        Log.report(ErrorCode.Unexpected, s"control message from ${s.dev.id}: ${e.getMessage}", e) *>
          s.say(Wire.error(ErrorCode.Unexpected))
      )
    case _ => IO.unit
  }

  private def onMessage(s: Session, text: String): IO[Unit] =
    // 受け口（Main の withMaxWebSocketMessageSize）がバイト数で先に切るので、ここは念のための確かめ
    if text.length > Wire.MaxMessage then s.close(ErrorCode.ControlMessageInvalid, Some("メッセージが大きすぎます"))
    else
      s.conn.get.flatMap(c =>
        (Wire.parse(text), c) match {
          case (Wire.In.Hello(key), None) => onHello(s, key)
          case (Wire.In.Hello(_), Some(_)) =>
            s.say(Wire.error(ErrorCode.ControlMessageInvalid, Some("hello は 1 回だけです")))
          // hello の前のメッセージは受け付けず、切る
          case (_, None) => s.close(ErrorCode.ControlMessageInvalid, Some("最初に hello を送ってください"))
          // 変わるたびに同じネットワークの全員に配り直すので、すぐには反映せずまとめる（最新の値を残す. flushEndpoints）
          case (Wire.In.Endpoints(eps), Some(_)) => s.pending.set(Some(Endpoint.clean(eps, s.ip)))
          case (Wire.In.Ping, Some(c)) => onPing(s, c)
          case (Wire.In.Invalid(r), Some(_)) => s.say(Wire.error(ErrorCode.ControlMessageInvalid, Some(r)))
        }
      )

  /**
   * hello: 鍵を確かめ、この接続を「いまの接続」としてオンラインにしてから、同じ端末の古い接続を閉じる
   * （先に閉じると、古い接続の後片付けで一瞬オフラインに見えるため）. 途中で失敗したら閉じて、端末につなぎ直させる.
   */
  private def onHello(s: Session, key: String): IO[Unit] =
    DeviceKey.normalize(key) match {
      case Right(k) if k == s.dev.deviceKey =>
        IO.randomUUID.flatMap(c =>
          (devices.connected(s.dev.id, c).flatMap(bus.publish) *> s.conn.set(Some(c)) *>
            conns.register(s.dev.id, s.out, Some(Wire.error(ErrorCode.ControlReplaced))).flatMap(id =>
              s.reg.set(Some(id))
            ) *>
            sendPeerMap(s)).handleErrorWith(e =>
            Log.report(ErrorCode.Unexpected, s"hello from ${s.dev.id}: ${e.getMessage}", e) *>
              s.close(ErrorCode.Unexpected)
          )
        )
      case Right(_) => s.close(ErrorCode.ControlKeyMismatch)
      case Left(e) => s.close(ErrorCode.ControlMessageInvalid, Some(e))
    }

  /** ping: pong を返す. 生きている印を DB に書くのは 20 秒に 1 回まで（連打で DB に負荷をかけさせない）. */
  private def onPing(s: Session, c: UUID): IO[Unit] =
    (IO.monotonic, s.lastTouch.get).flatMapN((now, last) =>
      IO.whenA(now - last >= 20.seconds)(s.lastTouch.set(now) *> devices.touch(s.dev.id, c).flatMap(bus.publish))
    ) *> s.say(Wire.pong)
}

object ControlRoutes {

  /** つないでから hello を待つ時間. */
  val HelloTimeout: FiniteDuration = 10.seconds

  /** 端末・持ち主がまだ使える状態かを確かめる間隔. */
  val CheckEvery: FiniteDuration = 1.minute

  /** エンドポイントの反映の間隔の上限と、間隔を 1 秒に戻すまでの、変わらない時間. */
  val EndpointsMaxGap: FiniteDuration = 30.seconds
  val EndpointsQuiet: FiniteDuration = 1.minute

  def create(devices: DeviceStore, auth: DeviceAuth, bus: PeerMapBus, cfg: ApiConfig): IO[ControlRoutes] =
    Connections.create[UUID, String].map(new ControlRoutes(devices, auth, bus, cfg, _))
}
