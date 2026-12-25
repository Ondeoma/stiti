package stiti.api

import cats.effect.*
import cats.syntax.all.*
import io.circe.Json
import sbirds.auth.{IdpProfile, UserEventHandler}
import stiti.db.*

import java.util.UUID

/**
 * IdP（sruru）で使えなくなった・戻った・値が変わった利用者の処理（知らせ `/auth/user-events` と 1 日 1 回の照らし合わせから呼ばれる）.
 * 止める: 印を付けてセッションを消し、その人の端末と同じネットワークの端末に相手の一覧を配り直す
 * （その人の端末のコントロール・中継の接続は切れ、相手の一覧から消える）. 端末のトークン・API トークンは消さず、使うたびに印を見て断る.
 * 戻す: 印だけを外す（管理者が無効にした分は残す）. 端末は登録し直さずにまたつながる.
 * 何度呼ばれても同じ結果になる. 知らない sub は何もしない.
 * 値が変わった: 名前・メールアドレス・アイコンの URL を、ログインを待たずに合わせる. 相手の一覧に名前が出るので配り直す.
 */
final class IdpUserEvents(users: UserStore, devices: DeviceStore, bus: PeerMapBus) extends UserEventHandler {

  def revoked(sub: String, reason: String): IO[Unit] = users.idpRevoke(sub, reason).flatMap(republish)

  def restored(sub: String): IO[Unit] = users.idpRestore(sub).flatMap(republish)

  override def updated(sub: String, claims: Json): IO[Unit] =
    users.updateFromIdp(sub, IdpProfile.of(claims)).flatMap(republish)

  private def republish(id: Option[UUID]): IO[Unit] = id.traverse_(devices.affectedByUser(_).flatMap(bus.publish))
}
