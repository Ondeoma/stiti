package stiti.api

import cats.effect.*
import cats.syntax.all.*
import fs2.Stream
import org.http4s.*
import org.http4s.client.websocket.{WSClient, WSFrame, WSRequest}
import org.http4s.headers.Authorization
import org.http4s.server.websocket.WebSocketBuilder
import org.http4s.websocket.WebSocketFrame
import org.typelevel.ci.CIString
import scodec.bits.ByteVector
import sbirds.db.{ClusterConfig, ClusterNode}
import sbirds.http.Errors
import sbirds.observe.Log
import stiti.core.{ErrorCode, NodeKey, Relay}

import java.util.UUID
import scala.concurrent.duration.*

/**
 * 中継どうしのつなぎ（メッシュ. 複数台の構成）. 端末は前段のロードバランサーを通してどのノードの中継にもつなげるので、
 * 宛先の端末がほかのノードにつないでいるときは、そのノードへ運ぶ.
 *
 *   - 各ノードは、生きているほかのノード（DB のハートビート. sbirds-lib の Cluster）すべてに `/relay/mesh` でつなぐ.
 *   - 1 本の接続で両向きに運ぶ: どちらの端からも、自分につないでいる端末のノード鍵（PRESENT・ABSENT）を送り（最初に今の一覧をまとめて）、
 *     FORWARD を送る. 再起動したノードは、起動してすぐに自分からつなぐので、相手のノードがハートビートでそれに気づいて
 *     つなぎ返すのを待たずに、両向きで運べる（ノードの切り替わりで途切れる時間を短くする）.
 *   - 宛先が自分につないでいなければ、その鍵を知らせてきたノードへの接続（自分からつないだものを優先）に FORWARD で送る.
 *   - あるノードへの接続がすべて切れたら、そのノードにつないでいた端末は分からなくなる（つなぎ直すと一覧が届く）.
 *
 * 送ってよい相手かの確認と量の制限は、端末がつないでいるノード（入口）で済ませる. 受けた側は秘密値（CLUSTER_SECRET）で相手を確かめ、運ぶだけ.
 */
final class RelayMesh private (cfg: ClusterConfig,
                               wsc: WSClient[IO],
                               val local: Connections[String, Array[Byte]],
                               // 鍵 → その端末がつないでいるノード
                               remote: Ref[IO, Map[String, String]],
                               // ノード → そのノードへ送る列（自分からつないだ接続）
                               links: Ref[IO, Map[String, Outbox[Array[Byte]]]],
                               // ノード → (接続の印, そのノードへ送る列)（相手からつないできた接続）
                               inbound: Ref[IO, Map[String, (UUID, Outbox[Array[Byte]])]],
                               // ノード → (URL, つなぎ続ける処理)
                               dialers: Ref[IO, Map[String, (String, Fiber[IO, Throwable, Unit])]],
                               // つないでいるノード（両向き）への、PRESENT・ABSENT の送り先
                               watchers: Ref[IO, Map[UUID, Outbox[Array[Byte]]]]) {

  import RelayMesh.*

  def self: String = cfg.nodeId

  /** つないでいるほかのノードの数（どちらの向きでも. メトリクス用）. */
  def linked: IO[Int] = (links.get, inbound.get).mapN((l, in) => (l.keySet ++ in.keySet).size)

  /** 自分の中継に端末がつないだ・切れたことを、つないでいるノードに知らせる（遅い相手は切る. つなぎ直すと一覧を取り直す）. */
  def announce(raw: Array[Byte], present: Boolean): IO[Unit] = {
    val f = Relay.encode(if present then Relay.MeshPresent else Relay.MeshAbsent, raw)
    watchers.get.flatMap(_.values.toList.traverse_(w => w.offer(f).flatMap(ok => IO.unlessA(ok)(w.close(None)))))
  }

  /** 自分につないでいない宛先へ、その端末がつないでいるノードを通して送る. 宛先を知らなければ false. */
  def forward(dst: String, dstRaw: Array[Byte], srcRaw: Array[Byte], payload: Array[Byte]): IO[Boolean] =
    (remote.get, links.get, inbound.get).flatMapN { (r, l, in) =>
      r.get(dst).flatMap(n => l.get(n).orElse(in.get(n).map(_._2))) match {
        // 列が満杯（相手のノードが遅い）なら捨てる（中継は届くことを約束しない）
        case Some(out) => out.offer(Relay.encodeForward(dstRaw, srcRaw, payload)).as(true)
        case None => IO.pure(false)
      }
    }

  /** 生きているノードの一覧に合わせて、つなぐ相手を足し引きする. */
  def sync(nodes: List[ClusterNode]): IO[Unit] = {
    val want = nodes.filterNot(_.id == self).map(n => n.id -> n.url).toMap
    dialers.get.flatMap { cur =>
      val drop = cur.filter((id, v) => !want.get(id).contains(v._1))
      val start = want.filter((id, url) => !cur.get(id).exists(_._1 == url))
      drop.toList.traverse_((id, v) => v._2.cancel *> dialers.update(_ - id)) *>
        start.toList.traverse_((id, url) => dial(id, url).start.flatMap(f => dialers.update(_ + (id -> (url, f)))))
    }
  }

  /** つなぐのをやめる（HTTP のサーバーを止める前に呼ぶ. 開いた接続が残るとサーバーが止まるのを待たせるため）. */
  def stop: IO[Unit] =
    dialers.getAndSet(Map.empty).flatMap(_.values.toList.traverse_(_._2.cancel)) *>
      watchers.get.flatMap(_.values.toList.traverse_(_.close(None)))

  // ---------------------------------------------------------------- つなぐ側

  /** ノードにつなぎ続ける（切れたら 2 秒待ってつなぎ直す）. */
  private def dial(id: String, url: String): IO[Unit] =
    (dialOnce(id, url).handleErrorWith(e =>
      Log.report(ErrorCode.RelayMeshFailed, s"$self → $id ($url): ${e.getMessage}", e)
    ) *> IO.sleep(RetryAfter)).foreverM

  private def dialOnce(id: String, url: String): IO[Unit] = {
    val req = WSRequest(Uri.unsafeFromString(meshUrl(url))).withHeaders(Headers(
      Authorization(Credentials.Token(AuthScheme.Bearer, cfg.secret)),
      Header.Raw(NodeHeader, self)
    ))
    wsc.connectHighLevel(req).use { conn =>
      for {
        out <- Outbox.create[Array[Byte]](QueueSize)
        lastIn <- IO.monotonic.flatMap(Ref.of[IO, FiniteDuration](_))
        _ <- links.update(_ + (id -> out))
        _ <- Log.println(s"[stiti] relay mesh: $self → $id につなぎました")
        receiving = conn.receiveStream.evalMap {
          case WSFrame.Binary(data, _) => IO.monotonic.flatMap(lastIn.set) *> onFrame(id, data.toArray)
          case _ => IO.monotonic.flatMap(lastIn.set)
        }
        // 自分につないでいる端末の一覧も、この接続で送る（相手がつなぎ返すのを待たない）
        sending = presence(out).evalMap(b => conn.send(WSFrame.Binary(ByteVector.view(b))))
        _ <- receiving.drain.mergeHaltBoth(sending.drain).mergeHaltBoth(keepAlive(out, lastIn).drain).compile.drain
      } yield ()
    }.guarantee(links.update(_ - id) *> forgetIfUnlinked(id))
  }

  /** そのノードへの接続がもう無ければ、そのノードにつないでいた端末を忘れる（つなぎ直すと一覧が届く）. */
  private def forgetIfUnlinked(node: String): IO[Unit] =
    (links.get, inbound.get).flatMapN((l, in) =>
      IO.unlessA(l.contains(node) || in.contains(node))(remote.update(_.filterNot(_._2 == node)))
    )

  /**
   * 送るもの: 先に知らせの送り先に加えてから今の一覧を読むので、間に起きた変化も落とさない（一覧の後に届く）.
   * 続けて、列に入ったもの（PRESENT・ABSENT・FORWARD・KEEPALIVE）を送る.
   */
  private def presence(out: Outbox[Array[Byte]]): Stream[IO, Array[Byte]] = {
    val snapshot = Stream.evals(local.keys.map(_.toList)).flatMap(k =>
      Stream.fromOption(NodeKey.parse(k).toOption).map(raw => Relay.encode(Relay.MeshPresent, raw))
    )
    Stream.bracket(IO.randomUUID.flatTap(w => watchers.update(_ + (w -> out))))(w => watchers.update(_ - w)) >>
      (snapshot ++ out.stream)
  }

  /** ほかのノードから届いたもの: FORWARD は自分につないでいる宛先へ渡し、PRESENT・ABSENT は端末の居場所を覚える. */
  private def onFrame(node: String, b: Array[Byte]): IO[Unit] =
    Relay.decodeForward(b) match {
      case Some(f) =>
        local.get(NodeKey.encode(f.dst)).flatMap(_.traverse_(_.offer(Relay.encode(Relay.Recv, f.src, f.payload))))
      case None => onPresence(node, b)
    }

  private def onPresence(node: String, b: Array[Byte]): IO[Unit] =
    Relay.decode(b) match {
      case Some(f) if f.kind == Relay.MeshPresent => remote.update(_ + (NodeKey.encode(f.key) -> node))
      case Some(f) if f.kind == Relay.MeshAbsent =>
        val k = NodeKey.encode(f.key)
        // 端末がほかのノードにつなぎ直した後に、前のノードから届いた ABSENT では消さない
        remote.update(m => if m.get(k).contains(node) then m - k else m)
      case _ => IO.unit
    }

  // ---------------------------------------------------------------- 受ける側（/relay/mesh）

  def accept(req: Request[IO], wsb: WebSocketBuilder[IO]): IO[Response[IO]] = {
    val ok = req.headers.get[Authorization].exists {
      case Authorization(Credentials.Token(AuthScheme.Bearer, t)) => cfg.authorized(t)
      case _ => false
    }
    val peer = req.headers.get(NodeHeader).map(_.head.value.take(100)).getOrElse("?")
    if !ok then Errors.respond(ErrorCode.RelayMeshDenied)
    else
      for {
        out <- Outbox.create[Array[Byte]](QueueSize)
        lastIn <- IO.monotonic.flatMap(Ref.of[IO, FiniteDuration](_))
        id <- IO.randomUUID
        resp <- wsb.build(acceptSend(id, peer, out, lastIn), acceptReceive(peer, lastIn))
      } yield resp
  }

  /** 相手のノードへ送る列として覚え（この接続でも FORWARD を送れる）、今の一覧とその後の変化を送る. */
  private def acceptSend(id: UUID,
                         peer: String,
                         out: Outbox[Array[Byte]],
                         lastIn: Ref[IO, FiniteDuration]): Stream[IO, WebSocketFrame] = {
    val register = inbound.update(_ + (peer -> (id, out))) *> Log.println(s"[stiti] relay mesh: $peer → $self がつなぎました")
    val unregister = inbound.update(m => if m.get(peer).exists(_._1 == id) then m - peer else m) *>
      forgetIfUnlinked(peer)
    Stream.bracket(register)(_ => unregister) >>
      presence(out).map(b => WebSocketFrame.Binary(ByteVector.view(b))).concurrently(keepAlive(out, lastIn))
  }

  private def acceptReceive(peer: String, lastIn: Ref[IO, FiniteDuration]): fs2.Pipe[IO, WebSocketFrame, Unit] =
    _.evalMap {
      case WebSocketFrame.Binary(data, true) => IO.monotonic.flatMap(lastIn.set) *> onFrame(peer, data.toArray)
      case _ => IO.monotonic.flatMap(lastIn.set)
    }

  /** 15 秒ごとに KEEPALIVE を送り、45 秒何も届かなければ切る（相手のノードが黙って落ちたとき）. */
  private def keepAlive(out: Outbox[Array[Byte]], lastIn: Ref[IO, FiniteDuration]): Stream[IO, Unit] =
    Outbox.keepAlive(out, Relay.KeepAliveFrame, lastIn, KeepAliveEvery, IdleTimeout)
}

object RelayMesh {

  private val NodeHeader = CIString("X-Stiti-Node")
  private val QueueSize = 4096
  private val RetryAfter = 2.seconds
  private val KeepAliveEvery = 15.seconds
  private val IdleTimeout = 45.seconds

  /** ノードの URL（NODE_URL. http・https）から、中継どうしの WebSocket の URL を作る. */
  def meshUrl(nodeUrl: String): String =
    (if nodeUrl.startsWith("https://") then "wss://" + nodeUrl.stripPrefix("https://")
     else "ws://" + nodeUrl.stripPrefix("http://")).stripSuffix("/") + "/relay/mesh"

  def resource(cfg: ClusterConfig, wsc: WSClient[IO]): Resource[IO, RelayMesh] =
    Resource.make(
      (
        Connections.create[String, Array[Byte]],
        Ref.of[IO, Map[String, String]](Map.empty),
        Ref.of[IO, Map[String, Outbox[Array[Byte]]]](Map.empty),
        Ref.of[IO, Map[String, (UUID, Outbox[Array[Byte]])]](Map.empty),
        Ref.of[IO, Map[String, (String, Fiber[IO, Throwable, Unit])]](Map.empty),
        Ref.of[IO, Map[UUID, Outbox[Array[Byte]]]](Map.empty)
      ).mapN(new RelayMesh(cfg, wsc, _, _, _, _, _, _))
    )(_.stop)
}
