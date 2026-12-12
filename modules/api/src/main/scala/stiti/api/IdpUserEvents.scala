package stiti.api

import cats.effect.*
import cats.syntax.all.*
import sbirds.auth.UserEventHandler
import stiti.db.*

import java.util.UUID

/**
 * IdP（sruru）で使えなくなった・戻った利用者の処理（知らせ `/auth/user-events` と 1 日 1 回の照らし合わせから呼ばれる）.
 * 止める: 印を付けてセッションを消し、その人の端末と同じネットワークの端末に Netmap を配り直す
 * （その人の端末のコントロール・中継の接続は切れ、相手の Netmap から消える）. 端末のトークン・API トークンは消さず、使うたびに印を見て断る.
 * 戻す: 印だけを外す（管理者が無効にした分は残す）. 端末は登録し直さずにまたつながる.
 * 何度呼ばれても同じ結果になる. 知らない sub は何もしない.
 */
final class IdpUserEvents(users: UserStore, devices: DeviceStore, bus: NetmapBus) extends UserEventHandler {

  def revoked(sub: String, reason: String): IO[Unit] = users.idpRevoke(sub, reason).flatMap(republish)

  def restored(sub: String): IO[Unit] = users.idpRestore(sub).flatMap(republish)

  private def republish(id: Option[UUID]): IO[Unit] = id.traverse_(devices.affectedByUser(_).flatMap(bus.publish))
}
