package stiti.store

import io.github.ondeoma.scalactive.components.ComponentManager.*
import org.scalajs.dom
import scala.scalajs.js
import stiti.tauri.Tauri
import stiti.tauri.Tauri.given

/** 相手. route は none / direct / relay. handshakeSecs は最後のハンドシェイクからの秒数（まだなら -1） */
case class PeerRow(
    deviceId: String,
    name: String,
    user: String,
    os: String,
    address: String,
    online: Boolean,
    route: String,
    endpoint: String,
    handshakeSecs: Double,
    txBytes: Double,
    rxBytes: Double,
    lastSeen: String
) {
  def key: String = s"$deviceId/$address"
}

/** ネットワーク. enabled は使うと決めているか、active は実際に使っているか */
case class NetRow(
    id: String,
    name: String,
    cidr: String,
    address: String,
    enabled: Boolean,
    active: Boolean,
    reason: String,
    interface: String,
    peers: List[PeerRow]
)

/** サーバー. state は pending / stopped / connecting / connected / failed */
case class ServerRow(
    url: String,
    name: String,
    state: String,
    message: String,
    deviceName: String,
    user: String,
    verifyUrl: String,
    userCode: String,
    /** 承認の URL がサーバーと違うオリジンのときの警告（そのときは自動で開かない） */
    verifyWarning: String,
    /** ログインし直しなどがうまくいかなかった理由 */
    loginError: String,
    /** 平文の http を許しているか（試験用） */
    insecure: Boolean,
    /** 端末の鍵の公開鍵（base64） */
    deviceKey: String,
    endpoints: List[String],
    networks: List[NetRow]
) {
  def title: String = if (name.nonEmpty) name else url
  /** 公開鍵の指紋（先頭 8 文字. 管理画面と同じ） */
  def fingerprint: String = deviceKey.take(8)
  def registered: Boolean = state != "pending"
}

/** 知らせ. error は赤く、長めに残す */
case class ToastRow(id: Int, msg: String, error: Boolean)

/** 確かめる画面（モーダル）. WKWebView では window.confirm が出ないことがあるので、画面の中に出す */
case class ConfirmRow(title: String, body: String, ok: String, danger: Boolean, action: () => Unit)

object Store {
  val up: RV[Boolean] = RV(true)
  val version: RV[String] = RV("")
  val servers: RV[List[ServerRow]] = RV(Nil)
  /** デーモンにつながらないときの理由（つながっていれば空） */
  val daemonError: RV[String] = RV("")
  /** デーモン全体の知らせ（状態ファイルが壊れていた、など） */
  val notice: RV[String] = RV("")
  /** この機械の OS（macos / linux / windows） */
  val os: RV[String] = RV("")
  /** 鍵の自動の取り替えの間隔（日. 空なら切） */
  val autoRotate: RV[String] = RV("")
  /** 全体で足した、受け入れる範囲 */
  val allowedCidrs: RV[List[String]] = RV(Nil)
  val toasts: RV[List[ToastRow]] = RV(Nil)
  /** 出している確かめ（0 か 1 つ） */
  val confirm: RV[List[ConfirmRow]] = RV(Nil)
  /** 送った量・受け取った量を開いている相手 */
  val expanded: RV[Set[String]] = RV(Set.empty)
  /** 「…」メニューを開いているサーバー */
  val menus: RV[Set[String]] = RV(Set.empty)
  private var toastId = 0

  def toast(msg: String, error: Boolean = false): Unit = {
    toastId += 1
    val t = ToastRow(toastId, msg, error)
    toasts := (toasts.v :+ t).takeRight(5)
    dom.window.setTimeout(() => closeToast(t.id), if (error) 12000 else 4000)
  }

  def closeToast(id: Int): Unit = toasts := toasts.v.filterNot(_.id == id)

  def error(e: Throwable): Unit = toast(Tauri.errorMessage(e), error = true)

  private def str(v: js.Dynamic): String =
    if (js.isUndefined(v) || v == null) "" else v.toString

  private def num(v: js.Dynamic, default: Double): Double =
    if (js.isUndefined(v) || v == null) default else v.asInstanceOf[Double]

  private def list(v: js.Dynamic): List[js.Dynamic] =
    if (js.isUndefined(v) || v == null) Nil else v.asInstanceOf[js.Array[js.Dynamic]].toList

  private def bool(v: js.Dynamic): Boolean = !js.isUndefined(v) && v != null && v.asInstanceOf[Boolean]

  private def peer(p: js.Dynamic): PeerRow =
    PeerRow(
      str(p.deviceId),
      str(p.name),
      str(p.user),
      str(p.os),
      str(p.address),
      bool(p.online),
      str(p.route),
      str(p.endpoint),
      num(p.handshakeSecs, -1),
      num(p.txBytes, 0),
      num(p.rxBytes, 0),
      str(p.lastSeen)
    )

  /** デーモンの status（ローカルの API の JSON）を映す */
  def applyStatus(s: js.Dynamic): Unit = {
    up := bool(s.up)
    version := str(s.version)
    notice := str(s.message)
    autoRotate := (if (js.isUndefined(s.autoRotateDays) || s.autoRotateDays == null) "" else str(s.autoRotateDays))
    allowedCidrs := list(s.allowedCidrs).map(_.toString)
    servers := list(s.servers).map { v =>
      ServerRow(
        str(v.url),
        str(v.name),
        str(v.state),
        str(v.message),
        str(v.deviceName),
        str(v.user),
        str(v.verifyUrl),
        str(v.userCode),
        str(v.verifyUrlWarning),
        str(v.loginError),
        bool(v.allowInsecureHttp),
        str(v.nodeKey),
        list(v.endpoints).map(_.toString),
        list(v.networks).map { n =>
          NetRow(
            str(n.id),
            str(n.name),
            str(n.cidr),
            str(n.address),
            bool(n.enabled),
            bool(n.active),
            str(n.reason),
            str(n.interface),
            // オンラインの相手から並べる
            list(n.peers).map(peer).sortBy(p => (!p.online, p.name))
          )
        }
      )
    }
  }

  def init(): Unit = if (Tauri.available) {
    Tauri.listen[js.Dynamic]("status") { s =>
      daemonError := ""
      applyStatus(s)
    }
    Tauri.listen[String]("daemon_error")(e => daemonError := e)
    Tauri.invoke[js.Dynamic]("app_info").foreach(i => os := str(i.os))
    Tauri.invoke[js.Dynamic]("status").onComplete {
      case scala.util.Success(s) => applyStatus(s)
      case scala.util.Failure(e) => daemonError := Tauri.errorMessage(e)
    }
  } else daemonError := "Tauri の外で開いています（画面だけの確認）。"

  /** コマンドを呼び、失敗は知らせる. 応答の status はすぐに映す */
  def run(cmd: String, args: js.Object, done: js.Dynamic => Unit = _ => ()): Unit =
    Tauri.invoke[js.Dynamic](cmd, args).onComplete {
      case scala.util.Success(r) =>
        if (!js.isUndefined(r) && r != null && !js.isUndefined(r.status) && r.status != null) applyStatus(r.status)
        done(r)
      case scala.util.Failure(e) => error(e)
    }

  // ---- 確かめる画面 ----

  def ask(title: String, body: String, ok: String, danger: Boolean)(action: => Unit): Unit =
    confirm := List(ConfirmRow(title, body, ok, danger, () => action))

  def answer(yes: Boolean): Unit = {
    val c = confirm.v
    confirm := Nil
    if (yes) c.foreach(_.action())
  }

  // ---- 操作 ----

  def setUp(on: Boolean): Unit = run(if (on) "up" else "down", js.Dynamic.literal())

  def setNetwork(server: String, id: String, on: Boolean): Unit =
    run("set_network", js.Dynamic.literal(server = server, id = id, enabled = on))

  def logout(sv: ServerRow): Unit = {
    val ips = sv.networks.filter(_.active).map(_.address)
    val ipText = if (ips.isEmpty) "" else s"仮想 IP（${ips.mkString("・")}）を手放し、"
    ask(
      "このサーバーから外す",
      s"${sv.title}から、この端末を外しますか？${ipText}もう一度使うには、ログインと承認をやり直す必要があります。",
      "外す（端末を削除）",
      danger = true
    ) {
      menus := Set.empty
      run("logout", js.Dynamic.literal(server = sv.url))
    }
  }

  def rotateKey(sv: ServerRow): Unit =
    ask(
      "端末の鍵を取り替える",
      s"${sv.title}の端末の鍵を取り替えますか？新しい鍵をサーバーに送り、つなぎ直します。少しのあいだ通信が止まります。",
      "取り替える",
      danger = false
    ) {
      menus := Set.empty
      run("rotate_key", js.Dynamic.literal(server = sv.url), _ => toast("端末の鍵を取り替えました。"))
    }

  /** 登録を始める. 承認の URL がサーバーと同じオリジンのときだけ、自動でブラウザを開く */
  def login(url: String): Unit =
    run("login", js.Dynamic.literal(url = normalizeUrl(url)), r => {
      val u = str(r.verifyUrl)
      val warning = str(r.verifyUrlWarning)
      if (warning.nonEmpty) toast(warning, error = true)
      else if (u.nonEmpty) {
        openUrl(u)
        toast(s"ブラウザで承認してください（コード ${str(r.userCode)}）。")
      }
    })

  /** スキームがなければ https:// を足す */
  def normalizeUrl(u: String): String = {
    val t = u.trim
    if (t.contains("://")) t else s"https://$t"
  }

  def openUrl(url: String): Unit = Tauri.invoke[js.Any]("open_url", js.Dynamic.literal(url = url)).failed.foreach(error)

  def openAdmin(server: String, network: String): Unit =
    Tauri.invoke[js.Any]("open_admin", js.Dynamic.literal(server = server, network = network)).failed.foreach(error)

  def copy(text: String): Unit =
    Tauri.invoke[js.Any]("copy_text", js.Dynamic.literal(text = text)).onComplete {
      case scala.util.Success(_) => toast("コピーしました。")
      case scala.util.Failure(e) => error(e)
    }

  def toggleExpanded(key: String): Unit =
    expanded := (if (expanded.v.contains(key)) expanded.v - key else expanded.v + key)

  def toggleMenu(url: String): Unit =
    menus := (if (menus.v.contains(url)) menus.v - url else Set(url))

  /** 詳細設定を保存する（自動の取り替えの間隔・全体の受け入れる範囲） */
  def saveSettings(days: String, cidrs: String): Unit = {
    val d = days.trim
    val dv: js.Any = if (d.isEmpty || d == "0") null else d.toIntOption.getOrElse(-1)
    if (dv != null && dv.asInstanceOf[Int] <= 0) toast("日数は 1 以上の数にしてください（取り替えないときは空にします）。", error = true)
    else {
      val list = js.Array(cidrs.split("[,、\\s]+").map(_.trim).filter(_.nonEmpty)*)
      run("set_auto_rotate", js.Dynamic.literal(days = dv), _ =>
        run("allow_cidrs", js.Dynamic.literal(server = null, cidrs = list), _ => toast("詳細設定を保存しました。")))
    }
  }

  // ---- 表示 ----

  def stateLabel(s: String): String = s match {
    case "pending"    => "承認待ち"
    case "stopped"    => "無効"
    case "connecting" => "接続中"
    case "connected"  => "接続済み"
    case "failed"     => "失敗"
    case other        => other
  }

  def osLabel(os: String): String = os.toLowerCase match {
    case "macos" | "darwin" => "macOS"
    case "linux"            => "Linux"
    case "windows"          => "Windows"
    case "ios"              => "iOS"
    case "android"          => "Android"
    case ""                 => ""
    case other              => other
  }

  /** 何分前（ISO の時刻から） */
  def ago(iso: String): String = {
    val t = js.Date.parse(iso)
    if (iso.isEmpty || t.isNaN) "" else agoSecs((js.Date.now() - t) / 1000)
  }

  def agoSecs(secs: Double): String = {
    val m = (secs / 60).toInt
    if (m < 1) "1分以内" else if (m < 60) s"${m}分前" else if (m < 60 * 24) s"${m / 60}時間前" else s"${m / 60 / 24}日前"
  }

  /** 相手の今の状態（表示, クラス） */
  def peerState(p: PeerRow): (String, String) =
    if (!p.online) {
      val a = ago(p.lastSeen)
      (if (a.isEmpty) "相手がオフライン" else s"相手がオフライン（$a）", "muted")
    } else if (p.handshakeSecs < 0) ("つないでいます…", "warn-text")
    else if (p.handshakeSecs >= 180) (s"応答なし（最後の応答 ${agoSecs(p.handshakeSecs)}）", "warn-text")
    else
      p.route match {
        case "direct" => ("直接", "ok-text")
        case "relay"  => ("中継", "relay")
        case _        => ("つないでいます…", "warn-text")
      }

  val relayHelp = "UDP が通らないため、サーバー経由で送っています（速度が落ちることがあります）。"

  def bytes(n: Double): String =
    if (n < 1024) f"$n%.0f B"
    else if (n < 1024 * 1024) f"${n / 1024}%.1f KB"
    else if (n < 1024.0 * 1024 * 1024) f"${n / 1024 / 1024}%.1f MB"
    else f"${n / 1024 / 1024 / 1024}%.2f GB"

  /** ネットワークの状態を 1 つのバッジにまとめる（表示, クラス） */
  def netBadge(n: NetRow): (String, String) =
    if (!n.enabled) ("使わない", "muted")
    else if (n.active) ("使用中", "ok-text")
    else ("使えていない", "warn-text")

  /** 使えていないときに次にやること */
  def nextStep(n: NetRow): String =
    if (n.reason.contains("TUN")) "デーモン（stitid）を管理者の権限で動かしてください。"
    else if (n.reason.contains("重な")) "どちらかのネットワークを「使わない」にするか、管理者に CIDR を変えてもらってください。"
    else if (n.reason.contains("受け入れる範囲")) "「詳細設定」で受け入れる範囲を足すか、管理者に CIDR を確かめてもらってください。"
    else if (n.reason.nonEmpty) "管理者に確かめてもらってください。"
    else "少し待っても変わらなければ、デーモンのログを確かめてください。"

  /**
   * デーモンにつながらないときに次にやること（OS ごと. 表示, コピーするコマンド）.
   * 動いていてもソケットに断られた（グループ stiti に入っていない・入った後にログインし直していない）ときは、グループに入れる方法を出す
   */
  def startHelp(os: String, err: String): (String, String) =
    if (err.contains("グループ stiti")) os match {
      case "macos" =>
        ("このユーザーをグループ stiti に入れ、ログアウトしてログインし直してください（入れた後なら、ログインし直すだけです）。",
         "sudo dseditgroup -o edit -a $USER -t user stiti")
      case _ =>
        ("このユーザーをグループ stiti に入れ、ログアウトしてログインし直してください（入れた後なら、ログインし直すだけです）。",
         "sudo usermod -aG stiti $USER")
    }
    else startCommand(os)

  /** デーモンを起動する方法（OS ごと. 表示, コピーするコマンド） */
  private def startCommand(os: String): (String, String) = os match {
    case "macos"   => ("ターミナルで次のコマンドを実行してください。", "sudo launchctl kickstart -k system/jp.ondeoma.stiti")
    case "windows" => ("「サービス」で stitid を開始するか、管理者の PowerShell で次のコマンドを実行してください。", "sc.exe start stitid")
    case _         => ("ターミナルで次のコマンドを実行してください。", "sudo systemctl start stitid")
  }
}
