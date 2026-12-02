package stiti.api

import cats.effect.*
import cats.effect.std.Queue
import cats.syntax.all.*
import fs2.Stream

import scala.concurrent.duration.*

/**
 * WebSocket の 1 本の接続の、送る列と閉じる合図. 閉じる合図は列と別に持つので、列が満杯（相手が遅い）でも必ず閉じられる.
 */
final class Outbox[A] private (q: Queue[IO, Option[A]], stop: Deferred[IO, Unit]) {

  /** 送る. 列が満杯なら false（遅い相手）. */
  def offer(a: A): IO[Boolean] = q.tryOffer(Some(a))

  /** 閉じる. bye があれば送ってから閉じる（送り終わるのを 1 秒まで待ち、入らなくても閉じる）. */
  def close(bye: Option[A]): IO[Unit] =
    bye.traverse_(b => q.tryOffer(Some(b))) *> q.tryOffer(None) *>
      (IO.sleep(1.second) *> stop.complete(()).void).start.void

  /** 送るもの（閉じたら終わる）. */
  def stream: Stream[IO, A] = Stream.fromQueueNoneTerminated(q).interruptWhen(stop.get.attempt)
}

object Outbox {
  def create[A](size: Int): IO[Outbox[A]] =
    (Queue.bounded[IO, Option[A]](size), Deferred[IO, Unit]).mapN(new Outbox(_, _))

  /** every ごとに frame を送り、timeout の間なにも届かなければ（lastIn が古ければ）閉じる（TCP が半分切れたとき・相手が黙って落ちたとき）. */
  def keepAlive[A](out: Outbox[A],
                   frame: A,
                   lastIn: Ref[IO, FiniteDuration],
                   every: FiniteDuration,
                   timeout: FiniteDuration): Stream[IO, Unit] =
    Stream.awakeEvery[IO](every).evalMap(_ =>
      out.offer(frame).void *>
        (IO.monotonic, lastIn.get).flatMapN((now, last) => IO.whenA(now - last > timeout)(out.close(None)))
    )
}
