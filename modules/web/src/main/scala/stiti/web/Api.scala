package stiti.web

import io.circe.*
import io.circe.syntax.*
import org.scalajs.dom
import stiti.shared.*

import java.util.UUID
import scala.concurrent.Future
import scala.scalajs.concurrent.JSExecutionContext.Implicits.queue

/** バックエンドの REST API（呼び出しの共通部分は sbirds.web.ApiBase. 401 はログインへ、エラーは {"error": ...} の文言にする）. */
object Api extends sbirds.web.ApiBase {

  // ---------------------------------------------------------------- 認証・自分

  def clientConfig(): Future[ClientConfigDto] = get[ClientConfigDto]("/api/client-config")
  def me(): Future[MeDto] = get[MeDto]("/api/me")
  def devLogin(name: String, email: String, returnTo: String): Future[Json] =
    post[Json](
      "/auth/dev-login",
      Json.obj("name" -> name.asJson, "email" -> email.asJson, "returnTo" -> returnTo.asJson)
    )
  def logout(): Future[String] = post[Json]("/auth/logout").map(_.hcursor.get[String]("redirect").getOrElse("/"))
  def updateMe(r: UpdateMeReq): Future[MeDto] = patch[MeDto]("/api/me", r.asJson)

  /** アイコンを保存する（画像そのものを送る）・消す. */
  def uploadAvatar(image: dom.Blob): Future[MeDto] =
    putRaw[MeDto]("/api/me/avatar", image, Some(image.`type`))
  def deleteAvatar(): Future[MeDto] = request(dom.HttpMethod.DELETE, "/api/me/avatar").map(as[MeDto])

  // ---------------------------------------------------------------- ネットワーク

  def networks(): Future[List[NetworkDto]] = get[List[NetworkDto]]("/api/networks")
  def network(id: UUID): Future[NetworkDetailDto] = get[NetworkDetailDto](s"/api/networks/$id")
  def createNetwork(r: NetworkReq): Future[NetworkDto] = post[NetworkDto]("/api/networks", r.asJson)
  def updateNetwork(id: UUID, r: NetworkReq): Future[Unit] = patchUnit(s"/api/networks/$id", r.asJson)
  def deleteNetwork(id: UUID): Future[Unit] = delete(s"/api/networks/$id")
  def addMember(id: UUID, r: MemberReq): Future[Unit] = postUnit(s"/api/networks/$id/members", r.asJson)
  def setRole(id: UUID, user: UUID, role: String): Future[Unit] =
    patchUnit(s"/api/networks/$id/members/$user", RoleReq(role).asJson)
  def removeMember(id: UUID, user: UUID): Future[Unit] = delete(s"/api/networks/$id/members/$user")
  def joinNetwork(id: UUID, device: UUID): Future[Unit] = postUnit(s"/api/networks/$id/devices", JoinReq(device).asJson)

  /** 自分がメンバーに加えられたことの知らせ（まだ既読にしていないもの）. */
  def memberNotices(): Future[List[MemberNoticeDto]] = get[List[MemberNoticeDto]]("/api/member-notices")
  def readMemberNotice(id: UUID): Future[Unit] = postUnit(s"/api/member-notices/$id/read", Json.obj())
  def leaveNetwork(id: UUID, device: UUID): Future[Unit] = delete(s"/api/networks/$id/devices/$device")
  def setAddress(id: UUID, device: UUID, address: String): Future[Unit] =
    putUnit(s"/api/networks/$id/devices/$device/address", AddressReq(address).asJson)

  // ---------------------------------------------------------------- 端末

  def devices(): Future[List[DeviceDto]] = get[List[DeviceDto]]("/api/devices")
  def renameDevice(id: UUID, name: String): Future[Unit] = patchUnit(s"/api/devices/$id", RenameReq(name).asJson)
  def deleteDevice(id: UUID): Future[Unit] = delete(s"/api/devices/$id")

  /** 自分の名前で端末が承認されたことの知らせ（まだ既読にしていないもの）. */
  def deviceNotices(): Future[List[DeviceNoticeDto]] = get[List[DeviceNoticeDto]]("/api/device-notices")
  def readDeviceNotice(id: UUID): Future[Unit] = postUnit(s"/api/device-notices/$id/read", Json.obj())

  /** 承認を待っている登録の申し込み（端末に出たコードで）. */
  def deviceAuth(code: String): Future[DeviceAuthDto] =
    post[DeviceAuthDto]("/api/device/auth", Json.obj("userCode" -> code.asJson))
  def approveDevice(r: ApproveReq): Future[Json] = post[Json]("/api/device/approve", r.asJson)

  // ---------------------------------------------------------------- サーバー全体の管理

  def adminUsers(): Future[List[AdminUserDto]] = get[List[AdminUserDto]]("/api/admin/users")
  def setUserDisabled(id: UUID, disabled: Boolean): Future[Unit] =
    postUnit(s"/api/admin/users/$id/${if (disabled) "disable" else "enable"}", Json.obj())
}
