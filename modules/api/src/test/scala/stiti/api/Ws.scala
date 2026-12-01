package stiti.api

import cats.effect.*

import java.net.URI
import java.net.http.{HttpClient, WebSocket}
import java.nio.ByteBuffer
import java.util.concurrent.{CompletionStage, LinkedBlockingQueue, TimeUnit}

/** テスト用の WebSocket のクライアント（JDK の HttpClient）. 届いたものを順に取り出せる. */
final class Ws private (ws: WebSocket,
                        val texts: LinkedBlockingQueue[String],
                        val binaries: LinkedBlockingQueue[Array[Byte]]) {

  def send(text: String): IO[Unit] = IO.fromCompletableFuture(IO(ws.sendText(text, true))).void
  def sendBinary(b: Array[Byte]): IO[Unit] = IO.fromCompletableFuture(IO(ws.sendBinary(ByteBuffer.wrap(b), true))).void

  /** 次のテキスト（待つのは seconds 秒まで）. */
  def text(seconds: Int = 5): IO[Option[String]] = IO.blocking(Option(texts.poll(seconds.toLong, TimeUnit.SECONDS)))

  /** p に合うテキストが来るまで読み飛ばす. */
  def textWhere(p: String => Boolean, seconds: Int = 5): IO[Option[String]] = {
    val deadline = System.nanoTime() + seconds * 1_000_000_000L
    def loop: IO[Option[String]] = IO.blocking {
      val left = deadline - System.nanoTime()
      if left <= 0 then None else Option(texts.poll(left, TimeUnit.NANOSECONDS))
    }.flatMap {
      case Some(t) if p(t) => IO.pure(Some(t))
      case Some(_) => loop
      case None => IO.pure(None)
    }
    loop
  }

  def binary(seconds: Int = 5): IO[Option[Array[Byte]]] =
    IO.blocking(Option(binaries.poll(seconds.toLong, TimeUnit.SECONDS)))

  def close: IO[Unit] = IO(ws.sendClose(WebSocket.NORMAL_CLOSURE, "")).void.handleError(_ => ())
}

object Ws {
  private val http = HttpClient.newHttpClient()

  def open(url: String, token: String): Resource[IO, Ws] = Resource.make(IO.defer {
    val texts = new LinkedBlockingQueue[String]()
    val bins = new LinkedBlockingQueue[Array[Byte]]()
    val listener = new WebSocket.Listener {
      private val sb = new StringBuilder
      private val bb = new java.io.ByteArrayOutputStream
      override def onText(ws: WebSocket, data: CharSequence, last: Boolean): CompletionStage[?] = {
        sb.append(data)
        if last then { texts.put(sb.toString); sb.clear() }
        ws.request(1); null
      }
      override def onBinary(ws: WebSocket, data: ByteBuffer, last: Boolean): CompletionStage[?] = {
        val a = new Array[Byte](data.remaining()); data.get(a); bb.write(a)
        if last then { bins.put(bb.toByteArray); bb.reset() }
        ws.request(1); null
      }
    }
    IO.fromCompletableFuture(IO(
      http.newWebSocketBuilder().header("Authorization", s"Bearer $token").buildAsync(URI.create(url), listener)
    )).map(new Ws(_, texts, bins))
  })(_.close)
}
