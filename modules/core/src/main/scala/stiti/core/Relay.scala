package stiti.core

/**
 * 中継のフレーム: [種類 1 バイト][相手のノード鍵 32 バイト][中身]. 中身は WireGuard の暗号化済みのパケット（中継は読まない）.
 */
object Relay {
  val Send: Byte = 0x01
  val Recv: Byte = 0x02
  val PeerGone: Byte = 0x03
  val KeepAlive: Byte = 0x04
  val KeySize = 32
  val HeaderSize: Int = 1 + KeySize
  val MaxPayload = 2048

  // 中継どうし（メッシュ. 複数台の構成）のフレーム. 中身の形は端末とのフレームと同じ.
  // つないだ側 → 受けた側: FORWARD（受けた側につないでいる端末へ運ぶ）.
  // 受けた側 → つないだ側: PRESENT・ABSENT（受けた側に端末がつないだ・切れた. 鍵は端末のノード鍵）
  val MeshPresent: Byte = 0x10
  val MeshAbsent: Byte = 0x11
  val MeshForward: Byte = 0x12
  val MeshHeaderSize: Int = 1 + KeySize * 2

  final case class Frame(kind: Byte, key: Array[Byte], payload: Array[Byte])

  /** FORWARD: [0x12][宛先の鍵 32][送り主の鍵 32][中身]. */
  final case class Forward(dst: Array[Byte], src: Array[Byte], payload: Array[Byte])

  def encodeForward(dst: Array[Byte], src: Array[Byte], payload: Array[Byte]): Array[Byte] = {
    val out = new Array[Byte](MeshHeaderSize + payload.length)
    out(0) = MeshForward
    System.arraycopy(dst, 0, out, 1, KeySize)
    System.arraycopy(src, 0, out, 1 + KeySize, KeySize)
    System.arraycopy(payload, 0, out, MeshHeaderSize, payload.length)
    out
  }

  def decodeForward(b: Array[Byte]): Option[Forward] =
    if b.length <= MeshHeaderSize || b.length > MeshHeaderSize + MaxPayload || b(0) != MeshForward then None
    else Some(Forward(b.slice(1, 1 + KeySize), b.slice(1 + KeySize, MeshHeaderSize), b.drop(MeshHeaderSize)))

  def decode(b: Array[Byte]): Option[Frame] =
    if b.length < HeaderSize || b.length > HeaderSize + MaxPayload then None
    else Some(Frame(b(0), b.slice(1, HeaderSize), b.drop(HeaderSize)))

  /** KEEPALIVE のフレーム（鍵は 0. 中継・中継どうしで共有し、書き換えない）. */
  val KeepAliveFrame: Array[Byte] = encode(KeepAlive, new Array[Byte](KeySize))

  def encode(kind: Byte, key: Array[Byte], payload: Array[Byte] = Array.emptyByteArray): Array[Byte] = {
    val out = new Array[Byte](HeaderSize + payload.length)
    out(0) = kind
    System.arraycopy(key, 0, out, 1, KeySize)
    System.arraycopy(payload, 0, out, HeaderSize, payload.length)
    out
  }

  /**
   * 送る量の制限（トークンバケット. rate バイト/秒、burst バイトまでためられる）. 1 つの接続の中だけで使う（同期は不要）.
   */
  final class Bucket(rate: Long, burst: Long, now: () => Long = () => System.nanoTime()) {
    private var tokens = burst.toDouble
    private var last = now()

    def take(n: Int): Boolean = {
      val t = now()
      tokens = math.min(burst.toDouble, tokens + (t - last) / 1e9 * rate)
      last = t
      if tokens >= n then { tokens -= n; true }
      else false
    }
  }
}

/** 登録のコード. 利用者が打つ userCode は、読み違えやすい文字（0・O・1・I など）を除いた 8 文字（XXXX-XXXX）. */
object DeviceCode {
  private val alphabet = "ABCDEFGHJKLMNPQRSTUVWXYZ23456789"

  def userCode(rnd: java.security.SecureRandom): String = {
    val cs = Array.fill(8)(alphabet(rnd.nextInt(alphabet.length)))
    s"${cs.take(4).mkString}-${cs.drop(4).mkString}"
  }

  /** 利用者が打った値をそろえる（小文字・空白・ハイフンの有無を許す）. */
  def normalize(s: String): Option[String] = {
    val t = s.toUpperCase.filter(c => c.isLetterOrDigit)
    if t.length == 8 && t.forall(alphabet.contains) then Some(s"${t.take(4)}-${t.drop(4)}") else None
  }
}
