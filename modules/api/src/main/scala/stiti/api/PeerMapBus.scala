package stiti.api

import cats.effect.*
import cats.effect.std.Queue
import cats.syntax.all.*
import fs2.Stream
import sbirds.db.PgBus

import java.util.UUID
import scala.concurrent.duration.*

/**
 * 相手の一覧が変わった端末を、つないでいるノードに知らせる. 受け取った各ノードは、その端末がつないでいれば相手の一覧を送り直す.
 * 複数台のときは PostgreSQL の NOTIFY（stiti_netmap）で配る（200 件ずつに分ける. つなぎ直したときだけ全員に配り直す）.
 * 受け取る側は待たずに印を付けるだけなので、遅い接続があっても配る側は止まらない.
 */
trait PeerMapBus {
  def publish(ids: List[UUID]): IO[Unit]

  /** 端末 id に関係する変更の合図（続けて起きたものは 200 ミリ秒まとめて 1 回にする）. */
  def changes(id: UUID): Stream[IO, Unit]
}

object PeerMapBus {

  /** チャネルの名前は、入れ替えの途中で新旧のノードが混ざっても届くように変えない. */
  val Channel = "stiti_netmap"

  /** 受け取る側の一覧（端末の ID → その端末の接続の合図）. deliver は合図（大きさ 1 の、あふれたら捨てる列）に置くだけ. */
  private final class Hub(listeners: Ref[IO, Map[UUID, Map[UUID, Queue[IO, Unit]]]]) {
    def deliver(e: Option[Set[UUID]]): IO[Unit] =
      listeners.get.flatMap { m =>
        val qs = e.fold(m.values.flatMap(_.values))(ids => ids.iterator.flatMap(m.get).flatMap(_.values).toList)
        qs.toList.traverse_(_.offer(()))
      }

    def changes(id: UUID): Stream[IO, Unit] =
      Stream.eval((IO.randomUUID, Queue.dropping[IO, Unit](1)).tupled).flatMap { (key, q) =>
        Stream.bracket(listeners.update(m => m.updated(id, m.getOrElse(id, Map.empty) + (key -> q))))(_ =>
          listeners.update(m =>
            m.get(id).map(_ - key).fold(m)(rest => if rest.isEmpty then m - id else m.updated(id, rest))
          )
        ) >> Stream.fromQueueUnterminated(q).debounce(200.millis)
      }
  }

  private def hub: IO[Hub] = Ref.of[IO, Map[UUID, Map[UUID, Queue[IO, Unit]]]](Map.empty).map(new Hub(_))

  /** 1 台だけで動かすとき・テスト用（プロセスの中だけ）. */
  def local: IO[PeerMapBus] = hub.map { h =>
    new PeerMapBus {
      def publish(ids: List[UUID]): IO[Unit] = IO.whenA(ids.nonEmpty)(h.deliver(Some(ids.toSet)))
      def changes(id: UUID): Stream[IO, Unit] = h.changes(id)
    }
  }

  /** PostgreSQL の LISTEN/NOTIFY で配る. つなぎ直したときは、取りこぼしに備えて全員に送り直す. */
  def pg(bus: PgBus): Resource[IO, PeerMapBus] =
    Resource.eval(hub).flatMap { h =>
      val listen = bus.subscribe(List(Channel), h.deliver(None))((_, payload) => h.deliver(decode(payload)))
      listen.background.as(new PeerMapBus {
        // ペイロードの上限（8000 バイト）に収まるよう、200 件ずつに分けて知らせる
        def publish(ids: List[UUID]): IO[Unit] =
          ids.distinct.grouped(200).toList.traverse_(g => bus.publish(Channel, encode(g)))
        def changes(id: UUID): Stream[IO, Unit] = h.changes(id)
      })
    }

  // UUID は 36 文字なので、200 件で 7400 バイト（8000 バイトに収まる）
  def encode(ids: List[UUID]): String = ids.mkString(",")

  def decode(s: String): Option[Set[UUID]] =
    Some(s.split(",").toList.flatMap(x => scala.util.Try(UUID.fromString(x.trim)).toOption).toSet)
}
