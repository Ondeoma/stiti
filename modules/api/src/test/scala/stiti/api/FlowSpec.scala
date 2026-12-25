package stiti.api

import cats.effect.*
import cats.syntax.all.*
import com.comcast.ip4s.*
import doobie.Fragment
import doobie.implicits.*
import doobie.postgres.implicits.*
import io.circe.Json
import io.circe.parser.parse
import io.circe.syntax.*
import org.http4s.*
import org.http4s.circe.CirceEntityCodec.*
import org.http4s.client.Client
import org.http4s.ember.client.EmberClientBuilder
import org.http4s.ember.server.EmberServerBuilder
import org.http4s.headers.Authorization
import org.http4s.implicits.*
import org.typelevel.ci.CIString
import sbirds.auth.{IdpDirectory, IdpUser, OidcConfig}
import sbirds.db.*
import stiti.core.{DeviceKey, Relay, Stun}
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
                       sess: SessionAuth,
                       xa: doobie.Transactor[IO],
                       idpEvents: IdpUserEvents)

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
      bus <- PeerMapBus.pg(new PgBus(dbCfg, xa))
      cfg = ApiConfig(
        cookieSecure = false,
        publicUrl = "http://localhost:0",
        devLogin = true,
        // テストは同じ IP から何度も登録するので、回数の制限を緩める
        rateLimit = sbirds.http.RateLimitConfig(authPerMinute = 10000, publicPerMinute = 10000),
        relayUrl = Some("ws://relay.test/relay"),
        stun = List("127.0.0.1:3478"),
        admins = Set("dev:root")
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
            // メンバーの追加の枠は、時計を止めて数える（1 分の区切りをまたいで数え直さないように）
            new NetworkRoutes(
              networks,
              devices,
              users,
              bus,
              idp,
              sess,
              sbirds.http.RateLimit.counter(MemberAddLimit, IO.pure(scala.concurrent.duration.Duration.Zero))
            ).routes <+>
              new DeviceRoutes(devices, networks, auth, bus, sess, cfg).routes <+>
              new AdminRoutes(users, devices, bus, sess, cfg).routes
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
    } yield Env(url1, url2, url3, http, users, sess, xa, new IdpUserEvents(users, devices, bus))

  private val fixture = ResourceSuiteLocalFixture("env", env)
  override def munitFixtures = List(fixture)

  /** sruru の利用者（まだ stiti にログインしたことのない人）. */
  private val idpUsers = List(
    IdpUser("sruru:hanako", "花子", Some("hanako@example.com")),
    IdpUser("sruru:ohanako", "大花子", Some("ohanako@example.com"))
  )

  /** テストのサーバーで、メンバーの追加を利用者ごとに数える 1 分あたりの回数. */
  private val MemberAddLimit = 5

  /** sruru に問い合わせた q（stiti にいる人でも問い合わせるかを確かめる）. */
  private val directoryQueries = new java.util.concurrent.ConcurrentLinkedQueue[String]()

  /** sruru の `GET /api/directory/users` の代わり（本物と同じく、名前・メールアドレスの部分一致で探す）. */
  private val fakeDirectory: HttpApp[IO] = HttpApp[IO] { req =>
    val q = req.uri.query.params.getOrElse("q", "").toLowerCase
    directoryQueries.add(q)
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

  private def key(n: Int): String = DeviceKey.encode(Array.fill(32)(n.toByte))

  /** 端末の登録（申し込み → 承認 → トークン）. */
  private def register(e: Env, cookie: String, name: String, deviceKey: String, nets: List[UUID]): IO[(UUID, String)] =
    for {
      (s1, start) <- call(
        e,
        Method.POST,
        "/api/device/start",
        Some(Json.obj("name" -> name.asJson, "os" -> "linux".asJson, "nodeKey" -> deviceKey.asJson))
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

  /** 相手の一覧に入るネットワークの相手（名前 → (仮想 IP, エンドポイント, オンライン)）. */
  private def peers(peerMap: String): Map[String, (String, List[String], Boolean)] =
    parse(peerMap).toOption.get.hcursor.downField("networks").as[List[Json]].toOption.get.flatMap(n =>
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

  private def selfAddress(peerMap: String): List[String] =
    parse(peerMap).toOption.get.hcursor.downField("networks").as[List[Json]].toOption.get
      .map(_.hcursor.get[String]("address").toOption.get)

  private def isPeerMap(t: String) = t.contains("\"type\":\"netmap\"")

  // ---------------------------------------------------------------- テスト

  test("登録した端末どうしが相手の一覧で見え、エンドポイントの変化が届き、中継でパケットが運ばれる") {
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
      // hello の前のメッセージは受け付けず、切る
      _ <- Ws.open(ws(e, "/api/control"), aToken).use { c =>
        c.send("""{"type":"ping"}""") *> c.text().map(err => assert(err.exists(_.contains("STITI-4002")), err))
      }
      result <- (Ws.open(ws(e, "/api/control"), aToken), Ws.open(ws(e, "/api/control"), bToken)).tupled.use { (a, b) =>
        for {
          _ <- a.send(s"""{"type":"hello","version":"test","nodeKey":"${key(1)}"}""")
          na <- a.textWhere(isPeerMap)
          _ = assertEquals(selfAddress(na.get), List("100.80.1.1"))
          _ = assertEquals(peers(na.get)("server")._1, "100.80.1.2")
          _ <- b.send(s"""{"type":"hello","version":"test","nodeKey":"${key(2)}"}""")
          _ <- b.textWhere(isPeerMap)
          // B がエンドポイントを知らせると、A に配り直される（B はオンライン）
          _ <- b.send("""{"type":"endpoints","endpoints":["198.51.100.7:51820","bad","10.0.0.2:51820"]}""")
          na2 <- a.textWhere(t => isPeerMap(t) && peers(t).get("server").exists(_._2.nonEmpty))
          _ = assertEquals(peers(na2.get)("server"), ("100.80.1.2", List("198.51.100.7:51820", "10.0.0.2:51820"), true))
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
          nb <- b.textWhere(t => isPeerMap(t) && selfAddress(t) == List("100.80.1.10"))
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

  test("アイコンの sruru との連携: 連携中は保存したアイコンでなく IdP のアイコンを出し、やめると元に戻る") {
    val picture = "https://sruru.test/avatars/1"
    val users = fixture().users
    def get(id: UUID) = users.find(id).map(_.getOrElse(fail("利用者がいない")))
    (for {
      u <- users.upsert(s"test:${UUID.randomUUID()}", "連携 太郎", None, Some(picture))
      _ <- users.saveAvatar(u.id, "image/png", Array[Byte](1, 2, 3))
      local <- get(u.id)
      _ = assert(local.avatarUrl.exists(_.startsWith(s"/api/users/${u.id}/avatar?v=")), local.avatarUrl)
      _ = assert(local.avatarUploaded && !local.me.avatarSynced)
      _ <- IO(sbirds.db.IdpAvatar.set(true))
      on <- get(u.id)
      _ = assertEquals(on.avatarUrl, Some(picture))
      _ = assert(!on.avatarUploaded && on.me.avatarSynced)
      // sruru に送ったあとは、版を付けた IdP の URL になる（保存したアイコンはそのまま）
      _ <- users.bustIdpAvatar(u.id, java.time.Instant.ofEpochSecond(100))
      busted <- get(u.id)
      _ = assertEquals(busted.avatarUrl, Some(s"$picture?v=100"))
      _ <- IO(sbirds.db.IdpAvatar.set(false))
      off <- get(u.id)
      _ = assertEquals(off.avatarUrl, local.avatarUrl)
      _ = assert(off.avatarUploaded && !off.me.avatarSynced)
    } yield ()).guarantee(IO(sbirds.db.IdpAvatar.set(false)))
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
          _ <- b.send(hello(42)) *> b.textWhere(isPeerMap)
          _ <- b.send(hello(42))
          twice <- b.textWhere(_.contains("STITI-4002"))
          _ = assert(twice.exists(_.contains("1 回だけ")), twice)
          _ <- b.send("""{"type":"endpoints","endpoints":["198.51.100.1:1"]}""")
          _ <- b.send("""{"type":"endpoints","endpoints":["198.51.100.2:2"]}""")
          // 同じ端末が 2 本目をつなぐと、古いほうは切られるが、端末はオンラインのまま
          a1 <- Ws.open(ws(e, "/api/control"), t1).allocated
          _ <- a1._1.send(hello(41))
          // 続けて送ったエンドポイントは捨てられず、最新の値が相手に配られる
          latest <- a1._1.textWhere(t => isPeerMap(t) && peers(t).get("h2").exists(_._2 == List("198.51.100.2:2")))
          _ = assert(latest.isDefined, "最新のエンドポイントが届きません")
          a2 <- Ws.open(ws(e, "/api/control"), t1).allocated
          _ <- a2._1.send(hello(41)) *> a2._1.textWhere(isPeerMap)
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
      // 部分一致しただけ（だれのメールアドレスとも同じでない）なら、だれも登録しない（応答は加えたときと同じ 204）
      (s2, b2) <- add(owner, netId, "nako@example.com")
      _ = assertEquals(s2, Status.NoContent, b2.noSpaces)
      hanako <- e.users.resolve("hanako@example.com")
      _ = assertEquals(hanako.map(_.sub), Some("sruru:hanako"))
    } yield ()
  }

  test("申し込み: 確認用のコードを URL に入れず、承認の画面に同じネットワークかを返し、同じ IP の承認待ちは古いものから消す") {
    val e = fixture()
    def start(n: Int) =
      call(e, Method.POST, "/api/device/start", Some(Json.obj("name" -> "p".asJson, "nodeKey" -> key(100 + n).asJson)))
    for {
      ivy <- login(e, "ivy")
      _ <- sql"delete from device_auth".update.run.transact(e.xa)
      (s1, first) <- start(0)
      _ = assertEquals(s1, Status.Ok)
      _ = assert(first.hcursor.get[String]("verifyUrl").toOption.exists(u =>
        u.endsWith("/device") && !u.contains("code")
      ))
      firstCode = first.hcursor.get[String]("userCode").toOption.get
      (s2, shown) <- call(e, Method.POST, "/api/device/auth", Some(UserCodeReq(firstCode).asJson), cookie = Some(ivy))
      _ = assertEquals((s2, shown.hcursor.get[Boolean]("sameNetwork").toOption), (Status.Ok, Some(true)))
      // 11 件目も断らず、いちばん古い申し込みを消す
      rest <- (1 to 10).toList.traverse(start)
      _ = assert(rest.forall(_._1 == Status.Ok), rest.map(_._1))
      pending <- sql"select count(*)::int from device_auth where device_id is null".query[Int].unique.transact(e.xa)
      _ = assertEquals(pending, 10)
      (s3, _) <- call(e, Method.POST, "/api/device/auth", Some(UserCodeReq(firstCode).asJson), cookie = Some(ivy))
      _ = assertEquals(s3, Status.NotFound)
    } yield ()
  }

  test("管理者: 利用者を無効にすると、端末の接続が切れ、トークン・API トークン・セッションが使えず、相手の一覧から消える. 戻せばまた使える") {
    val e = fixture()
    for {
      root <- login(e, "root")
      judy <- login(e, "judy")
      kate <- login(e, "kate")
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("無効化", Some("10.50.0.0/24")).asJson), cookie = Some(judy))
      netId = net.hcursor.get[UUID]("id").toOption.get
      _ <- call(
        e,
        Method.POST,
        s"/api/networks/$netId/members",
        Some(MemberReq("kate@example.com").asJson),
        cookie = Some(judy)
      )
      (jId, jToken) <- register(e, judy, "j1", key(81), List(netId))
      (_, kToken) <- register(e, kate, "kk1", key(82), List(netId))
      (_, tok) <-
        call(e, Method.POST, "/api/tokens", Some(ApiTokenReq("t", TokenScope.Read, None).asJson), cookie = Some(kate))
      apiToken = tok.hcursor.get[String]("token").toOption.get
      kateId <- e.users.resolve("kate@example.com").map(_.get.id)
      // 管理者でなければ使えない
      (s0, _) <- call(e, Method.GET, "/api/admin/users", cookie = Some(judy))
      _ = assertEquals(s0, Status.Forbidden)
      (s1, list) <- call(e, Method.GET, "/api/admin/users", cookie = Some(root))
      _ = assertEquals(s1, Status.Ok)
      _ = assert(list.as[List[AdminUserDto]].toOption.get.exists(u => u.id == kateId && u.devices == 1))
      _ <- (Ws.open(ws(e, "/api/control"), jToken), Ws.open(ws(e, "/api/control"), kToken)).tupled.use { (j, k) =>
        for {
          _ <- j.send(s"""{"type":"hello","nodeKey":"${key(81)}"}""") *> j.textWhere(isPeerMap)
          _ <- k.send(s"""{"type":"hello","nodeKey":"${key(82)}"}""") *> k.textWhere(isPeerMap)
          (s2, _) <- call(e, Method.POST, s"/api/admin/users/$kateId/disable", cookie = Some(root))
          _ = assertEquals(s2, Status.NoContent)
          closed <- k.textWhere(_.contains("STITI-3005"))
          _ = assert(closed.isDefined, "無効にした人の端末の接続が切れません")
          gone <- j.textWhere(t => isPeerMap(t) && !peers(t).contains("kk1"))
          _ = assert(gone.isDefined, "相手の一覧から消えません")
        } yield ()
      }
      (s3, _) <- call(e, Method.GET, "/api/networks", bearer = Some(apiToken))
      (s4, _) <- call(e, Method.GET, "/api/networks", cookie = Some(kate))
      _ = assertEquals((s3, s4), (Status.Unauthorized, Status.Unauthorized))
      // 無効の間は、端末のトークンでつなげない
      denied <- Ws.open(ws(e, "/api/control"), kToken).use(_ => IO.unit).attempt
      _ = assert(denied.isLeft)
      // ネットワークの管理者は、無効にされた人の端末も外せる
      kDev <- sql"select id from device where user_id = $kateId".query[UUID].unique.transact(e.xa)
      (s5, _) <- call(e, Method.DELETE, s"/api/networks/$netId/devices/$kDev", cookie = Some(judy))
      _ = assertEquals(s5, Status.NoContent)
      // 自分は無効にできない. 戻すとまた使える
      rootId <- e.users.resolve("root@example.com").map(_.get.id)
      (s6, _) <- call(e, Method.POST, s"/api/admin/users/$rootId/disable", cookie = Some(root))
      (s7, _) <- call(e, Method.POST, s"/api/admin/users/$kateId/enable", cookie = Some(root))
      _ = assertEquals((s6, s7), (Status.Conflict, Status.NoContent))
      _ <- Ws.open(ws(e, "/api/control"), kToken).use { c =>
        c.send(s"""{"type":"hello","nodeKey":"${key(82)}"}""") *> c.textWhere(isPeerMap).map(n => assert(n.isDefined))
      }
      _ = assert(jId.toString.nonEmpty)
    } yield ()
  }

  test("IdP で止める: セッションを消し、端末の接続を切り、API トークン・端末のトークンを断る. 何度呼んでも同じで、戻すとトークンはそのまま使える") {
    val e = fixture()
    val idpRevokedAt = sql"select idp_revoked_at from app_user where sub = 'dev:pia'".query[Option[java.time.Instant]]
    for {
      root <- login(e, "root")
      pia <- login(e, "pia")
      (_, pToken) <- register(e, pia, "pi1", key(85), Nil)
      (_, tok) <-
        call(e, Method.POST, "/api/tokens", Some(ApiTokenReq("t", TokenScope.Read, None).asJson), cookie = Some(pia))
      apiToken = tok.hcursor.get[String]("token").toOption.get
      _ <- Ws.open(ws(e, "/api/control"), pToken).use { c =>
        for {
          _ <- c.send(s"""{"type":"hello","nodeKey":"${key(85)}"}""") *> c.textWhere(isPeerMap)
          _ <- e.idpEvents.revoked("dev:pia", "disabled")
          closed <- c.textWhere(_.contains("STITI-3005"))
          _ = assert(closed.isDefined, "IdP で止めた人の端末の接続が切れません")
        } yield ()
      }
      first <- idpRevokedAt.unique.transact(e.xa)
      // 2 回目（送り直し・照らし合わせ）でも同じ結果. 時刻は最初のまま
      _ <- e.idpEvents.revoked("dev:pia", "access_removed")
      second <- idpRevokedAt.unique.transact(e.xa)
      _ = assert(first.isDefined && first == second)
      (s1, _) <- call(e, Method.GET, "/api/networks", cookie = Some(pia))
      (s2, _) <- call(e, Method.GET, "/api/networks", bearer = Some(apiToken))
      _ = assertEquals((s1, s2), (Status.Unauthorized, Status.Unauthorized))
      denied <- Ws.open(ws(e, "/api/control"), pToken).use(_ => IO.unit).attempt
      _ = assert(denied.isLeft, "IdP で止めた人の端末のトークンでつなげます")
      // 管理者の画面で「IdP で停止中」と分かる（管理者が無効にしたのではない）
      (_, list) <- call(e, Method.GET, "/api/admin/users", cookie = Some(root))
      _ = assert(list.as[List[AdminUserDto]].toOption.get.exists(u => u.name == "pia" && u.idpRevoked && !u.disabled))
      // 戻すと、API トークン・端末のトークンはそのまま使える（消したセッションは戻らない）
      _ <- e.idpEvents.restored("dev:pia") *> e.idpEvents.restored("dev:pia")
      (s3, _) <- call(e, Method.GET, "/api/networks", bearer = Some(apiToken))
      _ = assertEquals(s3, Status.Ok)
      _ <- Ws.open(ws(e, "/api/control"), pToken).use { c =>
        c.send(s"""{"type":"hello","nodeKey":"${key(85)}"}""") *> c.textWhere(isPeerMap).map(n => assert(n.isDefined))
      }
      // 知らない sub は何もしない
      _ <- e.idpEvents.revoked("sruru:nobody", "deleted") *> e.idpEvents.restored("sruru:nobody")
    } yield ()
  }

  test("IdP で戻しても管理者の無効は残り、ログインに成功すると IdP で止めた印が外れる") {
    val e = fixture()
    for {
      root <- login(e, "root")
      _ <- login(e, "noah")
      _ <- login(e, "olga")
      noahId <- e.users.resolve("noah@example.com").map(_.get.id)
      (s0, _) <- call(e, Method.POST, s"/api/admin/users/$noahId/disable", cookie = Some(root))
      _ = assertEquals(s0, Status.NoContent)
      _ <- e.idpEvents.revoked("dev:noah", "disabled") *> e.idpEvents.restored("dev:noah")
      noah <- e.users.find(noahId)
      _ = assert(noah.exists(_.disabled), "IdP で戻すと管理者の無効まで外れます")
      // ログイン（upsert）で IdP の印が外れる
      _ <- e.idpEvents.revoked("dev:olga", "consent_revoked")
      before <- e.users.resolve("olga@example.com")
      _ = assertEquals(before, None)
      olga <- e.users.upsert("dev:olga", "olga", Some("olga@example.com"), None)
      _ = assert(!olga.disabled)
      mark <- sql"select idp_revoked_at, idp_revoked_reason from app_user where sub = 'dev:olga'"
        .query[(Option[java.time.Instant], Option[String])].unique.transact(e.xa)
      _ = assertEquals(mark, (None, None))
    } yield ()
  }

  test("IdP の知らせの受け口: OIDC を使うときだけ /auth/user-events をつなぎ、偽の JWT は 401") {
    val e = fixture()
    val oidcCfg = OidcConfig("http://sruru.test", "stiti", "secret", "http://localhost:0/auth/callback")
    val form = UrlForm("user_update_token" -> "not-a-jwt")
    for {
      oidc <- sbirds.auth.OidcClient.create(oidcCfg, Client.fromHttpApp(HttpApp.notFound[IO]))
      on = sbirds.http.UserEventRoutes.optional(Some(oidc), e.idpEvents).orNotFound
      off = sbirds.http.UserEventRoutes.optional(None, e.idpEvents).orNotFound
      r1 <- on.run(Request[IO](Method.POST, uri"/auth/user-events").withEntity(form))
      r2 <- off.run(Request[IO](Method.POST, uri"/auth/user-events").withEntity(form))
    } yield assertEquals((r1.status, r2.status), (Status.Unauthorized, Status.NotFound))
  }

  test("ログインの期限: 最後のログインから reauthDays を過ぎた人の端末のトークン・API トークンは使えない") {
    val e = fixture()
    val devices30 = new DeviceStore(e.xa, reauthDays = 30)
    val users30 = new UserStore(e.xa, reauthDays = 30)
    for {
      lena <- login(e, "lena")
      (id, token) <- register(e, lena, "l1", key(91), Nil)
      (_, tok) <-
        call(e, Method.POST, "/api/tokens", Some(ApiTokenReq("t", TokenScope.Read, None).asJson), cookie = Some(lena))
      apiHash = sbirds.auth.Crypto.sha256(tok.hcursor.get[String]("token").toOption.get)
      now <- IO.realTimeInstant
      before <- (devices30.byToken(sbirds.auth.Crypto.sha256(token)), users30.findToken(apiHash, now)).tupled
      _ = assert(before._1.isDefined && before._2.isDefined)
      _ <-
        sql"update app_user set last_login_at = now() - interval '31 days' where sub = 'dev:lena'".update.run.transact(
          e.xa
        )
      after <-
        (devices30.byToken(sbirds.auth.Crypto.sha256(token)), users30.findToken(apiHash, now), devices30.row(id)).tupled
      _ = assertEquals(after, (None, None, None))
      // 期限を設けないときは使える
      unlimited <- new DeviceStore(e.xa).byToken(sbirds.auth.Crypto.sha256(token))
      _ = assert(unlimited.isDefined)
    } yield ()
  }

  test("アイコン: 本人と同じネットワークのメンバーだけが見られる") {
    val e = fixture()
    val png = Array[Byte](0x89.toByte, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0)
    for {
      mia <- login(e, "mia")
      _ <- login(e, "nora")
      miaId <- e.users.resolve("mia@example.com").map(_.get.id)
      noraId <- e.users.resolve("nora@example.com").map(_.get.id)
      _ <- e.users.saveAvatar(miaId, "image/png", png)
      mine <- e.users.avatar(miaId, miaId)
      stranger <- e.users.avatar(miaId, noraId)
      _ = assertEquals((mine.isDefined, stranger.isDefined), (true, false))
      (_, net) <-
        call(e, Method.POST, "/api/networks", Some(NetworkReq("アイコン", Some("10.60.0.0/24")).asJson), cookie = Some(mia))
      netId = net.hcursor.get[UUID]("id").toOption.get
      _ <- call(
        e,
        Method.POST,
        s"/api/networks/$netId/members",
        Some(MemberReq("nora@example.com").asJson),
        cookie = Some(mia)
      )
      member <- e.users.avatar(miaId, noraId)
      _ = assert(member.isDefined)
    } yield ()
  }

  test("承認の知らせ: 別のセッションでも出て、既読にすると消え、他人は既読にできない. 端末を外すと deviceId が空になり、30 日を過ぎたものは出ず掃除で消える") {
    val e = fixture()
    def notices(c: String) =
      call(e, Method.GET, "/api/device-notices", cookie = Some(c)).map { (st, j) =>
        assertEquals(st, Status.Ok, j.noSpaces)
        j.as[List[DeviceNoticeDto]].toOption.get
      }
    for {
      quin <- login(e, "quin")
      // 承認したのとは別のブラウザ（別のセッション）
      quin2 <- login(e, "quin")
      rex <- login(e, "rex")
      (dId, _) <- register(e, quin, "spy", key(150), Nil)
      ns <- notices(quin2)
      _ = assertEquals(
        ns.map(n => (n.deviceId, n.name, n.os, n.clientIp)),
        List((Some(dId), "spy", "linux", Some("127.0.0.1")))
      )
      n = ns.head
      _ <- notices(rex).map(l => assertEquals(l, Nil))
      // 他人は既読にできない
      (s1, _) <- call(e, Method.POST, s"/api/device-notices/${n.id}/read", cookie = Some(rex))
      _ = assertEquals(s1, Status.NotFound)
      // 心当たりがない端末を外すと、知らせは残り（端末は空）、既読にすると消える
      (s2, _) <- call(e, Method.DELETE, s"/api/devices/$dId", cookie = Some(quin2))
      _ = assertEquals(s2, Status.NoContent)
      _ <- notices(quin).map(l => assertEquals(l.map(_.deviceId), List(None)))
      (s3, _) <- call(e, Method.POST, s"/api/device-notices/${n.id}/read", cookie = Some(quin2))
      _ = assertEquals(s3, Status.NoContent)
      _ <- notices(quin).map(l => assertEquals(l, Nil))
      (s4, _) <- call(e, Method.POST, s"/api/device-notices/${n.id}/read", cookie = Some(quin))
      _ = assertEquals(s4, Status.NotFound)
      // 30 日を過ぎた知らせは、既読にしていなくても出ず、掃除で消える
      _ <- register(e, quin, "old", key(151), Nil)
      _ <- sql"update device_notice set approved_at = now() - interval '31 days' where device_name = 'old'".update.run
        .transact(e.xa)
      _ <- notices(quin).map(l => assertEquals(l, Nil))
      _ <- e.users.purgeExpired(java.time.Instant.now())
      left <- sql"select count(*)::int from device_notice where device_name = 'old'".query[Int].unique.transact(e.xa)
      _ = assertEquals(left, 0)
    } yield ()
  }

  test("メンバーの追加: いない・無効・すでにメンバーでも同じ 204 で、stiti にいる人でも sruru に問い合わせ、一覧に出るのは加えた人だけ") {
    val e = fixture()
    def add(who: String, cookie: String, netId: UUID, role: String = NetRole.Member) =
      call(e, Method.POST, s"/api/networks/$netId/members", Some(MemberReq(who, role).asJson), cookie = Some(cookie))
    for {
      sam <- login(e, "sam")
      _ <- login(e, "tess")
      _ <- login(e, "ugo")
      ugo <- e.users.resolve("ugo@example.com").map(_.get)
      _ <- e.users.setDisabled(ugo.id, true)
      (_, net) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("揃える").asJson), cookie = Some(sam))
      netId = net.hcursor.get[UUID]("id").toOption.get
      _ = directoryQueries.clear()
      rs <- List(
        add("tess@example.com", sam, netId), // stiti にいる
        add("tess@example.com", sam, netId, NetRole.Owner), // すでにメンバー（役割を変える）
        add("nobody@example.com", sam, netId), // sruru にも stiti にもいない
        add("ugo@example.com", sam, netId), // 無効にされている
        add(UUID.randomUUID().toString, sam, netId) // いない ID
      ).sequence
      _ = assertEquals(rs.map(_._1), List.fill(5)(Status.NoContent), rs.map(_._2.noSpaces))
      _ = assertEquals(rs.map(_._2), List.fill(5)(Json.Null))
      // stiti にいる人（tess）でも、メールアドレスなら毎回 sruru に問い合わせる（ID では問い合わせない）
      _ = assertEquals(
        directoryQueries.toArray.toList,
        List("tess@example.com", "tess@example.com", "nobody@example.com", "ugo@example.com")
      )
      (_, detail) <- call(e, Method.GET, s"/api/networks/$netId", cookie = Some(sam))
      ms = detail.hcursor.downField("members").as[List[MemberDto]].toOption.get
      _ = assertEquals(ms.map(m => (m.user.name, m.role)).toSet, Set("sam" -> NetRole.Owner, "tess" -> NetRole.Owner))
    } yield ()
  }

  test("メンバーの追加: 利用者ごとに 1 分の回数を数え、超えたら 429（Retry-After 付き）. ほかの人は数えない") {
    val e = fixture()
    def add(cookie: String, netId: UUID, n: Int) =
      call(
        e,
        Method.POST,
        s"/api/networks/$netId/members",
        Some(MemberReq(s"limit-$n@example.com").asJson),
        cookie = Some(cookie)
      )
    for {
      vic <- login(e, "vic")
      wes <- login(e, "wes")
      (_, n1) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("数える1").asJson), cookie = Some(vic))
      (_, n2) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("数える2").asJson), cookie = Some(wes))
      net1 = n1.hcursor.get[UUID]("id").toOption.get
      net2 = n2.hcursor.get[UUID]("id").toOption.get
      ok <- (1 to MemberAddLimit).toList.traverse(add(vic, net1, _))
      _ = assertEquals(ok.map(_._1), List.fill(MemberAddLimit)(Status.NoContent))
      _ = directoryQueries.clear()
      (s1, b1) <- add(vic, net1, 99)
      _ = assertEquals((s1, b1.hcursor.get[String]("code").toOption), (Status.TooManyRequests, Some("STITI-2016")))
      // 断ったときは sruru に問い合わせない
      _ = assertEquals(directoryQueries.toArray.toList, Nil)
      (s2, _) <- add(wes, net2, 1)
      _ = assertEquals(s2, Status.NoContent)
    } yield ()
  }

  test("メンバーに加えられた知らせ: 加えられた人にだけ出て、役割を変えても増えず、既読にすると消え、他人は既読にできない. ネットワークを消すと networkId が空になり、30 日を過ぎたものは出ず掃除で消える") {
    val e = fixture()
    def notices(c: String) =
      call(e, Method.GET, "/api/member-notices", cookie = Some(c)).map { (st, j) =>
        assertEquals(st, Status.Ok, j.noSpaces)
        j.as[List[MemberNoticeDto]].toOption.get
      }
    def add(cookie: String, netId: UUID, who: String, role: String = NetRole.Member) =
      call(e, Method.POST, s"/api/networks/$netId/members", Some(MemberReq(who, role).asJson), cookie = Some(cookie))
    for {
      xan <- login(e, "xan")
      yui <- login(e, "yui")
      (_, net) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("知らせ").asJson), cookie = Some(xan))
      netId = net.hcursor.get[UUID]("id").toOption.get
      _ <- add(xan, netId, "yui@example.com")
      // すでにメンバーなら役割を変えるだけで、知らせは増えない
      _ <- add(xan, netId, "yui@example.com", NetRole.Owner)
      ns <- notices(yui)
      _ = assertEquals(
        ns.map(n => (n.networkId, n.networkName, n.addedBy, n.role)),
        List((Some(netId), "知らせ", "xan", NetRole.Member))
      )
      n = ns.head
      // 加えた人（作った人）には出ない. 他人は既読にできない
      _ <- notices(xan).map(l => assertEquals(l, Nil))
      (s1, _) <- call(e, Method.POST, s"/api/member-notices/${n.id}/read", cookie = Some(xan))
      _ = assertEquals(s1, Status.NotFound)
      // ネットワークを消しても知らせは残り（ネットワークは空）、既読にすると消える
      (s2, _) <- call(e, Method.DELETE, s"/api/networks/$netId", cookie = Some(xan))
      _ = assertEquals(s2, Status.NoContent)
      _ <- notices(yui).map(l => assertEquals(l.map(_.networkId), List(None)))
      (s3, _) <- call(e, Method.POST, s"/api/member-notices/${n.id}/read", cookie = Some(yui))
      _ = assertEquals(s3, Status.NoContent)
      _ <- notices(yui).map(l => assertEquals(l, Nil))
      (s4, _) <- call(e, Method.POST, s"/api/member-notices/${n.id}/read", cookie = Some(yui))
      _ = assertEquals(s4, Status.NotFound)
      // 30 日を過ぎた知らせは、既読にしていなくても出ず、掃除で消える
      (_, net2) <- call(e, Method.POST, "/api/networks", Some(NetworkReq("古い").asJson), cookie = Some(xan))
      _ <- add(xan, net2.hcursor.get[UUID]("id").toOption.get, "yui@example.com")
      _ <- sql"update member_notice set added_at = now() - interval '31 days' where network_name = '古い'".update.run
        .transact(e.xa)
      _ <- notices(yui).map(l => assertEquals(l, Nil))
      _ <- e.users.purgeExpired(java.time.Instant.now())
      left <- sql"select count(*)::int from member_notice where network_name = '古い'".query[Int].unique.transact(e.xa)
      _ = assertEquals(left, 0)
    } yield ()
  }

  /** テスト用の JWT（署名は確かめないところで使う）. */
  private def jwt(claims: Json): String = {
    val b64 = java.util.Base64.getUrlEncoder.withoutPadding
    def enc(j: Json) = b64.encodeToString(j.noSpaces.getBytes("UTF-8"))
    s"${enc(Json.obj("alg" -> "ML-DSA-65".asJson))}.${enc(claims)}.${b64.encodeToString(Array.fill(64)(7.toByte))}"
  }

  private val idClaims = Json.obj(
    "iss" -> "http://sruru.test".asJson,
    "aud" -> "stiti".asJson,
    "sub" -> "sruru:sara".asJson,
    "email" -> "sara@example.com".asJson,
    "nonce" -> "n-1".asJson,
    "sbirds_app" -> "社内 VPN".asJson,
    "sbirds_apps" -> Json.obj("stui" -> "チャット".asJson)
  )

  test("セッション: ID トークンそのものは持たず要る項目だけを持つ. 前の版の ID トークンでもアプリの一覧が読め、ログアウトで消える") {
    val e = fixture()
    def stored(cookie: String) = {
      val hash = sbirds.auth.Crypto.sha256(cookie.dropWhile(_ != '=').drop(1))
      sql"select sso_claims from session where token_hash = $hash".query[Option[String]].option.transact(e.xa)
    }
    def appNames(c: String) =
      call(
        e,
        Method.GET,
        "/api/me",
        cookie = Some(c)
      ).map(_._2.hcursor.get[Map[String, String]]("appNames").toOption.get)
    val expected = Map(
      "_self" -> "社内 VPN",
      "stui" -> "チャット",
      "_sso:iss" -> "http://sruru.test",
      "_sso:aud" -> "stiti",
      "_sso:sub" -> "sruru:sara"
    )
    for {
      u <- e.users.upsert("sruru:sara", "sara", Some("sara@example.com"), None)
      res = sbirds.auth.LoginResult(sbirds.auth.Identity("sruru:sara", None, "sara", Nil), jwt(idClaims))
      c1 <- e.sess.issue(u, Some(res.sessionClaims)).map(c => s"${c.name}=${c.content}")
      v <- stored(c1)
      kept = v.flatten.flatMap(parse(_).toOption).flatMap(_.asObject).map(_.keys.toSet)
      _ = assertEquals(kept, Some(Set("iss", "aud", "sub", "sbirds_app", "sbirds_apps")))
      _ = assert(!v.flatten.exists(_.contains("sara@example.com")), v)
      _ <- appNames(c1).map(assertEquals(_, expected))
      // 前の版が保存した ID トークンそのもの（移し替えで読めなかった値が残っていても）も読める
      c2 <- e.sess.issue(u, Some(jwt(idClaims))).map(c => s"${c.name}=${c.content}")
      _ <- appNames(c2).map(assertEquals(_, expected))
      // ログアウト: セッションを消し、IdP に ID トークンを渡さない（OIDC が無いので画面のログインへ）
      (s1, out) <- call(e, Method.POST, "/auth/logout", cookie = Some(c1))
      _ = assertEquals((s1, out.hcursor.get[String]("redirect").toOption), (Status.Ok, Some("/login?loggedOut=1")))
      _ <- stored(c1).map(assertEquals(_, None))
    } yield ()
  }

  test("移し替え V9: 前の版の形（id_token の列）のセッションを、要る項目だけ sso_claims に移してから id_token の列を消す") {
    val e = fixture()
    val migration =
      scala.io.Source.fromResource("db/migration/V9__session_drop_id_token.sql", getClass.getClassLoader).mkString
    // 前の版の形の表を別の schema に作って流す（テストの DB の session の表は、もう id_token の列を持たない）
    val schema = s"mig_${UUID.randomUUID().toString.replace("-", "").take(12)}"
    val kept = """{"sub":"sruru:new"}"""
    def row(n: Int, idToken: Option[String], claims: Option[String]) =
      sql"insert into session (token_hash, id_token, sso_claims) values (${Array(n.toByte)}, $idToken, $claims)".update.run
    val run = for {
      _ <- Fragment.const(s"create schema $schema").update.run
      _ <- Fragment.const(s"set local search_path to $schema").update.run
      _ <- sql"create table session (token_hash bytea primary key, sso_claims text, id_token text)".update.run
      _ <- row(1, Some(jwt(idClaims)), None)
      _ <- row(2, Some("a.!!!.b"), None)
      _ <- row(3, None, None)
      _ <- row(4, Some(jwt(idClaims)), Some(kept))
      _ <- Fragment.const(migration).update.run
      vs <-
        sql"select get_byte(token_hash, 0), sso_claims from session order by token_hash".query[(Int, Option[String])]
          .to[List]
      cols <- sql"select column_name::text from information_schema.columns where table_schema = $schema order by 1"
        .query[String].to[List]
      _ <- Fragment.const(s"drop schema $schema cascade").update.run
    } yield (vs, cols)
    run.transact(e.xa).map { (vs, cols) =>
      assertEquals(
        vs.head._2.flatMap(parse(_).toOption),
        Some(Json.obj(
          "iss" -> "http://sruru.test".asJson,
          "aud" -> "stiti".asJson,
          "sub" -> "sruru:sara".asJson,
          "sbirds_apps" -> Json.obj("stui" -> "チャット".asJson),
          "sbirds_app" -> "社内 VPN".asJson
        ))
      )
      // 読めない値・空の値は空のまま. sso_claims が入っている行はそのまま
      assertEquals(vs.tail, List(2 -> None, 3 -> None, 4 -> Some(kept)))
      assertEquals(cols, List("sso_claims", "token_hash"))
    }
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

  test("値の変更の知らせで、名前・メールアドレス・画像をログインを待たずに合わせる") {
    val e = fixture()
    login(e, "rename") *> sbirds.testkit.IdpUpdatedCheck(e.xa, e.idpEvents, "dev:rename")
  }
}
