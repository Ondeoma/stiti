package stiti.api

import cats.effect.*
import cats.syntax.all.*
import com.comcast.ip4s.*
import doobie.implicits.*
import io.circe.Json
import io.circe.parser.parse
import io.circe.syntax.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import org.http4s.client.Client
import org.http4s.ember.client.EmberClientBuilder
import org.http4s.ember.server.EmberServerBuilder
import org.http4s.headers.Authorization
import org.typelevel.ci.CIString
import sbirds.auth.{IdpDirectory, IdpUser, OidcConfig}
import sbirds.db.*
import stiti.core.{NodeKey, Relay, Stun}
import stiti.db.*
import stiti.shared.*

import java.net.{DatagramPacket, DatagramSocket, InetAddress, InetSocketAddress}
import java.nio.ByteBuffer
import java.util.UUID

/**
 * 端末の登録・ネットワーク・コントロールの WebSocket・中継・STUN を、本物の DB（stiti_test）と手元のサーバーで通しで確かめる.
 * DB は docker-compose.dev.yml（:54445）. TEST_DATABASE_URL で変えられる.
 * 中継は 2 台（base と、中継だけの base2）を中継どうしでつないで（RelayMesh）、ほかのノードにつないだ端末へも運べるかを確かめる.
 * base3（中継だけ）は、再起動したばかりのノードのように自分から base にだけつなぎ、base からはつなぎ返さない（片向きの接続で両向きに運べるか）.
 */
class FlowSpec extends munit.CatsEffectSuite {

  private given org.typelevel.log4cats.LoggerFactory[IO] = org.typelevel.log4cats.noop.NoOpFactory[IO]

  private val dbCfg = DbConfig(
    sys.env.getOrElse("TEST_DATABASE_URL", "jdbc:postgresql://localhost:54445/stiti_test"),
    sys.env.getOrElse("TEST_DATABASE_USER", "stiti"),
    sys.env.getOrElse("TEST_DATABASE_PASSWORD", "stiti"),
    6
  )

  /** テストのサーバー（ポートは空いているもの）. */
  final case class Env(base: String,
                       base2: String,
                       base3: String,
                       http: Client[IO],
                       users: UserStore,
                       sess: SessionAuth)

  private val meshSecret = "mesh-test-secret-0123456789"

  private def env: Resource[IO, Env] =
    for {
      _ <- Resource.eval(Database.migrate(dbCfg))
      xa <- Database.transactor(dbCfg)
      _ <- Resource.eval(
        sql"truncate app_user, session, network, device, device_auth cascade".update.run.transact(xa).void
      )
      users = new UserStore(xa)
      devices = new DeviceStore(xa)
      networks = new NetworkStore(xa)
      bus <- NetmapBus.pg(new PgBus(dbCfg, xa))
      cfg = ApiConfig(
        cookieSecure = false,
        publicUrl = "http://localhost:0",
        devLogin = true,
        // テストは同じ IP から何度も登録するので、回数の制限を緩める
        rateLimit = sbirds.http.RateLimitConfig(authPerMinute = 10000, publicPerMinute = 10000),
        relayUrl = Some("ws://relay.test/relay"),
        stun = List("127.0.0.1:3478")
      )
      sess = new SessionAuth(users, cfg)
      auth = new DeviceAuth(devices)
      idp = new IdpDirectory(
        Client.fromHttpApp(fakeDirectory),
        Some(OidcConfig("http://sruru.test", "stiti", "secret", "http://localhost:0/auth/callback"))
      )
      c <- Resource.eval(ControlRoutes.create(devices, auth, bus, cfg))
      wsc <- sbirds.http.JdkWebSocket.client()
      mesh1 <- RelayMesh.resource(ClusterConfig("n1", "", meshSecret), wsc)
      mesh2 <- RelayMesh.resource(ClusterConfig("n2", "", meshSecret), wsc)
      mesh3 <- RelayMesh.resource(ClusterConfig("n3", "", meshSecret), wsc)
      r <- Resource.eval(RelayRoutes.create(devices, auth, bus, rate = 1024 * 1024, mesh = Some(mesh1)))
      r2 <- Resource.eval(RelayRoutes.create(devices, auth, bus, rate = 1024 * 1024, mesh = Some(mesh2)))
      r3 <- Resource.eval(RelayRoutes.create(devices, auth, bus, rate = 1024 * 1024, mesh = Some(mesh3)))
      server2 <- EmberServerBuilder.default[IO].withHost(ipv4"127.0.0.1").withPort(port"0")
        .withHttpWebSocketApp(wsb => r2.routes(wsb).orNotFound).build
      server3 <- EmberServerBuilder.default[IO].withHost(ipv4"127.0.0.1").withPort(port"0")
        .withHttpWebSocketApp(wsb => r3.routes(wsb).orNotFound).build
      server <- EmberServerBuilder.default[IO].withHost(ipv4"127.0.0.1").withPort(port"0")
        .withHttpWebSocketApp { wsb =>
          (c.routes(wsb) <+> r.routes(wsb) <+> ApiRoutes(
            None,
            users,
            sess,
            cfg,
            new NetworkRoutes(networks, devices, users, bus, idp, sess).routes <+>
              new DeviceRoutes(devices, networks, auth, bus, sess, cfg).routes
          )).orNotFound
        }.build
      http <- EmberClientBuilder.default[IO].build
      url1 = s"http://127.0.0.1:${server.address.port.value}"
      url2 = s"http://127.0.0.1:${server2.address.port.value}"
      url3 = s"http://127.0.0.1:${server3.address.port.value}"
      // ノードの一覧（本番では DB のハートビート）を渡して、中継どうしをつなぐ.
      // n3 は n1 にだけつなぎ、n1・n2 はまだ n3 を知らない（n3 が起動した直後. ハートビートで気づく前）
      nodes = List(ClusterNode("n1", url1), ClusterNode("n2", url2))
      _ <- Resource.eval(mesh1.sync(nodes) *> mesh2.sync(nodes) *> mesh3.sync(List(ClusterNode("n1", url1))))
      _ <- Resource.onFinalize(mesh1.stop *> mesh2.stop *> mesh3.stop)
    } yield Env(url1, url2, url3, http, users, sess)

  private val fixture = ResourceSuiteLocalFixture("env", env)
  override def munitFixtures = List(fixture)

  /** sruru の利用者（まだ stiti にログインしたことのない人）. */
  private val idpUsers = List(
    IdpUser("sruru:hanako", "花子", Some("hanako@example.com")),
    IdpUser("sruru:ohanako", "大花子", Some("ohanako@example.com"))
  )

  /** sruru の `GET /api/directory/users` の代わり（本物と同じく、名前・メールアドレスの部分一致で探す）. */
  private val fakeDirectory: HttpApp[IO] = HttpApp[IO] { req =>
    val q = req.uri.query.params.getOrElse("q", "").toLowerCase
    val found = idpUsers.filter(u => u.name.toLowerCase.contains(q) || u.email.exists(_.toLowerCase.contains(q)))
    IO.pure(Response[IO](Status.Ok).withEntity(Json.obj("users" -> found.map(u =>
      Json.obj("sub" -> u.sub.asJson, "name" -> u.name.asJson, "email" -> u.email.asJson)
    ).asJson)))
  }

  // ---------------------------------------------------------------- 呼び出しの補助

  private def login(e: Env, name: String): IO[String] =
    e.users.upsert(s"dev:$name", name, Some(s"$name@example.com"), None).flatMap(u => e.sess.issue(u, None))
      .map(c => s"${c.name}=${c.content}")

  private def call(e: Env,
                   method: Method,
                   path: String,
                   body: Option[Json] = None,
                   cookie: Option[String] = None,
                   bearer: Option[String] = None): IO[(Status, Json)] = {
    val req0 = Request[IO](method, Uri.unsafeFromString(e.base + path))
      .putHeaders(Header.Raw(CIString("X-Stiti"), "1"))
    val req1 = cookie.fold(req0)(c => req0.putHeaders(Header.Raw(CIString("Cookie"), c)))
    val req2 = bearer.fold(req1)(t => req1.putHeaders(Authorization(Credentials.Token(AuthScheme.Bearer, t))))
    val req = body.fold(req2)(b => req2.withEntity(b))
    e.http.run(req).use(r => r.bodyText.compile.string.map(t => (r.status, parse(t).getOrElse(Json.Null))))
  }

  private def key(n: Int): String = NodeKey.encode(Array.fill(32)(n.toByte))

  /** 端末の登録（申し込み → 承認 → トークン）. */
  private def register(e: Env, cookie: String, name: String, nodeKey: String, nets: List[UUID]): IO[(UUID, String)] =
    for {
      (s1, start) <- call(
        e,
        Method.POST,
        "/api/device/start",
        Some(Json.obj("name" -> name.asJson, "os" -> "linux".asJson, "nodeKey" -> nodeKey.asJson))
      )
      _ = assertEquals(s1, Status.Ok, start.noSpaces)
      deviceCode = start.hcursor.get[String]("deviceCode").toOption.get
      userCode = start.hcursor.get[String]("userCode").toOption.get
      (s2, pending) <- call(e, Method.POST, "/api/device/token", Some(Json.obj("deviceCode" -> deviceCode.asJson)))
      _ = assertEquals((s2, pending.hcursor.get[String]("status").toOption), (Status.Ok, Some("pending")))
      (s3, shown) <-
        call(
          e,
          Method.POST,
          "/api/device/auth",
          Some(Json.obj("userCode" -> userCode.toLowerCase.asJson)),
          cookie = Some(cookie)
        )
      _ = assertEquals((s3, shown.hcursor.get[String]("name").toOption), (Status.Ok, Some(name)))
      (s4, _) <-
        call(e, Method.POST, "/api/device/approve", Some(ApproveReq(userCode, nets).asJson), cookie = Some(cookie))
      _ = assertEquals(s4, Status.Ok)
      (s5, done) <- call(e, Method.POST, "/api/device/token", Some(Json.obj("deviceCode" -> deviceCode.asJson)))
      _ = assertEquals((s5, done.hcursor.get[String]("status").toOption), (Status.Ok, Some("approved")))
      // トークンを受け取れるのは 1 回だけ
      (s6, _) <- call(e, Method.POST, "/api/device/token", Some(Json.obj("deviceCode" -> deviceCode.asJson)))
      _ = assertEquals(s6, Status.NotFound)
    } yield (done.hcursor.get[UUID]("deviceId").toOption.get, done.hcursor.get[String]("token").toOption.get)

  private def ws(e: Env, path: String) = e.base.replace("http://", "ws://") + path
  private def ws2(e: Env, path: String) = e.base2.replace("http://", "ws://") + path
  private def ws3(e: Env, path: String) = e.base3.replace("http://", "ws://") + path

  /** Netmap のネットワークの相手（名前 → (仮想 IP, エンドポイント, オンライン)）. */
  private def peers(netmap: String): Map[String, (String, List[String], Boolean)] =
    parse(netmap).toOption.get.hcursor.downField("networks").as[List[Json]].toOption.get.flatMap(n =>
      n.hcursor.downField("peers").as[List[Json]].toOption.get.map { p =>
        val c = p.hcursor
        c.get[String]("name").toOption.get ->
          (
            c.get[String]("address").toOption.get,
            c.get[List[String]]("endpoints").toOption.get,
            c.get[Boolean]("online").toOption.get
          )
      }
    ).toMap

  private def selfAddress(netmap: String): List[String] =
    parse(netmap).toOption.get.hcursor.downField("networks").as[List[Json]].toOption.get
      .map(_.hcursor.get[String]("address").toOption.get)

  private def isNetmap(t: String) = t.contains("\"type\":\"netmap\"")

  // ---------------------------------------------------------------- テスト

  test("登録した端末どうしが Netmap で見え、エンドポイントの変化が届き、中継でパケットが運ばれる") {
    val e = fixture()
    for {
      alice <- login(e, "alice")
      bob <- login(e, "bob")
      (s1, net) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("開発").asJson), cookie = Some(alice))
      _ = assertEquals(s1, Status.Created, net.noSpaces)
      netId = net.hcursor.get[UUID]("id").toOption.get
      _ = assertEquals(net.hcursor.get[String]("cidr").toOption, Some("100.80.1.0/24"))
      (aId, aToken) <- register(e, alice, "laptop", key(1), List(netId))
      (s2, _) <- call(
        e,
        Method.POST,
        s"/api/networks/$netId/members",
        Some(MemberReq("bob@example.com").asJson),
        cookie = Some(alice)
      )
      _ = assertEquals(s2, Status.NoContent)
      (bId, bToken) <- register(e, bob, "server", key(2), List(netId))
      (_, detail) <- call(e, Method.GET, s"/api/networks/$netId", cookie = Some(alice))
      addrs =
        detail.hcursor.downField("devices").as[List[NetDeviceDto]].toOption.get.map(d => d.name -> d.address).toMap
      _ = assertEquals(addrs, Map("laptop" -> "100.80.1.1", "server" -> "100.80.1.2"))
      result <- (Ws.open(ws(e, "/api/control"), aToken), Ws.open(ws(e, "/api/control"), bToken)).tupled.use { (a, b) =>
        for {
          // hello の前のメッセージは受け付けない
          _ <- a.send("""{"type":"ping"}""")
          err <- a.text()
          _ = assert(err.exists(_.contains("STITI-4002")), err)
          _ <- a.send(s"""{"type":"hello","version":"test","nodeKey":"${key(1)}"}""")
          na <- a.textWhere(isNetmap)
          _ = assertEquals(selfAddress(na.get), List("100.80.1.1"))
          _ = assertEquals(peers(na.get)("server")._1, "100.80.1.2")
          _ <- b.send(s"""{"type":"hello","version":"test","nodeKey":"${key(2)}"}""")
          _ <- b.textWhere(isNetmap)
          // B がエンドポイントを知らせると、A に配り直される（B はオンライン）
          _ <- b.send("""{"type":"endpoints","endpoints":["198.51.100.7:41641","bad","10.0.0.2:41641"]}""")
          na2 <- a.textWhere(t => isNetmap(t) && peers(t).get("server").exists(_._2.nonEmpty))
          _ = assertEquals(peers(na2.get)("server"), ("100.80.1.2", List("198.51.100.7:41641", "10.0.0.2:41641"), true))
          _ <- a.send("""{"type":"ping"}""")
          pong <- a.textWhere(_.contains("pong"))
          _ = assert(pong.isDefined)
          // 管理者が B の仮想 IP を変えると、B 自身にも届く
          (s3, _) <- call(
            e,
            Method.PUT,
            s"/api/networks/$netId/devices/$bId/address",
            Some(AddressReq("100.80.1.10").asJson),
            cookie = Some(alice)
          )
          _ = assertEquals(s3, Status.NoContent)
          nb <- b.textWhere(t => isNetmap(t) && selfAddress(t) == List("100.80.1.10"))
          _ = assert(nb.isDefined)
          // 使っているアドレス・範囲外のアドレスにはできない
          (s4, _) <- call(
            e,
            Method.PUT,
            s"/api/networks/$netId/devices/$bId/address",
            Some(AddressReq("100.80.1.1").asJson),
            cookie = Some(alice)
          )
          (s5, _) <- call(
            e,
            Method.PUT,
            s"/api/networks/$netId/devices/$bId/address",
            Some(AddressReq("100.80.2.1").asJson),
            cookie = Some(alice)
          )
          _ = assertEquals((s4, s5), (Status.Conflict, Status.BadRequest))
          // 端末がいる間は CIDR を変えられない
          (s6, _) <- call(
            e,
            Method.PATCH,
            s"/api/networks/$netId",
            Some(NetworkReq("開発", Some("100.81.0.0/24")).asJson),
            cookie = Some(alice)
          )
          _ = assertEquals(s6, Status.Conflict)
          // メンバーは仮想 IP を変えられない
          (s7, _) <- call(
            e,
            Method.PUT,
            s"/api/networks/$netId/devices/$aId/address",
            Some(AddressReq("100.80.1.20").asJson),
            cookie = Some(bob)
          )
          _ = assertEquals(s7, Status.Forbidden)
        } yield ()
      }
    } yield result
  }

  test("中継: 同じネットワークの相手にだけ運び、いなければ PEER_GONE を返す") {
    val e = fixture()
    for {
      carol <- login(e, "carol")
      dave <- login(e, "dave")
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("中継", Some("10.20.0.0/24")).asJson), cookie = Some(carol))
      netId = net.hcursor.get[UUID]("id").toOption.get
      _ <- call(
        e,
        Method.POST,
        s"/api/networks/$netId/members",
        Some(MemberReq("dave@example.com").asJson),
        cookie = Some(carol)
      )
      (_, cToken) <- register(e, carol, "c1", key(11), List(netId))
      (_, dToken) <- register(e, dave, "d1", key(12), List(netId))
      // ほかのネットワークの端末（carol の別のネットワーク）
      (_, other) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("別").asJson), cookie = Some(carol))
      (_, xToken) <- register(e, carol, "x1", key(13), List(other.hcursor.get[UUID]("id").toOption.get))
      raw = (n: Int) => Array.fill(32)(n.toByte)
      _ <- (
        Ws.open(ws(e, "/relay"), cToken),
        Ws.open(ws(e, "/relay"), dToken),
        Ws.open(ws(e, "/relay"), xToken)
      ).tupled.use {
        (c, d, x) =>
          for {
            _ <- IO.sleep(scala.concurrent.duration.DurationInt(300).millis)
            _ <- c.sendBinary(Relay.encode(Relay.Send, raw(12), Array[Byte](1, 2, 3)))
            got <- d.binary().map(_.flatMap(Relay.decode))
            _ = assertEquals(
              got.map(f => (f.kind, f.key.toList, f.payload.toList)),
              Some((Relay.Recv, raw(11).toList, List[Byte](1, 2, 3)))
            )
            // 中身が空の SEND は運ばない（量の制限をすり抜けさせない）
            _ <- c.sendBinary(Relay.encode(Relay.Send, raw(12), Array.emptyByteArray))
            empty <- d.binary(1).map(_.flatMap(Relay.decode).filter(_.kind == Relay.Recv))
            _ = assertEquals(empty.map(_.payload.toList), None)
            // ほかのネットワークの端末へは運ばない（黙って捨てる）
            _ <- c.sendBinary(Relay.encode(Relay.Send, raw(13), Array[Byte](4)))
            none <- x.binary(1).map(_.flatMap(Relay.decode).filter(_.kind == Relay.Recv))
            _ = assertEquals(none.map(_.payload.toList), None)
            // dave をネットワークから外すと、もう運ばない
            daveId <- e.users.resolve("dave@example.com").map(_.get.id)
            (s1, _) <- call(e, Method.DELETE, s"/api/networks/$netId/members/$daveId", cookie = Some(carol))
            _ = assertEquals(s1, Status.NoContent)
            _ <- IO.sleep(scala.concurrent.duration.DurationInt(500).millis)
            _ <- c.sendBinary(Relay.encode(Relay.Send, raw(12), Array[Byte](5)))
            gone <- d.binary(1).map(_.flatMap(Relay.decode).filter(_.kind == Relay.Recv))
            _ = assertEquals(gone.map(_.payload.toList), None)
          } yield ()
      }
      // 相手がつないでいなければ PEER_GONE
      (_, net2) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("二人", Some("10.21.0.0/24")).asJson), cookie = Some(carol))
      net2Id = net2.hcursor.get[UUID]("id").toOption.get
      (_, yToken) <- register(e, carol, "y1", key(14), List(net2Id))
      (_, _) <- register(e, carol, "y2", key(15), List(net2Id))
      _ <- Ws.open(ws(e, "/relay"), yToken).use { y =>
        y.sendBinary(Relay.encode(Relay.Send, raw(15), Array[Byte](6))) *>
          y.binary().map(_.flatMap(Relay.decode).filter(_.kind == Relay.PeerGone)).map(f =>
            assertEquals(f.map(_.key.toList), Some(raw(15).toList))
          )
      }
    } yield ()
  }

  test("中継（2 台）: ほかのノードにつないだ相手へも運び、つなぎ直しに付いていき、いなくなれば PEER_GONE を返す") {
    val e = fixture()
    val raw = (n: Int) => Array.fill(32)(n.toByte)
    def recv(w: Ws, seconds: Int = 3) =
      w.binary(seconds).map(_.flatMap(Relay.decode).filter(_.kind == Relay.Recv).map(f =>
        (f.key.toList, f.payload.toList)
      ))
    // ほかのノードに知らせが届くまで、少し待ってから送る
    def settle = IO.sleep(scala.concurrent.duration.DurationInt(500).millis)
    for {
      mia <- login(e, "mia")
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("2 台", Some("10.50.0.0/24")).asJson), cookie = Some(mia))
      netId = net.hcursor.get[UUID]("id").toOption.get
      (_, t1) <- register(e, mia, "m1", key(51), List(netId))
      (_, t2) <- register(e, mia, "m2", key(52), List(netId))
      _ <- Ws.open(ws(e, "/relay"), t1).use { a =>
        for {
          // m2 はもう 1 台（base2）につなぐ
          _ <- Ws.open(ws2(e, "/relay"), t2).use { b =>
            for {
              _ <- settle
              _ <- a.sendBinary(Relay.encode(Relay.Send, raw(52), Array[Byte](1, 2)))
              ab <- recv(b)
              _ = assertEquals(ab, Some((raw(51).toList, List[Byte](1, 2))))
              _ <- b.sendBinary(Relay.encode(Relay.Send, raw(51), Array[Byte](3)))
              ba <- recv(a)
              _ = assertEquals(ba, Some((raw(52).toList, List[Byte](3))))
            } yield ()
          }
          // m2 が base につなぎ直しても届く
          _ <- Ws.open(ws(e, "/relay"), t2).use { b =>
            settle *> a.sendBinary(Relay.encode(Relay.Send, raw(52), Array[Byte](4))) *> recv(b).map(r =>
              assertEquals(r, Some((raw(51).toList, List[Byte](4))))
            )
          }
          // もう一度 base2 へ. 前の接続（base）が切れた後でも、base2 にいることを忘れない
          _ <- Ws.open(ws2(e, "/relay"), t2).use { b =>
            settle *> a.sendBinary(Relay.encode(Relay.Send, raw(52), Array[Byte](5))) *> recv(b).map(r =>
              assertEquals(r, Some((raw(51).toList, List[Byte](5))))
            )
          }
          // どこにもつないでいなければ PEER_GONE
          _ <- settle *> a.sendBinary(Relay.encode(Relay.Send, raw(52), Array[Byte](6)))
          gone <- a.binary().map(_.flatMap(Relay.decode).filter(_.kind == Relay.PeerGone))
          _ = assertEquals(gone.map(_.key.toList), Some(raw(52).toList))
        } yield ()
      }
      // 中継どうしの入口は、秘密値がなければ断る
      denied <- Ws.open(ws2(e, "/relay/mesh"), "wrong-secret").use_.attempt
      _ = assertEquals(denied.left.toOption.flatMap(sbirds.http.JdkWebSocket.handshakeStatus), Some(401))
    } yield ()
  }

  test("中継（片向きの接続）: 起動したばかりのノードが自分からつないだ接続で、両向きに運ぶ（相手がつなぎ返すのを待たない）") {
    val e = fixture()
    val raw = (n: Int) => Array.fill(32)(n.toByte)
    def recv(w: Ws) =
      w.binary(3).map(_.flatMap(Relay.decode).filter(_.kind == Relay.Recv).map(f => (f.key.toList, f.payload.toList)))
    def settle = IO.sleep(scala.concurrent.duration.DurationInt(500).millis)
    for {
      ken <- login(e, "ken")
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("片向き", Some("10.60.0.0/24")).asJson), cookie = Some(ken))
      netId = net.hcursor.get[UUID]("id").toOption.get
      (_, t1) <- register(e, ken, "k1", key(61), List(netId))
      (_, t3) <- register(e, ken, "k3", key(63), List(netId))
      _ <- (Ws.open(ws(e, "/relay"), t1), Ws.open(ws3(e, "/relay"), t3)).tupled.use { (a, c) =>
        for {
          _ <- settle
          // n1 → n3: n1 は n3 につないでいないが、n3 からの接続で居場所を知り、その接続で運ぶ
          _ <- a.sendBinary(Relay.encode(Relay.Send, raw(63), Array[Byte](7)))
          ac <- recv(c)
          _ = assertEquals(ac, Some((raw(61).toList, List[Byte](7))))
          // n3 → n1: n3 が自分からつないだ接続で運ぶ
          _ <- c.sendBinary(Relay.encode(Relay.Send, raw(61), Array[Byte](8)))
          ca <- recv(a)
          _ = assertEquals(ca, Some((raw(63).toList, List[Byte](8))))
        } yield ()
      }
    } yield ()
  }

  test("中継: 往復の時間が短い（小さなパケットを溜め込まない）") {
    val e = fixture()
    for {
      gina <- login(e, "gina")
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("往復", Some("10.30.0.0/24")).asJson), cookie = Some(gina))
      netId = net.hcursor.get[UUID]("id").toOption.get
      (_, t1) <- register(e, gina, "r1", key(31), List(netId))
      (_, t2) <- register(e, gina, "r2", key(32), List(netId))
      raw = (n: Int) => Array.fill(32)(n.toByte)
      times <- (Ws.open(ws(e, "/relay"), t1), Ws.open(ws(e, "/relay"), t2)).tupled.use { (a, b) =>
        val once = for {
          start <- IO.monotonic
          _ <- a.sendBinary(Relay.encode(Relay.Send, raw(32), Array.fill[Byte](100)(1)))
          _ <- b.binary()
          _ <- b.sendBinary(Relay.encode(Relay.Send, raw(31), Array.fill[Byte](100)(2)))
          _ <- a.binary()
          end <- IO.monotonic
        } yield (end - start).toMillis
        IO.sleep(scala.concurrent.duration.DurationInt(300).millis) *> once.replicateA(30)
      }
      median = times.sorted.apply(times.size / 2)
      _ = assert(median < 20, s"往復の中央値 ${median}ms（${times.mkString(",")}）")
    } yield ()
  }

  test("鍵が違えば断り、端末を消すとトークンは使えない") {
    val e = fixture()
    for {
      erin <- login(e, "erin")
      (id, token) <- register(e, erin, "phone", key(21), Nil)
      _ <- Ws.open(ws(e, "/api/control"), token).use { c =>
        c.send(s"""{"type":"hello","nodeKey":"${key(22)}"}""") *>
          c.text().map(t => assert(t.exists(_.contains("STITI-4001")), t))
      }
      // 同じ鍵で登録し直すことはできない（公開鍵は同じネットワークの全員に見えるので、他人が既存の端末のトークンを作り直させる手口を防ぐ）
      (_, again) <-
        call(e, Method.POST, "/api/device/start", Some(Json.obj("name" -> "phone".asJson, "nodeKey" -> key(21).asJson)))
      (s0, dup) <- call(
        e,
        Method.POST,
        "/api/device/approve",
        Some(ApproveReq(again.hcursor.get[String]("userCode").toOption.get).asJson),
        cookie = Some(erin)
      )
      _ = assertEquals((s0, dup.hcursor.get[String]("code").toOption), (Status.Conflict, Some("STITI-3008")))
      token2 = token
      _ = assert(id.toString.nonEmpty)
      (s1, _) <- call(
        e,
        Method.POST,
        "/api/device/rotate-key",
        Some(Json.obj("nodeKey" -> key(23).asJson)),
        bearer = Some(token2)
      )
      _ = assertEquals(s1, Status.NoContent)
      // ほかの人は同じ鍵で登録できない
      frank <- login(e, "frank")
      (_, start) <-
        call(e, Method.POST, "/api/device/start", Some(Json.obj("name" -> "f".asJson, "nodeKey" -> key(23).asJson)))
      code = start.hcursor.get[String]("userCode").toOption.get
      (s2, _) <- call(e, Method.POST, "/api/device/approve", Some(ApproveReq(code).asJson), cookie = Some(frank))
      _ = assertEquals(s2, Status.Conflict)
      (s3, _) <- call(e, Method.POST, "/api/device/logout", bearer = Some(token2))
      (s4, _) <- call(
        e,
        Method.POST,
        "/api/device/rotate-key",
        Some(Json.obj("nodeKey" -> key(24).asJson)),
        bearer = Some(token2)
      )
      _ = assertEquals((s3, s4), (Status.NoContent, Status.Unauthorized))
      // 画面以外（X-Stiti なし）からの承認は受け付けない
      (s5, _) <- e.http.run(Request[IO](Method.POST, Uri.unsafeFromString(e.base + "/api/device/approve"))
        .putHeaders(Header.Raw(CIString("Cookie"), frank), Header.Raw(CIString("Origin"), "https://evil.example.com"))
        .withEntity(ApproveReq(code).asJson)).use(r => IO.pure((r.status, ())))
      _ = assertEquals(s5, Status.Forbidden)
    } yield ()
  }

  test("コントロール: hello は 1 回だけ、続けて来たエンドポイントは最新の値をまとめて反映し、つなぎ直しても古い接続でオフラインにしない") {
    val e = fixture()
    for {
      hana <- login(e, "hana")
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("制限", Some("10.40.0.0/24")).asJson), cookie = Some(hana))
      netId = net.hcursor.get[UUID]("id").toOption.get
      (_, t1) <- register(e, hana, "h1", key(41), List(netId))
      (_, t2) <- register(e, hana, "h2", key(42), List(netId))
      hello = (k: Int) => s"""{"type":"hello","version":"test","nodeKey":"${key(k)}"}"""
      _ <- Ws.open(ws(e, "/api/control"), t2).use { b =>
        for {
          _ <- b.send(hello(42)) *> b.textWhere(isNetmap)
          _ <- b.send(hello(42))
          twice <- b.textWhere(_.contains("STITI-4002"))
          _ = assert(twice.exists(_.contains("1 回だけ")), twice)
          _ <- b.send("""{"type":"endpoints","endpoints":["198.51.100.1:1"]}""")
          _ <- b.send("""{"type":"endpoints","endpoints":["198.51.100.2:2"]}""")
          // 同じ端末が 2 本目をつなぐと、古いほうは切られるが、端末はオンラインのまま
          a1 <- Ws.open(ws(e, "/api/control"), t1).allocated
          _ <- a1._1.send(hello(41))
          // 続けて送ったエンドポイントは捨てられず、最新の値が相手に配られる
          latest <- a1._1.textWhere(t => isNetmap(t) && peers(t).get("h2").exists(_._2 == List("198.51.100.2:2")))
          _ = assert(latest.isDefined, "最新のエンドポイントが届きません")
          a2 <- Ws.open(ws(e, "/api/control"), t1).allocated
          _ <- a2._1.send(hello(41)) *> a2._1.textWhere(isNetmap)
          replaced <- a1._1.textWhere(_.contains("STITI-4004"))
          _ = assert(replaced.isDefined)
          _ <- a1._2
          _ <- IO.sleep(scala.concurrent.duration.DurationInt(800).millis)
          (_, d) <- call(e, Method.GET, s"/api/networks/$netId", cookie = Some(hana))
          online = d.hcursor.downField("devices").as[List[NetDeviceDto]].toOption.get.find(_.name == "h1").map(_.online)
          _ = assertEquals(online, Some(true))
          _ <- a2._2
        } yield ()
      }
    } yield ()
  }

  test("先に登録した sruru の利用者は、メールアドレスで見つかり、ログインしたときに同じ利用者になる") {
    val e = fixture()
    val u = IdpUser(s"sruru:${UUID.randomUUID()}", "先に登録", Some("Pre@Example.com"))
    for {
      _ <- e.users.preRegister(u)
      _ <- e.users.preRegister(u.copy(name = "別の名前")) // すでにあれば何もしない
      found <- e.users.resolve("pre@example.com")
      _ = assertEquals(found.map(_.name), Some("先に登録"))
      logged <- e.users.upsert(u.sub, "先に登録", u.email, None)
      _ = assertEquals(Some(logged.id), found.map(_.id))
    } yield ()
  }

  test("メンバー: まだログインしたことのない sruru の利用者をメールアドレスで加えられ、部分一致しただけの人は登録しない") {
    val e = fixture()
    def add(cookie: String, netId: UUID, who: String) =
      call(e, Method.POST, s"/api/networks/$netId/members", Some(MemberReq(who).asJson), cookie = Some(cookie))
    for {
      owner <- login(e, "sruru-owner")
      (_, net) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("先に登録").asJson), cookie = Some(owner))
      netId = net.hcursor.get[UUID]("id").toOption.get
      // sruru は「hanako@example.com」で花子・大花子の 2 人を返すが、メールアドレスがそのまま一致する花子だけを登録する
      (s1, b1) <- add(owner, netId, "Hanako@Example.com")
      _ = assertEquals(s1, Status.NoContent, b1.noSpaces)
      (_, detail) <- call(e, Method.GET, s"/api/networks/$netId", cookie = Some(owner))
      names = detail.hcursor.downField("members").as[List[MemberDto]].toOption.get.map(_.user.name)
      _ = assert(names.contains("花子"), names)
      ohanako <- e.users.resolve("ohanako@example.com")
      _ = assertEquals(ohanako, None)
      // 部分一致しただけ（だれのメールアドレスとも同じでない）なら、だれも登録せず見つからない
      (s2, b2) <- add(owner, netId, "nako@example.com")
      _ = assertEquals((s2, b2.hcursor.get[String]("code").toOption), (Status.NotFound, Some("STITI-2006")))
      hanako <- e.users.resolve("hanako@example.com")
      _ = assertEquals(hanako.map(_.sub), Some("sruru:hanako"))
    } yield ()
  }

  test("STUN: 送り主のアドレス（UDP）を返す") {
    StunServer.run(Some(ipv4"127.0.0.1"), port"0").use { addr =>
      IO.blocking {
        val sock = new DatagramSocket(0, InetAddress.getByName("127.0.0.1"))
        try {
          sock.setSoTimeout(3000)
          val tx = Array.tabulate(12)(i => (i * 3).toByte)
          val req = ByteBuffer.allocate(
            20
          ).putShort(Stun.BindingRequest.toShort).putShort(0).putInt(Stun.MagicCookie).put(tx).array()
          sock.send(new DatagramPacket(req, req.length, new InetSocketAddress("127.0.0.1", addr.port.value)))
          val buf = new Array[Byte](512)
          val p = new DatagramPacket(buf, buf.length)
          sock.receive(p)
          assertEquals(
            Stun.parseMapped(buf.take(p.getLength)),
            Some(new InetSocketAddress(InetAddress.getByName("127.0.0.1"), sock.getLocalPort))
          )
        } finally sock.close()
      }
    }
  }
}
