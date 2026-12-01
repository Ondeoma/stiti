package stiti.api

import cats.effect.*
import cats.syntax.all.*

import java.util.UUID

/**
 * つないでいる WebSocket の一覧（端末ごとに 1 本. コントロールと中継で使う）.
 * 同じ鍵で 2 本目がつながったら、古いほうを閉じる（bye があれば送ってから）.
 */
final class Connections[K, A] private (conns: Ref[IO, Map[K, (UUID, Outbox[A])]]) {

  def size: IO[Int] = conns.get.map(_.size)

  def get(key: K): IO[Option[Outbox[A]]] = conns.get.map(_.get(key).map(_._2))

  def keys: IO[Set[K]] = conns.get.map(_.keySet)

  /** 登録して、この接続の印を返す. 前の接続は閉じる. */
  def register(key: K, out: Outbox[A], bye: Option[A]): IO[UUID] =
    IO.randomUUID.flatMap(id =>
      conns.modify(m => (m + (key -> (id, out)), m.get(key))).flatMap(_.traverse_((_, old) => old.close(bye))).as(id)
    )

  /** 外す. まだこの接続が登録されていた（ほかの接続に替わっていなかった）なら true. */
  def unregister(key: K, id: UUID): IO[Boolean] =
    conns.modify(m => if m.get(key).exists(_._1 == id) then (m - key, true) else (m, false))
}

object Connections {
  def create[K, A]: IO[Connections[K, A]] =
    Ref.of[IO, Map[K, (UUID, Outbox[A])]](Map.empty).map(new Connections(_))
}
