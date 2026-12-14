package stiti.core

import java.net.{InetAddress, InetSocketAddress}
import java.nio.ByteBuffer

class CoreSpec extends munit.FunSuite {

  private def cidr(s: String): Cidr = Cidr.parse(s).fold(e => fail(e), identity)
  private def ip(s: String): Ip4 = Ip4.parse(s).getOrElse(fail(s"ip $s"))

  test("IPv4 のアドレスを読む") {
    assertEquals(Ip4.parse("100.80.1.2").map(_.toString), Some("100.80.1.2"))
    assertEquals(Ip4.parse("256.1.1.1"), None)
    assertEquals(Ip4.parse("01.1.1.1"), None) // 先頭の 0 は 8 進数と紛らわしいので読まない
    assertEquals(Ip4.parse("1.1.1"), None)
    assertEquals(Ip4.parse("a.b.c.d"), None)
  }

  test("CIDR を読む（長さの範囲・ホスト部）") {
    assertEquals(cidr("100.80.1.0/24").toString, "100.80.1.0/24")
    assert(Cidr.parse("100.80.1.5/24").left.exists(_.contains("100.80.1.0/24")))
    assert(Cidr.parse("10.0.0.0/8").isLeft)
    assert(Cidr.parse("10.0.0.0/31").isLeft)
    assert(Cidr.parse("10.0.0.0").isLeft)
    assertEquals(cidr("10.1.0.0/16").size, 65536L)
  }

  test("割り当てられるアドレスと、空いている最小のアドレス") {
    val c = cidr("100.80.1.0/24")
    assert(!c.assignable(ip("100.80.1.0")))
    assert(!c.assignable(ip("100.80.1.255")))
    assert(!c.assignable(ip("100.80.2.1")))
    assert(c.assignable(ip("100.80.1.1")))
    assertEquals(c.firstFree(Set.empty), Some(ip("100.80.1.1")))
    assertEquals(c.firstFree(Set(ip("100.80.1.1"), ip("100.80.1.2"))), Some(ip("100.80.1.3")))
    // /16 では .0・.255 で終わるアドレスも避ける
    val big = cidr("10.1.0.0/16")
    assertEquals(big.firstFree((1 to 254).map(i => Ip4(big.base.value + i)).toSet), Some(ip("10.1.1.1")))
    // /30 は 2 台まで
    val small = cidr("10.9.9.0/30")
    assertEquals(small.firstFree(Set(ip("10.9.9.1"), ip("10.9.9.2"))), None)
  }

  test("CIDR の重なりと、既定の CIDR の選び方") {
    assert(cidr("100.80.0.0/16").overlaps(cidr("100.80.5.0/24")))
    assert(!cidr("100.80.1.0/24").overlaps(cidr("100.80.2.0/24")))
    assertEquals(Cidr.nextDefault(Nil).map(_.toString), Some("100.80.1.0/24"))
    assertEquals(
      Cidr.nextDefault(List(cidr("100.80.1.0/24"), cidr("100.80.2.0/24"))).map(_.toString),
      Some("100.80.3.0/24")
    )
    assertEquals(Cidr.nextDefault(List(cidr("100.80.0.0/16"))), None)
  }

  test("端末の鍵（base64 の 32 バイト）") {
    val k = DeviceKey.encode(Array.fill(32)(7.toByte))
    assertEquals(DeviceKey.normalize(" " + k + " "), Right(k))
    assert(DeviceKey.parse(DeviceKey.encode(Array.fill(31)(1.toByte))).isLeft)
    assert(DeviceKey.parse("!!").isLeft)
  }

  test("端末の鍵の項目は、JSON では nodeKey のまま（動いている端末・画面との互換）") {
    import io.circe.parser.decode
    import io.circe.syntax.*
    import stiti.shared.*
    def keys(j: io.circe.Json) = j.asObject.get.keys.toSet
    val dev = DeviceDto(java.util.UUID.randomUUID(), "pc", "linux", "k", true, None, "2026-01-01T00:00:00Z", Nil)
    assert(keys(dev.asJson).contains("nodeKey") && !keys(dev.asJson).contains("deviceKey"))
    assertEquals(decode[DeviceDto](dev.asJson.noSpaces), Right(dev))
    val auth = DeviceAuthDto("ABCD-EFGH", "pc", "linux", "k", None, "a", "b")
    assert(keys(auth.asJson).contains("nodeKey") && !keys(auth.asJson).contains("deviceKey"))
    assertEquals(decode[DeviceAuthDto](auth.asJson.noSpaces), Right(auth))
    assertEquals(decode[DeviceStartReq]("""{"name":"pc","nodeKey":"k"}"""), Right(DeviceStartReq("pc", "", "k")))
    assertEquals(DeviceStartReq("pc", "linux", "k").asJson.noSpaces, """{"name":"pc","os":"linux","nodeKey":"k"}""")
    assertEquals(decode[DeviceKeyReq]("""{"nodeKey":"k"}"""), Right(DeviceKeyReq("k")))
    assertEquals(DeviceKeyReq("k").asJson.noSpaces, """{"nodeKey":"k"}""")
  }

  test("エンドポイント（ip:port と [v6]:port）") {
    assert(Endpoint.valid("203.0.113.5:51820"))
    assert(Endpoint.valid("[2001:db8::1]:51820"))
    assert(!Endpoint.valid("example.com:51820")) // 名前は引かない
    assert(!Endpoint.valid("[bad.cafe]:51820")) // [] の中も名前は引かない（IPv6 のリテラルだけ）
    assert(!Endpoint.valid("[abc]:51820"))
    assert(!Endpoint.valid("203.0.113.5:0"))
    assert(!Endpoint.valid("203.0.113.5"))
    assertEquals(
      Endpoint.clean(List("1.2.3.4:5", "1.2.3.4:5", "x", "5.6.7.8:9")),
      List("1.2.3.4:5", "5.6.7.8:9")
    )
    assertEquals(Endpoint.clean((1 to 30).map(i => s"10.0.0.$i:1000").toList).size, Endpoint.Max)
  }

  // エンドポイントの決まり（docs/design.md）. 端末側の stiti_proto::cidr::is_routable のテストと同じ例
  test("エンドポイント: ループバック・未指定・マルチキャスト・ブロードキャスト・リンクローカル・ポート 0 は使わない") {
    for (e <- List("198.51.100.7:51820", "10.0.0.2:1", "[2001:db8::1]:51820")) assert(Endpoint.valid(e), e)
    for (
      e <- List(
        "127.0.0.1:1",
        "0.0.0.0:1",
        "224.0.0.1:1",
        "255.255.255.255:1",
        "169.254.1.1:1",
        "198.51.100.7:0",
        "[::1]:1",
        "[::]:1",
        "[fe80::1]:1",
        "[ff02::1]:1"
      )
    ) assert(!Endpoint.valid(e), e)
  }

  test("エンドポイント: つないできた IP と違うグローバルなアドレスは 2 個まで（LAN・CGNAT の中は数えない）") {
    val eps = List("203.0.113.1:1", "203.0.113.2:1", "203.0.113.3:1", "198.51.100.7:1", "10.0.0.2:1", "100.80.1.2:1")
    assertEquals(
      Endpoint.clean(eps, Some("198.51.100.7")),
      List("203.0.113.1:1", "203.0.113.2:1", "198.51.100.7:1", "10.0.0.2:1", "100.80.1.2:1")
    )
    // つないできた IP が分からなければ絞らない
    assertEquals(Endpoint.clean(eps), eps)
  }

  private def bindingRequest(tx: Array[Byte]): Array[Byte] =
    ByteBuffer.allocate(20).putShort(Stun.BindingRequest.toShort).putShort(0).putInt(Stun.MagicCookie).put(tx).array()

  test("STUN: Binding の要求に、送り主のアドレスを返す（IPv4・IPv6）") {
    val tx = Array.tabulate(12)(_.toByte)
    assertEquals(Stun.parseBindingRequest(bindingRequest(tx)).map(_.toList), Some(tx.toList))
    for (
      from <- List(
        new InetSocketAddress(InetAddress.getByName("203.0.113.5"), 51820),
        new InetSocketAddress(InetAddress.getByName("2001:db8::1"), 3478)
      )
    ) {
      val res = Stun.bindingSuccess(tx, from)
      assertEquals(Stun.parseMapped(res), Some(from))
      assertEquals(ByteBuffer.wrap(res).getShort(0).toInt, Stun.BindingSuccess)
    }
  }

  test("STUN: Binding の要求でないものは読まない") {
    val tx = new Array[Byte](12)
    val req = bindingRequest(tx)
    assertEquals(Stun.parseBindingRequest(req.take(19)), None)
    val badCookie = req.clone(); badCookie(4) = 0
    assertEquals(Stun.parseBindingRequest(badCookie), None)
    val response = req.clone(); response(0) = 1; response(1) = 1
    assertEquals(Stun.parseBindingRequest(response), None)
  }

  test("中継のフレーム") {
    val key = Array.tabulate(32)(i => (i + 1).toByte)
    val f = Relay.decode(Relay.encode(Relay.Send, key, Array[Byte](9, 8, 7))).get
    assertEquals(f.kind, Relay.Send)
    assertEquals(f.key.toList, key.toList)
    assertEquals(f.payload.toList, List[Byte](9, 8, 7))
    assertEquals(Relay.decode(new Array[Byte](10)), None)
    assertEquals(Relay.decode(new Array[Byte](Relay.HeaderSize + Relay.MaxPayload + 1)), None)
  }

  test("中継の送る量の制限（トークンバケット）") {
    var now = 0L
    val b = new Relay.Bucket(rate = 1000, burst = 1500, now = () => now)
    assert(b.take(1500))
    assert(!b.take(1))
    now += 500_000_000L // 0.5 秒で 500 バイト戻る
    assert(b.take(500))
    assert(!b.take(1))
  }

  test("登録のコード") {
    val c = DeviceCode.userCode(new java.security.SecureRandom())
    assert(c.matches("[A-Z2-9]{4}-[A-Z2-9]{4}"), c)
    assertEquals(DeviceCode.normalize(c.toLowerCase.replace("-", " ")), Some(c))
    assertEquals(DeviceCode.normalize("ABCD-EFG0"), None) // 0 は使わない
  }
}
