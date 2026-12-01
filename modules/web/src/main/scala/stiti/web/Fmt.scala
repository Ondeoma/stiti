package stiti.web

import scala.scalajs.js

/** 表示の書式. */
object Fmt {
  private def pad(n: Double, w: Int = 2): String = { val s = n.toInt.toString; "0" * math.max(0, w - s.length) + s }

  /** 日時（ISO 8601）をこの端末の時刻で（2026-11-17 09:08）. */
  def dateTime(iso: String): String = {
    val d = new js.Date(iso)
    if (d.getTime().isNaN) iso
    else
      s"${d.getFullYear().toInt}-${pad(d.getMonth() + 1)}-${pad(d.getDate())} ${pad(d.getHours())}:${pad(d.getMinutes())}"
  }

  def time(iso: String): String = {
    val d = new js.Date(iso); s"${pad(d.getHours())}:${pad(d.getMinutes())}:${pad(d.getSeconds())}"
  }

  /** 「3分前」など. */
  def ago(iso: String): String = {
    val diff = (js.Date.now() - js.Date.parse(iso)) / 1000
    if (diff < 60) "たった今"
    else if (diff < 3600) s"${(diff / 60).toInt}分前"
    else if (diff < 86400) s"${(diff / 3600).toInt}時間前"
    else if (diff < 86400 * 30) s"${(diff / 86400).toInt}日前"
    else dateTime(iso).take(10)
  }

  /** OS の表示名. */
  def os(s: String): String = s match {
    case "macos" => "macOS"
    case "linux" => "Linux"
    case "windows" => "Windows"
    case "ios" => "iOS"
    case "android" => "Android"
    case "" => "—"
    case x => x
  }

  /** 状態の文言（色だけに頼らないよう、印と言葉で出す）. */
  def seen(online: Boolean, last: Option[String]): String =
    if (online) "● オンライン"
    else last.fold("○ 一度も接続していません")(l => s"○ オフライン（${ago(l)}に接続）")

  /** 状態の詳しい説明（title に出す）. */
  def seenTitle(online: Boolean, last: Option[String]): String =
    last.fold("まだ一度もサーバーにつないでいません")(l => s"最後にサーバーとやりとりした日時: ${dateTime(l)}")

  /** 公開鍵の指紋（先頭 8 文字. 端末のアプリと同じ長さで見比べられるように）. */
  def fingerprint(key: String): String = key.take(8)

  /** 期限までの残り（「あと 8 分」. 切れていれば None）. */
  def remaining(iso: String): Option[String] = {
    val sec = ((js.Date.parse(iso) - js.Date.now()) / 1000).toLong
    if (sec <= 0) None else if (sec < 60) Some(s"あと ${sec} 秒") else Some(s"あと ${(sec + 59) / 60} 分")
  }

  /** CIDR の、端末に割り当てられる範囲（例 100.80.1.1〜100.80.1.254）. 読めなければ空. */
  def assignable(cidr: String): String = cidr.split("/") match {
    case Array(ip, p) if p.forall(_.isDigit) && p.nonEmpty =>
      val parts = ip.split("\\.").flatMap(_.toIntOption)
      if (parts.length != 4) ""
      else {
        val base = parts.foldLeft(0L)((a, n) => a * 256 + n)
        val size = 1L << (32 - p.toInt)
        def str(v: Long) = List(24, 16, 8, 0).map(sh => (v >> sh) & 255).mkString(".")
        s"${str(base + 1)}〜${str(base + size - 2)}"
      }
    case _ => ""
  }
}
