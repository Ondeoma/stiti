package stiti.db

import doobie.*
import doobie.implicits.*

/** 端末の SQL の部品. */
object DeviceSql {

  /** コントロールにつないでいる間は 25 秒ごとに last_seen を進めるので、90 秒より古ければつながっていないとみなす. */
  val AliveWindow: Fragment = fr"interval '90 seconds'"

  def online(d: String): Fragment =
    Fragment.const(s"($d.online and $d.last_seen > now() - ") ++ AliveWindow ++ fr0")"
}
