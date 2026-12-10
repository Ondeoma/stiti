package stiti.api

import cats.effect.*
import org.http4s.*
import sbirds.http.RateLimitConfig
import stiti.db.*
import stiti.shared.*

import java.util.UUID
import scala.concurrent.duration.*

/**
 * relayUrl は端末に配る中継の URL（wss://…/relay）, stun は STUN の宛先（host:port）.
 * serverName は端末に見せるサーバーの名前. admins はサーバー全体の管理者（IdP の sub. 開発用のログインは dev:名前）.
 */
final case class ApiConfig(cookieSecure: Boolean,
                           publicUrl: String,
                           sessionTtl: FiniteDuration = 14.days,
                           cookieName: String = "stiti_session",
                           devLogin: Boolean = false,
                           rateLimit: RateLimitConfig = RateLimitConfig(),
                           version: String = "0.1.0",
                           serverName: String = "stiti",
                           relayUrl: Option[String] = None,
                           stun: List[String] = Nil,
                           admins: Set[String] = Set.empty)

/** http(s) の URL から WebSocket の URL を作る（http → ws, https → wss. 末尾の / を除いて path を足す）. */
object WsUrl {
  def of(httpUrl: String, path: String): String =
    (if httpUrl.startsWith("https://") then "wss://" + httpUrl.stripPrefix("https://")
     else "ws://" + httpUrl.stripPrefix("http://")).stripSuffix("/") + path
}

/** HTML に埋め込む文字のエスケープ. */
object Html {
  def escape(s: String): String =
    s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;").replace("'", "&#39;")
}

/** 誰の要求か. token は API トークンで呼ばれたときの (トークンID, スコープ). */
final case class Principal(user: User, token: Option[(UUID, String)]) {
  def canWrite: Boolean = token.forall(_._2 == TokenScope.Write)
}

/** 文字列の応答（JSON 以外. circe の EntityEncoder に取られないよう明示する）. */
object TextResponse {
  def apply(status: Status, body: String, media: MediaType = MediaType.text.plain): Response[IO] =
    Response[IO](status).withEntity(body)(using EntityEncoder.stringEncoder).withContentType(headers.`Content-Type`(
      media,
      Charset.`UTF-8`
    ))
}

/** 入力の確認. */
object Check {

  /** 名前・題名（前後の空白を除いて1〜100文字）. */
  def name(v: String, what: String = "名前"): Either[String, String] =
    Either.cond(v.trim.nonEmpty && v.trim.length <= 100, v.trim, s"${what}を100文字以内で入れてください")
}
