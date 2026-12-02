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
import stiti.core.{Endpoint, ErrorCode, NodeKey}
import stiti.db.*

import java.util.UUID
import scala.concurrent.duration.*

/**
 * コントロールの WebSocket（/api/control）. 端末が常時つなぎ、hello・endpoints・ping を送り、Netmap を受け取る.
 * 同じ端末が 2 本目をつないだら、古いほうを切る.
 */
final class ControlRoutes private (devices: DeviceStore,
                                   auth: DeviceAuth,
                                   bus: NetmapBus,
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
          pending <- Ref.of[IO, Option[List[String]]](None)
          s = Session(dev, out, conn, reg, lastIn, lastTouch, pending)
          resp <- wsb.build(send(s), receive(s))
        } yield resp
    }

  /**
   * 1 本の接続の状態. conn は hello を受けてから決まる（オンラインの判定に使う接続の印）.
   * reg は Connections に登録した印（hello の後）. pending はまだ反映していないエンドポイント（1 秒ごとにまとめて反映する）.
   */
  private final case class Session(dev: DeviceRow,
                                   out: Outbox[String],
                                   conn: Ref[IO, Option[UUID]],
                                   reg: Ref[IO, Option[UUID]],
                                   lastIn: Ref[IO, FiniteDuration],
                                   lastTouch: Ref[IO, FiniteDuration],
                                   pending: Ref[IO, Option[List[String]]]) {

    /** 送る. あふれたら遅い相手として切る. */
    def say(s: String): IO[Unit] = out.offer(s).flatMap(ok => IO.unlessA(ok)(out.close(None)))

    def close(e: ErrorCode, detail: Option[String] = None): IO[Unit] = out.close(Some(Wire.error(e, detail)))
  }

  private def sendNetmap(s: Session): IO[Unit] =
    devices.row(s.dev.id).flatMap {
      case None => s.close(ErrorCode.DeviceTokenInvalid)
      case Some(row) => devices.netmap(s.dev.id).flatMap(n => s.say(Wire.netmap(row, n, cfg.relayUrl, cfg.stun)))
    }

  private def logged(what: String, s: Session)(io: IO[Unit]): IO[Unit] =
    io.handleErrorWith(e => Log.report(ErrorCode.Unexpected, s"$what (${s.dev.id}): ${e.getMessage}", e))

  private def send(s: Session): Stream[IO, WebSocketFrame] = {
    // 後片付け: 登録を外し、この接続が「いまの接続」ならオフラインにする
    val cleanup = logged("control cleanup", s)(
      s.reg.get.flatMap(_.traverse_(id => conns.unregister(s.dev.id, id))) *>
        s.conn.get.flatMap(_.traverse_(c => devices.disconnected(s.dev.id, c).flatMap(bus.publish)))
    )
    val updates = bus.changes(s.dev.id).evalMap(_ =>
      logged("netmap", s)(s.conn.get.flatMap(c => IO.whenA(c.isDefined)(sendNetmap(s))))
    )
    val tick = Stream.awakeEvery[IO](1.second).evalMap { _ =>
      // まとめておいたエンドポイントを反映する
      val flush = s.pending.getAndSet(None).flatMap(_.traverse_(eps =>
        devices.setEndpoints(s.dev.id, eps).flatMap(bus.publish)
      ))
      // 60 秒何も届かなければ切る（端末は 25 秒ごとに ping を送る）
      val idle = (IO.monotonic, s.lastIn.get).flatMapN((now, last) =>
        IO.whenA(now - last > 60.seconds)(s.close(ErrorCode.ControlTimeout))
      )
      logged("control tick", s)(flush *> idle)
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
          case (Wire.In.Hello(_, key), None) => onHello(s, key)
          case (Wire.In.Hello(_, _), Some(_)) =>
            s.say(Wire.error(ErrorCode.ControlMessageInvalid, Some("hello は 1 回だけです")))
          case (_, None) => s.say(Wire.error(ErrorCode.ControlMessageInvalid, Some("最初に hello を送ってください")))
          // 変わるたびに同じネットワークの全員に配り直すので、すぐには反映せず 1 秒ごとにまとめる（最新の値を残す）
          case (Wire.In.Endpoints(eps), Some(_)) => s.pending.set(Some(Endpoint.clean(eps)))
          case (Wire.In.Ping, Some(c)) => onPing(s, c)
          case (Wire.In.Invalid(r), Some(_)) => s.say(Wire.error(ErrorCode.ControlMessageInvalid, Some(r)))
        }
      )

  /**
   * hello: 鍵を確かめ、この接続を「いまの接続」としてオンラインにしてから、同じ端末の古い接続を閉じる
   * （先に閉じると、古い接続の後片付けで一瞬オフラインに見えるため）. 途中で失敗したら閉じて、端末につなぎ直させる.
   */
  private def onHello(s: Session, key: String): IO[Unit] =
    NodeKey.normalize(key) match {
      case Right(k) if k == s.dev.nodeKey =>
        IO.randomUUID.flatMap(c =>
          (devices.connected(s.dev.id, c).flatMap(bus.publish) *> s.conn.set(Some(c)) *>
            conns.register(s.dev.id, s.out, Some(Wire.error(ErrorCode.ControlReplaced))).flatMap(id =>
              s.reg.set(Some(id))
            ) *>
            sendNetmap(s)).handleErrorWith(e =>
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
  def create(devices: DeviceStore, auth: DeviceAuth, bus: NetmapBus, cfg: ApiConfig): IO[ControlRoutes] =
    Connections.create[UUID, String].map(new ControlRoutes(devices, auth, bus, cfg, _))
}
