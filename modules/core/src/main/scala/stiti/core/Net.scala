package stiti.core

import java.net.Inet6Address
import java.util.Base64

/** IPv4 のアドレス（32 ビットの値で持つ）. */
final case class Ip4(value: Long) {
  override def toString: String =
    List(24, 16, 8, 0).map(s => (value >> s) & 0xff).mkString(".")
}

object Ip4 {

  /** "100.80.1.2" の形だけを読む（ホスト名は引かない）. */
  def parse(s: String): Option[Ip4] = {
    val parts = s.trim.split("\\.", -1)
    if parts.length != 4 then None
    else {
      val ns = parts.map(p =>
        if p.nonEmpty && p.length <= 3 && p.forall(_.isDigit) && !(p.length > 1 && p.startsWith("0")) then p.toInt
        else -1
      )
      if ns.exists(n => n < 0 || n > 255) then None
      else Some(Ip4(ns.foldLeft(0L)((a, n) => (a << 8) | n)))
    }
  }
}

/** IPv4 の CIDR（例 100.80.1.0/24）. base はネットワークのアドレス（ホスト部が 0）. */
final case class Cidr(base: Ip4, prefix: Int) {
  def size: Long = 1L << (32 - prefix)
  private def mask: Long = (0xffffffffL << (32 - prefix)) & 0xffffffffL
  def contains(ip: Ip4): Boolean = (ip.value & mask) == base.value
  def broadcast: Ip4 = Ip4(base.value + size - 1)
  def overlaps(o: Cidr): Boolean = contains(o.base) || o.contains(base)

  /**
   * 端末に割り当ててよいアドレスか. ネットワークのアドレス・ブロードキャストと、
   * 慣習で避ける最後のオクテットが 0・255 のアドレスを除く.
   */
  def assignable(ip: Ip4): Boolean =
    contains(ip) && ip != base && ip != broadcast && (ip.value & 0xff) != 0 && (ip.value & 0xff) != 255

  /** used（使っているアドレス）を避けた、割り当てられる最小のアドレス. */
  def firstFree(used: Set[Ip4]): Option[Ip4] =
    Iterator.iterate(base.value + 1)(_ + 1).takeWhile(_ < broadcast.value).map(Ip4(_))
      .find(ip => assignable(ip) && !used.contains(ip))

  override def toString: String = s"$base/$prefix"
}

object Cidr {
  val MinPrefix = 16
  val MaxPrefix = 30

  /** 既定のネットワークを選ぶ範囲（CGNAT の 100.64.0.0/10 の一部）. 100.80.<n>.0/24. */
  def defaultFor(n: Int): Cidr = Cidr(Ip4((100L << 24) | (80L << 16) | (n.toLong << 8)), 24)

  /** 使っていない既定の /24（100.80.0.0〜100.80.255.0）. */
  def nextDefault(taken: List[Cidr]): Option[Cidr] = (1 to 255).iterator.map(defaultFor).find(c =>
    !taken.exists(_.overlaps(c))
  )

  /** "a.b.c.d/n". ホスト部に 1 があれば誤りにする（意図しない範囲を防ぐ）. */
  def parse(s: String): Either[String, Cidr] =
    s.trim.split("/", -1) match {
      case Array(ip, p) if p.nonEmpty && p.length <= 2 && p.forall(_.isDigit) =>
        val prefix = p.toInt
        Ip4.parse(ip) match {
          case None => Left("CIDR のアドレスが正しくありません（例 100.80.1.0/24）")
          case Some(_) if prefix < MinPrefix || prefix > MaxPrefix =>
            Left(s"CIDR の長さは /$MinPrefix〜/$MaxPrefix にしてください")
          case Some(a) =>
            val c = Cidr(Ip4(a.value & ((0xffffffffL << (32 - prefix)) & 0xffffffffL)), prefix)
            if c.base != a then Left(s"CIDR のホスト部が 0 ではありません（${c} のことですか）") else Right(c)
        }
      case _ => Left("CIDR は a.b.c.d/n の形で書いてください（例 100.80.1.0/24）")
    }
}

/** WireGuard の公開鍵（base64 の 32 バイト）. */
object NodeKey {
  def parse(s: String): Either[String, Array[Byte]] =
    scala.util.Try(Base64.getDecoder.decode(s.trim)).toOption.filter(_.length == 32)
      .toRight("nodeKey は WireGuard の公開鍵（base64 の 32 バイト）にしてください")

  def encode(b: Array[Byte]): String = Base64.getEncoder.encodeToString(b)

  /** 決まった形（base64 で読み直した値）にそろえる. */
  def normalize(s: String): Either[String, String] = parse(s).map(encode)
}

/** 端末が知らせる UDP のエンドポイント（ip:port. IPv6 は [addr]:port）. */
object Endpoint {
  val Max = 16

  def valid(s: String): Boolean = {
    val (host, port) =
      if s.startsWith("[") then
        s.indexOf("]:") match {
          case -1 => ("", "")
          case i => (s.substring(1, i), s.substring(i + 2))
        }
      else
        s.lastIndexOf(':') match {
          case -1 => ("", "")
          case i => (s.substring(0, i), s.substring(i + 1))
        }
    val portOk = port.nonEmpty && port.length <= 5 && port.forall(_.isDigit) && (1 to 65535).contains(port.toInt)
    // 名前は引かない（リテラルとしてだけ読む）
    val hostOk =
      if s.startsWith("[") then
        host.nonEmpty && host.length <= 45 && scala.util.Try(Inet6Address.ofLiteral(host)).isSuccess
      else Ip4.parse(host).isDefined
    portOk && hostOk
  }

  /** 正しい形のものだけを、重ならないように Max 個まで（確かめる前に件数を絞り、大量に送られても重くしない）. */
  def clean(xs: List[String]): List[String] = xs.take(Max * 2).map(_.trim).filter(valid).distinct.take(Max)
}
