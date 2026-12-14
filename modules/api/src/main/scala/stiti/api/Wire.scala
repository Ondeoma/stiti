package stiti.api

import io.circe.*
import io.circe.syntax.*
import stiti.db.*

/** コントロールの WebSocket のメッセージ（docs/design.md の「コントロールの WebSocket」）. */
object Wire {

  /** 受け取る 1 つのメッセージの大きさの上限（文字数）. */
  val MaxMessage: Int = 64 * 1024

  enum In {

    /** 端末が送る version は読まない（いまは版で動きを変えないため）. */
    case Hello(deviceKey: String)
    case Endpoints(endpoints: List[String])
    case Ping
    case Invalid(reason: String)
  }

  def parse(text: String): In =
    parser.parse(text).flatMap { j =>
      val c = j.hcursor
      c.get[String]("type").map {
        case "hello" =>
          c.get[String]("nodeKey").fold(_ => In.Invalid("hello に nodeKey がありません"), In.Hello(_))
        case "endpoints" =>
          c.get[List[String]]("endpoints").fold(_ => In.Invalid("endpoints が正しくありません"), In.Endpoints(_))
        case "ping" => In.Ping
        case t => In.Invalid(s"知らない type です: ${t.take(20)}")
      }
    }.getOrElse(In.Invalid("JSON として読めません"))

  /** 相手の一覧（全体を送り直す. 自分は peers に含めない）. 種類 netmap・項目 nodeKey は、動いている端末との互換のため変えない. */
  def peerMap(self: DeviceRow, nets: List[NetRow], relayUrl: Option[String], stun: List[String]): String =
    Json.obj(
      "type" -> "netmap".asJson,
      "self" -> Json.obj("deviceId" -> self.id.asJson, "name" -> self.name.asJson, "user" -> self.userName.asJson),
      "relay" -> Json.obj("url" -> relayUrl.asJson, "stun" -> stun.asJson),
      "networks" -> nets.map(n =>
        Json.obj(
          "id" -> n.id.asJson,
          "name" -> n.name.asJson,
          "cidr" -> n.cidr.asJson,
          "address" -> n.address.asJson,
          "peers" -> n.peers.map(peer).asJson
        )
      ).asJson
    ).noSpaces

  private def peer(p: PeerRow): Json = Json.obj(
    "deviceId" -> p.deviceId.asJson,
    "name" -> p.name.asJson,
    "user" -> p.user.asJson,
    "os" -> p.os.asJson,
    "nodeKey" -> p.deviceKey.asJson,
    "address" -> p.address.asJson,
    "endpoints" -> p.endpoints.asJson,
    "online" -> p.online.asJson,
    "lastSeen" -> p.lastSeen.map(_.toString).asJson
  )

  val pong: String = Json.obj("type" -> "pong".asJson).noSpaces

  def error(code: stiti.core.ErrorCode, detail: Option[String] = None): String = Json.obj(
    "type" -> "error".asJson,
    "code" -> code.code.asJson,
    "message" -> detail.fold(code.message)(d => s"${code.message}（$d）").asJson
  ).noSpaces
}
