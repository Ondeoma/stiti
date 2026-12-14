package stiti.shared

import io.circe.*
import io.circe.derivation.{Configuration, ConfiguredCodec, ConfiguredDecoder}

import java.util.UUID

// バックエンド(JVM)と画面(Scala.js)の両方で使う API の型。
// 日時は ISO 8601 の UTC の文字列（2026-11-15T01:00:00Z）. 画面(Scala.js)で java.time を使わないため、文字列で持つ。

/** 省いた項目は既定の値にする（API・MCP から必要な項目だけ送れるように）. */
given Configuration = Configuration.default.withDefaults

/**
 * 中と外で名前が違う項目. 中では deviceKey（端末の鍵）と呼ぶが、JSON では動いている端末・画面との互換のため nodeKey のまま読み書きする.
 * deviceKey を持つ型は、derives の代わりにこの設定で Codec を作る.
 */
object WireNames {
  val config: Configuration = Configuration.default.withDefaults.withTransformMemberNames {
    case "deviceKey" => "nodeKey"
    case n => n
  }
}

final case class ClientConfigDto(devLogin: Boolean, oidc: Boolean, version: String)
  derives Encoder.AsObject, ConfiguredDecoder

final case class UserBrief(id: UUID, name: String, email: Option[String], avatarUrl: Option[String])
  derives Encoder.AsObject, Decoder

/**
 * avatarUploaded は、自分で保存したアイコンがあるか（なければ avatarUrl は IdP の画像）.
 * appNames は sbirds のアプリの表示名（slug → 名前. 自身は "_self"）. Cookie のセッションで /api/me を読んだときだけ入る.
 * admin は、サーバー全体の管理者（ADMIN_SUBS. 利用者を無効にできる）か.
 */
final case class MeDto(id: UUID,
                       name: String,
                       email: Option[String],
                       avatarUrl: Option[String],
                       timezone: String,
                       avatarUploaded: Boolean,
                       appNames: Map[String, String] = Map.empty,
                       admin: Boolean = false)
  derives Encoder.AsObject, ConfiguredDecoder {
  def brief: UserBrief = UserBrief(id, name, email, avatarUrl)
}

/** 保存できるアイコン（画像の種類と大きさの上限）. SVG はスクリプトを含められるので受け付けない. */
object AvatarImage {
  val MaxBytes = 1024 * 1024

  /** 先頭のバイトから画像の種類を決める（PNG・JPEG・GIF・WebP 以外は None）. */
  def detect(b: Array[Byte]): Option[String] = {
    def at(i: Int, xs: Int*): Boolean = b.length >= i + xs.size &&
      xs.zipWithIndex.forall((x, j) => (b(i + j) & 0xff) == x)
    if (at(0, 0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a)) Some("image/png")
    else if (at(0, 0xff, 0xd8, 0xff)) Some("image/jpeg")
    else if (at(0, 0x47, 0x49, 0x46, 0x38)) Some("image/gif")
    else if (at(0, 0x52, 0x49, 0x46, 0x46) && at(8, 0x57, 0x45, 0x42, 0x50)) Some("image/webp")
    else None
  }
}

final case class UpdateMeReq(name: Option[String], timezone: Option[String]) derives Encoder.AsObject, Decoder

// ------------------------------------------------------------------ ネットワーク

/** ネットワークでの役割. owner は管理（メンバー・端末・仮想 IP）, member は自分の端末を入れられる. */
object NetRole {
  val Owner = "owner"
  val Member = "member"
  val all: List[String] = List(Owner, Member)
  def label(r: String): String = if (r == Owner) "管理者" else "メンバー"
}

/** 一覧の 1 行. role は自分の役割. myDevices は自分の端末のうち入っている数. */
final case class NetworkDto(id: UUID,
                            name: String,
                            cidr: String,
                            role: String,
                            members: Int,
                            devices: Int,
                            online: Int,
                            myDevices: Int,
                            createdAt: String) derives Encoder.AsObject, Decoder

/** 作成・変更. cidr を省くと空いている 100.80.<n>.0/24 を選ぶ（変更では、端末がいる間は変えられない）. */
final case class NetworkReq(name: String, cidr: Option[String] = None) derives Encoder.AsObject, ConfiguredDecoder

final case class MemberDto(user: UserBrief, role: String, addedAt: String) derives Encoder.AsObject, Decoder

/** メンバーの追加（メールアドレスか ユーザーの ID）. */
final case class MemberReq(user: String, role: String = NetRole.Member) derives Encoder.AsObject, ConfiguredDecoder

final case class RoleReq(role: String) derives Encoder.AsObject, Decoder

/** ネットワークの中の端末. address は仮想 IP（固定）. */
final case class NetDeviceDto(id: UUID,
                              name: String,
                              os: String,
                              owner: UserBrief,
                              address: String,
                              online: Boolean,
                              lastSeen: Option[String]) derives Encoder.AsObject, Decoder

final case class NetworkDetailDto(network: NetworkDto,
                                  members: List[MemberDto],
                                  devices: List[NetDeviceDto]) derives Encoder.AsObject, Decoder

/** 仮想 IP の変更（owner だけ）. */
final case class AddressReq(address: String) derives Encoder.AsObject, Decoder

/** 端末をネットワークに入れる（自分の端末を、自分がメンバーのネットワークに）. */
final case class JoinReq(deviceId: UUID) derives Encoder.AsObject, Decoder

// ------------------------------------------------------------------ 端末

/** 自分の端末. networks は入っているネットワーク（ID・名前・仮想 IP）. */
final case class DeviceNetDto(id: UUID, name: String, address: String) derives Encoder.AsObject, Decoder

final case class DeviceDto(id: UUID,
                           name: String,
                           os: String,
                           deviceKey: String,
                           online: Boolean,
                           lastSeen: Option[String],
                           createdAt: String,
                           networks: List[DeviceNetDto])

object DeviceDto {
  given Codec.AsObject[DeviceDto] = ConfiguredCodec.derived(using WireNames.config)
}

final case class RenameReq(name: String) derives Encoder.AsObject, Decoder

/**
 * 自分の名前で端末が承認されたことの知らせ（まだ既読にしていないもの）. 名前・OS・申し込んだ IP（clientIp）は承認したときの値.
 * deviceId は、端末がもう外されていれば None.
 */
final case class DeviceNoticeDto(id: UUID,
                                 deviceId: Option[UUID],
                                 name: String,
                                 os: String,
                                 clientIp: Option[String],
                                 approvedAt: String) derives Encoder.AsObject, Decoder

/**
 * 承認の画面で見せる、登録の申し込み. clientIp は申し込んだ IP（自分が始めたものかを確かめる手がかり）.
 * sameNetwork は、申し込んだ IP と承認する人の IP が同じか（IPv6 は /64 で比べる）. 違えば、他人の申し込みの疑いがある.
 */
final case class DeviceAuthDto(userCode: String,
                               name: String,
                               os: String,
                               deviceKey: String,
                               clientIp: Option[String],
                               requestedAt: String,
                               expiresAt: String,
                               sameNetwork: Boolean = false)

object DeviceAuthDto {
  given Codec.AsObject[DeviceAuthDto] = ConfiguredCodec.derived(using WireNames.config)
}

/** 端末の登録の申し込み（端末から. ログインなしで呼べる）. deviceKey は WireGuard の公開鍵（base64）. */
final case class DeviceStartReq(name: String = "", os: String = "", deviceKey: String = "")

object DeviceStartReq {
  given Codec.AsObject[DeviceStartReq] = ConfiguredCodec.derived(using WireNames.config)
}

/** 端末がトークンを受け取る（申し込みで受け取った deviceCode で）. */
final case class DeviceTokenReq(deviceCode: String = "") derives Encoder.AsObject, ConfiguredDecoder

/** 確認用のコードで、承認を待っている申し込みを見る. */
final case class UserCodeReq(userCode: String = "") derives Encoder.AsObject, ConfiguredDecoder

/** 端末の鍵を替える（端末のトークンで）. */
final case class DeviceKeyReq(deviceKey: String = "")

object DeviceKeyReq {
  given Codec.AsObject[DeviceKeyReq] = ConfiguredCodec.derived(using WireNames.config)
}

/** 承認. networks は入れるネットワーク（自分がメンバーのもの）. name を省くと端末が名乗った名前. */
final case class ApproveReq(userCode: String, networks: List[UUID] = Nil, name: Option[String] = None)
  derives Encoder.AsObject, ConfiguredDecoder

/** 端末の名前の決まり（1〜63 文字. 制御文字を含めない）. */
object DeviceName {
  def check(s: String): Either[String, String] = {
    val t = s.trim
    Either.cond(
      // 制御文字と、書く向きを変える文字・幅のない文字（見せかけを変えられる）は入れさせない
      t.nonEmpty && t.length <= 63 && !t.exists(c => c.isControl || Character.getType(c) == Character.FORMAT),
      t,
      "端末の名前は 1〜63 文字で、制御文字を含めないでください"
    )
  }
}

// ------------------------------------------------------------------ API トークン

/** API トークン. scope は read（参照だけ）か write（変更も）. 日時は UTC の ISO 8601. */
object TokenScope {
  val Read = "read"
  val Write = "write"
  val all: List[String] = List(Read, Write)
  def label(s: String): String = if (s == Write) "読み書き" else "参照のみ"
}

final case class ApiTokenDto(id: UUID,
                             name: String,
                             prefix: String,
                             scope: String,
                             createdAt: String,
                             expiresAt: Option[String],
                             lastUsedAt: Option[String]) derives Encoder.AsObject, Decoder

final case class ApiTokenReq(name: String, scope: String, expiresInDays: Option[Int]) derives Encoder.AsObject, Decoder

/** 作ったときだけ token（秘密の値）を返す. */
final case class ApiTokenCreated(info: ApiTokenDto, token: String) derives Encoder.AsObject, Decoder

// ------------------------------------------------------------------ サーバー全体の管理

/** 管理者の画面の利用者. devices は登録している端末の数. */
final case class AdminUserDto(id: UUID,
                              name: String,
                              email: Option[String],
                              disabled: Boolean,
                              idpRevoked: Boolean,
                              lastLoginAt: Option[String],
                              devices: Int) derives Encoder.AsObject, Decoder
