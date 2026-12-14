package stiti.app

import sbirds.db.*
import cats.effect.*
import cats.syntax.all.*
import com.comcast.ip4s.*
import doobie.implicits.*
import org.http4s.*
import org.http4s.ember.client.EmberClientBuilder
import org.http4s.ember.server.EmberServerBuilder
import stiti.api.*
import sbirds.auth.{IdpDirectory, OidcClient, OidcConfig}
import stiti.db.*
import sbirds.observe.{HttpClientTelemetry, HttpTelemetry, Log, Metrics, RumRoutes, Telemetry}
import stiti.core.ErrorCode
import sbirds.http.{Errors, Health, JdkWebSocket, SecurityHeaders, Spa, UserEventRoutes, UserReconciler}

import scala.concurrent.duration.*

final case class AppConfig(port: Int,
                           db: DbConfig,
                           oidc: Option[OidcConfig],
                           api: ApiConfig,
                           staticDir: Option[String],
                           bindHost: Host,
                           roles: Set[Role],
                           stunPort: Port,
                           stunBind: Option[Host],
                           relayRate: Long,
                           reauthDays: Int,
                           cluster: Option[ClusterConfig] = None)

object Main extends IOApp.Simple {

  // ログにトレースの ID・操作したユーザーを載せるため、IOLocal の文脈を Java のライブラリから見えるようにする
  // （IORuntime を作る前に設定する必要がある. オブジェクトの初期化は main より先に動く）
  Telemetry.prepare()

  private val version =
    Option(getClass.getPackage.getImplementationVersion).orElse(sys.env.get("APP_VERSION")).getOrElse("dev")

  private given org.typelevel.log4cats.LoggerFactory[IO] = org.typelevel.log4cats.slf4j.Slf4jFactory.create[IO]

  def run: IO[Unit] =
    for {
      cfg <- Config.load
      n <- Database.migrateWithRetry(cfg.db, notReady = ErrorCode.DatabaseNotReady)
      _ <- Log.println(s"[stiti] database migrated ($n migration(s) applied)")
      _ <- (for {
        _ <- Telemetry.resource("stiti", version, runtime)
        xa <- Database.transactor(cfg.db)
        _ <- gauges(xa)
        http <- EmberClientBuilder.default[IO].withTimeout(30.seconds).build.map(HttpClientTelemetry(_))
        oidc <- Resource.eval(cfg.oidc.traverse(OidcClient.create(_, http)))
        users = new UserStore(xa, cfg.reauthDays)
        devices = new DeviceStore(xa, cfg.reauthDays)
        networks = new NetworkStore(xa)
        sess = new SessionAuth(users, cfg.api)
        auth = new DeviceAuth(devices)
        _ <- Resource.eval(IO.whenA(
          oidc.isEmpty
        )(Log.println("[stiti] WARNING: OIDC が未設定です。開発用のログイン（DEV_LOGIN）を使います。本番では使わないでください")))
        _ <- Resource.eval(IO.whenA(cfg.api.admins.isEmpty)(
          Log.println("[stiti] WARNING: ADMIN_SUBS が未設定です。利用をやめた人を無効にする管理者がいません")
        ))
        // OIDC の設定の誤り（issuer の URL など）は起動時に知らせる（IdP が止まっていても起動はする）
        _ <- Resource.eval(oidc.traverse_(_.discover.attempt.flatMap {
          case Right(m) => Log.println(s"[stiti] OIDC: ${m.issuer}")
          case Left(e) => Log.println(
              s"[stiti] WARNING: OIDC の discovery に失敗しました（${e.getMessage}）。ログインのときにもう一度試します"
            )
        }))
        // 相手の一覧の変更は、つないでいるノードすべてに配る（PostgreSQL の LISTEN/NOTIFY）
        bus <- PeerMapBus.pg(new PgBus(cfg.db, xa, ErrorCode.PeerMapHandlerFailed, ErrorCode.PeerMapListenFailed))
        control <- Resource.eval(ControlRoutes.create(devices, auth, bus, cfg.api))
        // 複数台の構成では、中継どうしでつなぐ（ほかのノードにつないでいる端末へも運ぶ）
        cluster = cfg.cluster.map(c =>
          new Cluster(
            c,
            new ClusterStore(xa),
            ErrorCode.ClusterHeartbeatFailed,
            ErrorCode.ClusterLeaveFailed,
            ErrorCode.ClusterRefreshFailed
          )
        )
        mesh <- cfg.cluster.traverse(c => JdkWebSocket.client().flatMap(RelayMesh.resource(c, _)))
        _ <- mesh.traverse_(m =>
          Metrics.gauge("stiti.relay.mesh.links", "つないでいるほかのノードの中継の数", 30.seconds)(m.linked.map(_.toLong))
        )
        relay <- Resource.eval(RelayRoutes.create(devices, auth, bus, cfg.relayRate, mesh))
        _ <- Metrics.gauge("stiti.control.connections", "このノードのコントロールにつないでいる端末の数", 30.seconds)(
          control.connected.map(_.toLong)
        )
        _ <- Metrics.gauge("stiti.relay.connections", "このノードの中継につないでいる端末の数", 30.seconds)(
          relay.connected.map(_.toLong)
        )
        // 定期処理を複数台のうち1ノードだけで動かすリース（ノードの名前は NODE_ID か、ホスト名と乱数）
        lock = new JobLock(xa, cfg.cluster.fold(sbirds.http.Env.nodeId)(_.nodeId))
        _ <- purgeLoop(users, lock).background
        _ <- offlineLoop(devices, bus, lock).background
        // IdP（sruru）で使えなくなった利用者を止める・戻す（知らせの受け口と、取りこぼしの保険の 1 日 1 回の照らし合わせ. OIDC を使うときだけ）
        idpEvents = new IdpUserEvents(users, devices, bus)
        coord = cfg.roles.contains(Role.Coord)
        _ <- IO.whenA(coord)(UserReconciler.optional(oidc, http, lock, idpEvents)(users.idpSubs)).background
        _ <- if cfg.roles.contains(Role.Stun) then
          StunServer.run(cfg.stunBind, cfg.stunPort).evalMap(a => Log.println(s"[stiti] STUN listening on udp $a"))
        else Resource.unit[IO]
        web <- Resource.eval(cfg.staticDir.traverse(spa(_, sess.appNames, cfg.oidc.map(_.issuer))))
        rest =
          (if coord then
             ApiRoutes(
               oidc,
               users,
               sess,
               cfg.api,
               new NetworkRoutes(networks, devices, users, bus, new IdpDirectory(http, cfg.oidc), sess).routes <+>
                 new DeviceRoutes(devices, networks, auth, bus, sess, cfg.api).routes <+>
                 new AdminRoutes(users, devices, bus, sess, cfg.api).routes
             ) <+> web.getOrElse(HttpRoutes.empty[IO])
           else HttpRoutes.empty[IO]) <+> Health.routes(Database.ping(xa)) <+> RumRoutes.routes
        // IdP（sruru）からの知らせの受け口. 回数の制限（/auth/… はログインの枠で数える）の外に置く
        // （sruru はまとめて止めた人の分を 1 つの IP から続けて送るため. 署名で確かめる）
        userEvents = if coord then UserEventRoutes.optional(oidc, idpEvents) else HttpRoutes.empty[IO]
        // WebSocket をつなぐ回数の枠（サーバーの中で 1 つだけ作る）
        wsCounter = sbirds.http.RateLimit.counter(600).toList
        traced <- HttpTelemetry.middleware(
          List("/api", "/auth"),
          sbirds.http.RateLimit.clientIp(_, cfg.api.rateLimit.trustedProxies)
        )
        _ <- EmberServerBuilder.default[IO]
          .withHost(cfg.bindHost)
          .withPort(Port.fromInt(cfg.port).getOrElse(port"8080"))
          .withShutdownTimeout(2.seconds)
          // WebSocket（コントロール・中継）は長くつなぐので、待ち時間で切らない（端末が 25 秒ごとに送る）
          .withIdleTimeout(Duration.Inf)
          // 中継は小さなパケットを 1 つずつ運ぶので、Nagle を切る（溜め込みと遅延 ACK で数十ミリ秒遅れるため）
          .withAdditionalSocketOptions(List(fs2.io.net.SocketOption.noDelay(true)))
          // 1 つのメッセージの上限（中継のフレームは 2KB、コントロールは 64KB まで読む）
          .withMaxWebSocketMessageSize(64 * 1024)
          .withHttpWebSocketApp { wsb =>
            // WebSocket（コントロール・中継）をつなぐ回数も、IP ごとに数える（偽のトークンで DB を引かせ続けない）.
            // 1 つの NAT の後ろに端末が多くても困らないよう、ほかの枠より緩い専用の枠（1 分に 600 回）で数える
            val ws = sbirds.http.RateLimit.standard(
              (if coord then control.routes(wsb) else HttpRoutes.empty[IO]) <+>
                (if cfg.roles.contains(Role.Relay) then relay.routes(wsb) else HttpRoutes.empty[IO]),
              cfg.api.rateLimit,
              ErrorCode.TooManyRequests
            )(b => {
              case sbirds.http.RateLimit.Path("relay" :: Nil) | sbirds.http.RateLimit.Path("relay" :: "mesh" :: Nil) |
                  sbirds.http.RateLimit.Path("api" :: "control" :: Nil) =>
                wsCounter
            })
            // セキュリティのヘッダーは、見つからない 404・内部エラーの 500 にも付ける
            SecurityHeaders.app(SecurityHeaders.Policy(hsts = SecurityHeaders.hsts(cfg.api.cookieSecure)))(
              Errors.handle(traced((userEvents <+> ws <+> rest).orNotFound), ErrorCode.Unexpected)
            )
          }
          .build
        // HTTP のサーバーが待ち受けを始めてから、ノードとして登録する（ほかのノードがつないでくるため）.
        // 止めるときは逆順: ハートビートを止める → 登録を消す → サーバーを止める
        _ <- Resource.onFinalize(cluster.traverse_(_.leave) *> mesh.traverse_(_.stop))
        _ <- (cluster, mesh).tupled.traverse_((c, m) => c.loop((_, now) => m.sync(now)).background)
        _ <- Resource.eval(Log.println(
          s"[stiti] listening on :${cfg.port} (${cfg.api.publicUrl}, roles ${cfg.roles.map(_.toString.toLowerCase).mkString(",")})"
        ))
      } yield ()).useForever
    } yield ()

  /** つながっていないのに online のままの端末（ノードが落ちたときなど）を、30 秒ごとにオフラインにする（複数台の構成では1ノードだけが動く）. */
  private def offlineLoop(devices: DeviceStore, bus: PeerMapBus, lock: JobLock): IO[Unit] =
    Periodic.run(30.seconds, 30.seconds, ErrorCode.OfflineSweepFailed)(
      lock.exclusive("offline", 25.seconds)(devices.sweepOffline.flatMap(bus.publish))
    ).void

  /** DB から定期的に読むメトリクス（skorimako のダッシュボード・アラート用）. */
  private def gauges(xa: doobie.Transactor[IO]): Resource[IO, Unit] = {
    def q(sqlText: doobie.Fragment): IO[Long] = sqlText.query[Long].unique.transact(xa)
    List(
      Metrics.gauge("stiti.users.total", "有効なユーザーの数")(q(fr"select count(*) from app_user where" ++
        UserCols.usable("app_user"))),
      Metrics.gauge("stiti.networks.total", "ネットワークの数")(q(sql"select count(*) from network")),
      Metrics.gauge("stiti.devices.total", "登録された端末の数")(q(sql"select count(*) from device")),
      Metrics.gauge("stiti.devices.online", "つないでいる端末の数", 30.seconds)(
        q(fr"select count(*) from device d where" ++ DeviceSql.online("d"))
      )
    ).sequence_
  }

  /** 期限の切れたセッション・ログイン途中の状態・端末の登録の申し込み・失効した API トークンを消す（1時間ごと. 複数台の構成では1ノードだけが動く）. */
  private def purgeLoop(users: UserStore, lock: JobLock): IO[Unit] =
    Periodic.run(1.minute, 1.hour, ErrorCode.SessionPurgeFailed)(lock.exclusive("purge", 50.minutes)(
      IO.realTimeInstant.flatMap(users.purgeExpired).void
    )).void

  /**
   * 画面の CSP. スクリプトは自分のサイトのものと、index.html に直接書いたもの（テーマの読み込み. ハッシュで許す）だけ.
   * skorimako のブラウザの観測（RUM）が設定されていれば、その rum.js の読み込みと送信も許す（rum はそのオリジン）.
   * 画像はアイコン（IdP の画像は外部の https）のため広めにする. Service Worker・manifest は自分のサイトなので default-src で足りる.
   */
  def spaCsp(indexHtml: String, issuer: Option[String], rum: Option[String] = RumRoutes.origin): String = {
    val inline = Spa.inlineScriptHashes(indexHtml)
    // IdP が http（開発環境など）のときは、そのアイコンの画像も許す（https の画像はもとから許している）
    val idpImg = issuer.flatMap(u => scala.util.Try(java.net.URI.create(u)).toOption)
      .filter(u => u.getScheme == "http" && u.getAuthority != null).fold("")(u => s" http://${u.getAuthority}")
    (List(
      "default-src 'self'",
      ("script-src 'self'" :: inline ++ rum.toList).mkString(" "),
      "style-src 'self' 'unsafe-inline'",
      s"img-src 'self' data: blob: https:$idpImg",
      ("connect-src 'self'" :: rum.toList ++ sbirds.http.SecurityHeaders.ssoOrigin.toList).mkString(" "),
      "object-src 'none'",
      "base-uri 'self'",
      "frame-ancestors 'none'",
      "form-action 'self'"
    )).mkString("; ")
  }

  /** ビルド済みの画面の配信（画面の CSP を付ける）. 存在しないパスは index.html（SPA）. */
  private def spa(dir: String,
                  names: Request[IO] => IO[Map[String, String]],
                  issuer: Option[String]): IO[HttpRoutes[IO]] =
    Spa.indexHtml(dir).map { indexHtml =>
      val csp = spaCsp(indexHtml, issuer)
      Spa.routes(
        dir,
        Spa.firstSegment("api", "auth", "relay", "healthz"),
        notFound = Errors.respond(ErrorCode.IndexHtmlMissing),
        finish = (_, r) => r.putHeaders("Content-Security-Policy" -> csp),
        appNames = names
      )
    }
}
