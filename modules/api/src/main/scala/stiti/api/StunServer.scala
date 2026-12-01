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

  /** port で待ち受ける（0 なら空いているポート）. 待ち受けたアドレスを返し、止めるまで応え続ける. */
  def run(host: Option[Host], port: Port): Resource[IO, SocketAddress[IpAddress]] =
    Network[IO].bindDatagramSocket(SocketAddress[Host](host.getOrElse(ip"0.0.0.0"), port)).flatMap { sock =>
      val reply = sock.reads.evalMap { d =>
        Stun.parseBindingRequest(d.bytes.toArray).traverse_ { tx =>
          sock.write(Datagram(d.remote, Chunk.array(Stun.bindingSuccess(tx, d.remote.toInetSocketAddress))))
        }.handleErrorWith(e => sbirds.observe.Log.report(ErrorCode.StunFailed, e.getMessage))
      }.compile.drain
      // 受け取りのストリームが例外で終わっても、黙って止まらないよう 1 秒おいて読み直す
      lazy val serve: IO[Unit] = reply.handleErrorWith(e =>
        sbirds.observe.Log.report(ErrorCode.StunFailed, e.getMessage, e) *> IO.sleep(1.second) *> serve
      )
      serve.background.as(sock.address.asIpUnsafe)
    }
}
