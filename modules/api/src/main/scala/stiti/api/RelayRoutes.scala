package stiti.api

import cats.effect.*
import fs2.{Pipe, Stream}
import org.http4s.*
import org.http4s.dsl.Http4sDsl
import org.http4s.server.websocket.WebSocketBuilder
import org.http4s.websocket.WebSocketFrame
import cats.syntax.all.*
import scodec.bits.ByteVector
import sbirds.http.Errors
import sbirds.observe.Log
import stiti.core.{DeviceKey, ErrorCode, Relay}
import stiti.db.*

import java.util.UUID
import scala.concurrent.duration.*

/**
 * 中継（/relay）. 直接つながらない端末どうしの WireGuard のパケット（暗号化済み）を、端末の鍵を宛先にして運ぶ.
 * 中身は読まない・残さない. 送れるのは同じネットワークの端末どうしだけ.
 * rate は端末ごとに送れる量（バイト/秒）. mesh があれば、ほかのノードにつないでいる端末へも運ぶ（RelayMesh）.
 */
final class RelayRoutes private (devices: DeviceStore,
                                 auth: DeviceAuth,
                                 bus: PeerMapBus,
                                 conns: Connections[String, Array[Byte]],
                                 rate: Long,
                                 mesh: Option[RelayMesh])
  extends Http4sDsl[IO] {

  def routes(wsb: WebSocketBuilder[IO]): HttpRoutes[IO] = HttpRoutes.of[IO] {
    case req @ GET -> Root / "relay" => getRelay(req, wsb)
    case req @ GET -> Root / "relay" / "mesh" if mesh.isDefined => mesh.get.accept(req, wsb)
  }

  def connected: IO[Int] = conns.size

  private def getRelay(req: Request[IO], wsb: WebSocketBuilder[IO]): IO[Response[IO]] =
    auth.fromRequest(req).flatMap {
      case Some(dev) =>
        DeviceKey.parse(dev.deviceKey) match {
          case Left(_) => Errors.respond(ErrorCode.DeviceTokenInvalid)
          case Right(raw) =>
            for {
              out <- Outbox.create[Array[Byte]](1024)
              allowed <- devices.peerKeys(dev.id).flatMap(Ref.of[IO, Set[String]](_))
              lastIn <- IO.monotonic.flatMap(Ref.of[IO, FiniteDuration](_))
              resp <- wsb.build(send(dev, raw, out, allowed, lastIn), receive(dev, raw, out, allowed, lastIn))
            } yield resp
        }
      case None => Errors.respond(ErrorCode.DeviceTokenInvalid)
    }

  private def send(dev: DeviceRow,
                   raw: Array[Byte],
                   out: Outbox[Array[Byte]],
                   allowed: Ref[IO, Set[String]],
                   lastIn: Ref[IO, FiniteDuration]): Stream[IO, WebSocketFrame] = {
    // つないだ・切れたことは、ほかのノードの中継にも知らせる（切れたのが今の接続のときだけ）
    val register = conns.register(dev.deviceKey, out, None) <* mesh.traverse_(_.announce(raw, present = true))
    val unregister = (id: UUID) =>
      conns.unregister(dev.deviceKey, id).flatMap(cur =>
        IO.whenA(cur)(mesh.traverse_(_.announce(raw, present = false)))
      )
    // 同じネットワークの相手が変わったら、送ってよい相手を読み直す. 端末が消された・鍵が替わった・持ち主が使えなくなったら切る.
    // 変更の知らせ（NOTIFY）を取りこぼしても古い相手に送り続けないよう、RecheckEvery ごとにも読み直す
    val updates = bus.changes(dev.id).merge(Stream.awakeEvery[IO](RelayRoutes.RecheckEvery).void).evalMap(_ =>
      devices.row(dev.id).flatMap {
        case Some(r) if r.deviceKey == dev.deviceKey => devices.peerKeys(dev.id).flatMap(allowed.set)
        case _ => out.close(None)
      }.handleErrorWith(e => Log.report(ErrorCode.Unexpected, s"relay peers for ${dev.id}: ${e.getMessage}", e))
    )
    // 30 秒ごとに KEEPALIVE を送る. 端末も 20 秒ごとに送るので、90 秒何も届かなければ（TCP が半分切れたなど）切る
    val keepAlive = Outbox.keepAlive(out, Relay.KeepAliveFrame, lastIn, 30.seconds, 90.seconds)
    Stream.bracket(register)(unregister) >>
      out.stream.map(b => WebSocketFrame.Binary(ByteVector.view(b))).concurrently(updates).concurrently(keepAlive)
  }

  private def receive(dev: DeviceRow,
                      myRaw: Array[Byte],
                      out: Outbox[Array[Byte]],
                      allowed: Ref[IO, Set[String]],
                      lastIn: Ref[IO, FiniteDuration]): Pipe[IO, WebSocketFrame, Unit] = {
    val bucket = new Relay.Bucket(rate, rate * 2)
    _.evalMap {
      case WebSocketFrame.Binary(data, true) =>
        IO.monotonic.flatMap(lastIn.set) *>
          (Relay.decode(data.toArray) match {
            // 中身が空の SEND は運ばない（量の制限をすり抜けて、相手に RECV を作らせ続けられないように）
            case Some(f) if f.kind == Relay.Send && f.payload.nonEmpty =>
              val dst = DeviceKey.encode(f.key)
              allowed.get.flatMap { ok =>
                // 送ってよくない相手・送りすぎの分は黙って捨てる（中継は経路の保険で、届くことを約束しない）
                // 量はフレーム全体（宛先の鍵を含む）で数える
                if !ok.contains(dst) || !bucket.take(Relay.HeaderSize + f.payload.length) then IO.unit
                else
                  conns.get(dst).flatMap {
                    case Some(peer) => peer.offer(Relay.encode(Relay.Recv, myRaw, f.payload)).void
                    // 自分につないでいなければ、ほかのノードを通して送る. どこにもいなければ相手がいないと返す
                    case None =>
                      mesh.fold(IO.pure(false))(_.forward(dst, f.key, myRaw, f.payload)).flatMap(sent =>
                        IO.unlessA(sent)(out.offer(Relay.encode(Relay.PeerGone, f.key)).void)
                      )
                  }
              }
            case _ => IO.unit
          })
      case _ => IO.unit
    }
  }
}

object RelayRoutes {

  /** 送ってよい相手・端末の状態を、変更の知らせがなくても読み直す間隔. */
  val RecheckEvery: FiniteDuration = 1.minute

  /** 端末ごとに送れる量の既定（毎秒 2MB）. */
  val DefaultRate: Long = 2L * 1024 * 1024

  def create(devices: DeviceStore,
             auth: DeviceAuth,
             bus: PeerMapBus,
             rate: Long = DefaultRate,
             mesh: Option[RelayMesh] = None): IO[RelayRoutes] =
    mesh.fold(Connections.create[String, Array[Byte]])(m => IO.pure(m.local))
      .map(new RelayRoutes(devices, auth, bus, _, rate, mesh))
}
