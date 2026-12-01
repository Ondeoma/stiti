package stiti.core

import java.net.{Inet4Address, Inet6Address, InetAddress, InetSocketAddress}
import java.nio.{ByteBuffer, ByteOrder}

/**
 * STUN（RFC 5389）の Binding だけ. 要求を受けたら、送り主のアドレスを XOR-MAPPED-ADDRESS に入れて返す.
 * 認証・FINGERPRINT は扱わない（状態を持たない）.
 */
object Stun {
  val MagicCookie: Int = 0x2112a442
  val BindingRequest: Int = 0x0001
  val BindingSuccess: Int = 0x0101
  val XorMappedAddress: Int = 0x0020
  val HeaderSize = 20

  /** Binding の要求なら、トランザクション ID（12 バイト）. */
  def parseBindingRequest(b: Array[Byte]): Option[Array[Byte]] =
    if b.length < HeaderSize then None
    else {
      val bb = ByteBuffer.wrap(b).order(ByteOrder.BIG_ENDIAN)
      val tpe = bb.getShort(0) & 0xffff
      val len = bb.getShort(2) & 0xffff
      val cookie = bb.getInt(4)
      // 先頭の 2 ビットは 0. 長さは 4 の倍数で、実際の大きさと合う
      if tpe != BindingRequest || cookie != MagicCookie || len % 4 != 0 || HeaderSize + len != b.length then None
      else Some(b.slice(8, 20))
    }

  /** Binding Success（XOR-MAPPED-ADDRESS だけ）. */
  def bindingSuccess(txId: Array[Byte], from: InetSocketAddress): Array[Byte] = {
    val addr = from.getAddress
    val raw = addr.getAddress
    val (family, attrLen) = addr match {
      case _: Inet4Address => (1, 8)
      case _: Inet6Address => (2, 20)
      case _ => (1, 8)
    }
    val bb = ByteBuffer.allocate(HeaderSize + 4 + attrLen).order(ByteOrder.BIG_ENDIAN)
    bb.putShort(BindingSuccess.toShort).putShort((4 + attrLen).toShort).putInt(MagicCookie).put(txId)
    bb.putShort(XorMappedAddress.toShort).putShort(attrLen.toShort)
    bb.put(0.toByte).put(family.toByte).putShort((from.getPort ^ (MagicCookie >>> 16)).toShort)
    // アドレスは magic cookie（IPv6 はその後ろにトランザクション ID）と XOR する
    val key = ByteBuffer.allocate(16).putInt(MagicCookie).put(txId).array()
    raw.indices.foreach(i => bb.put((raw(i) ^ key(i)).toByte))
    bb.array()
  }

  /** Binding Success から XOR-MAPPED-ADDRESS を読む（テスト・確認用）. */
  def parseMapped(b: Array[Byte]): Option[InetSocketAddress] =
    if b.length < HeaderSize then None
    else {
      val bb = ByteBuffer.wrap(b).order(ByteOrder.BIG_ENDIAN)
      val txId = b.slice(8, 20)
      val key = ByteBuffer.allocate(16).putInt(MagicCookie).put(txId).array()
      var pos = HeaderSize
      var out: Option[InetSocketAddress] = None
      while out.isEmpty && pos + 4 <= b.length do {
        val t = bb.getShort(pos) & 0xffff
        val l = bb.getShort(pos + 2) & 0xffff
        if t == XorMappedAddress && pos + 4 + l <= b.length then {
          val fam = b(pos + 5)
          val port = (bb.getShort(pos + 6) & 0xffff) ^ (MagicCookie >>> 16)
          val n = if fam == 1 then 4 else 16
          val raw = Array.tabulate(n)(i => (b(pos + 8 + i) ^ key(i)).toByte)
          out = Some(new InetSocketAddress(InetAddress.getByAddress(raw), port))
        }
        pos += 4 + ((l + 3) & ~3)
      }
      out
    }
}
