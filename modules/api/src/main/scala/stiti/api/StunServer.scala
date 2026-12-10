package stiti.api

import cats.effect.*
import cats.syntax.all.*
import com.comcast.ip4s.*
import fs2.io.net.{Datagram, Network}
import fs2.Chunk
import stiti.core.{ErrorCode, Stun}

import scala.concurrent.duration.*

/** STUN（UDP. Binding の要求に、送り主のアドレスを返すだけ）. */
object StunServer {

  /**
   * 1 つの送り主の IP に、1 秒あたり答える数. 端末は数個の STUN に 1 分ごとに問い合わせるだけなので十分.
   * 送り主を偽った要求で、第三者へ応答を浴びせる反射に使わせない（応答は要求より大きい）.
   */
  val PerIpPerSecond = 10

  /** port で待ち受ける（0 なら空いているポート）. 待ち受けたアドレスを返し、止めるまで応え続ける. */
  def run(host: Option[Host], port: Port): Resource[IO, SocketAddress[IpAddress]] =
    Network[IO].bindDatagramSocket(SocketAddress[Host](host.getOrElse(ip"0.0.0.0"), port)).flatMap { sock =>
      // (いまの秒, その秒に答えた数. 送り主の IP ごと). 秒が変わったら数え直す（表は 1 秒分の送り主の数までしか育たない）
      val counts = Ref.unsafe[IO, (Long, Map[IpAddress, Int])]((0L, Map.empty))
      def allowed(ip: IpAddress): IO[Boolean] = IO.monotonic.flatMap(now =>
        counts.modify { (sec, m) =>
          val cur = now.toSeconds
          val base = if sec == cur then m else Map.empty[IpAddress, Int]
          val n = base.getOrElse(ip, 0)
          ((cur, if n < PerIpPerSecond then base.updated(ip, n + 1) else base), n < PerIpPerSecond)
        }
      )
      val reply = sock.reads.evalMap { d =>
        Stun.parseBindingRequest(d.bytes.toArray).traverse_ { tx =>
          allowed(d.remote.host).ifM(
            sock.write(Datagram(d.remote, Chunk.array(Stun.bindingSuccess(tx, d.remote.toInetSocketAddress)))),
            IO.unit
          )
        }.handleErrorWith(e => sbirds.observe.Log.report(ErrorCode.StunFailed, e.getMessage))
      }.compile.drain
      // 受け取りのストリームが例外で終わっても、黙って止まらないよう 1 秒おいて読み直す
      lazy val serve: IO[Unit] = reply.handleErrorWith(e =>
        sbirds.observe.Log.report(ErrorCode.StunFailed, e.getMessage, e) *> IO.sleep(1.second) *> serve
      )
      serve.background.as(sock.address.asIpUnsafe)
    }
}
