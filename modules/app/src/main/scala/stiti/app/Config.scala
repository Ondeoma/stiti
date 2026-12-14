package stiti.app

import sbirds.http.Env.*
import sbirds.db.*
import cats.effect.*
import cats.syntax.all.*
import com.comcast.ip4s.*
import stiti.api.*
import sbirds.auth.OidcConfig

import scala.concurrent.duration.*

/** 動かす役目（docs/design.md の「サーバー」）. */
enum Role {
  case Coord, Relay, Stun
}

/** 設定は環境変数から読む. */
object Config {

  private def hostOf(url: String): Option[String] =
    scala.util.Try(java.net.URI.create(url).getHost).toOption.flatMap(Option(_)).map(_.toLowerCase)

  def load: IO[AppConfig] = IO.fromEither(
    (for {
      dbUrl <- required("DATABASE_URL")
      dbUser <- required("DATABASE_USER")
      dbPass <- required("DATABASE_PASSWORD")
      pub <- required("PUBLIC_URL").map(_.stripSuffix("/"))
      // 開発用のログインは名前だけでだれにでもなれるので、手元（localhost）かプレビューで開くときだけ（sbirds.http.Env.devLogin）
      devLogin <- devLogin(pub)
      oidc <- (opt("OIDC_ISSUER"), opt("OIDC_CLIENT_ID"), opt("OIDC_CLIENT_SECRET")) match {
        // グループを絞らないと IdP のだれでもネットワークを作れる. 明示したときだけ許す
        case (Some(_), Some(_), Some(_)) if list("OIDC_ALLOWED_GROUPS").isEmpty && !enabled("OIDC_ALLOW_ANY_USER") =>
          Left("OIDC_ALLOWED_GROUPS でログインできるグループを絞ってください（IdP のだれでもログインしてよいときは OIDC_ALLOW_ANY_USER=true）")
        case (Some(i), Some(c), Some(s)) =>
          Right(Some(OidcConfig(
            i,
            c,
            s,
            s"$pub/auth/callback",
            opt("OIDC_GROUPS_CLAIM").getOrElse("groups"),
            Some(list("OIDC_SCOPES")).filter(_.nonEmpty).getOrElse(List("openid", "profile", "email")),
            list("OIDC_ALLOWED_GROUPS").toSet
          )))
        case (None, None, None) if devLogin => Right(None)
        case _ => Left("OIDC_ISSUER・OIDC_CLIENT_ID・OIDC_CLIENT_SECRET を設定してください（開発中は DEV_LOGIN=true で省略できます）")
      }
      rate <- sbirds.http.RateLimitConfig.fromEnv()
      // 待ち受けるアドレス（既定 0.0.0.0. 開発用のログインのときは 127.0.0.1）
      bind <- bindHost(devLogin)
      roles <- Some(list("STITI_ROLES")).filter(_.nonEmpty).getOrElse(List("coord", "relay", "stun")).traverse {
        case "coord" => Right(Role.Coord)
        case "relay" => Right(Role.Relay)
        case "stun" => Right(Role.Stun)
        case r => Left(s"STITI_ROLES に知らない役目があります: $r（coord・relay・stun）")
      }.map(_.toSet)
      stunPort <- int("STUN_PORT").getOrElse(3478) match {
        case p if p >= 0 && p <= 65535 => Port.fromInt(p).toRight("STUN_PORT が正しくありません")
        case _ => Left("STUN_PORT は 0〜65535 にしてください")
      }
      // STUN の待ち受けのアドレス（既定は 0.0.0.0. BIND_HOST とは別に決める）
      stunBind <- opt("STUN_BIND").fold[Either[String, Option[Host]]](Right(None))(h =>
        Host.fromString(h).map(Some(_)).toRight("STUN_BIND は IP アドレスで書いてください")
      )
      // 複数台の構成（NODE_URL・NODE_ID・CLUSTER_SECRET）. 中継の役目のノードだけが、中継どうしでつなぐ
      cluster <- ClusterConfig.fromEnv().map(_.filter(_ => roles.contains(Role.Relay)))
      relayRate <- int("RELAY_RATE_KB").getOrElse(2048) match {
        case n if n >= 64 && n <= 1024 * 1024 => Right(n.toLong * 1024)
        case _ => Left("RELAY_RATE_KB は 64〜1048576（KB/秒）にしてください")
      }
      // 持ち主が最後にログインしてから、端末のトークン・API トークンを使える日数（0 なら無期限）.
      // IdP で外した人はログインできないので、遅くともこの日数で端末が VPN から外れる
      // メンバーの追加を利用者ごとに数える 1 分あたりの回数（1 回ごとに sruru へ問い合わせるため. 0 なら数えない）
      memberAdd <- int("RATE_LIMIT_MEMBER_ADD").getOrElse(10) match {
        case n if n >= 0 && n <= 10000 => Right(n)
        case _ => Left("RATE_LIMIT_MEMBER_ADD は 0〜10000（1 分あたりの回数. 0 なら数えない）にしてください")
      }
      reauthDays <- int("DEVICE_REAUTH_DAYS").getOrElse(30) match {
        case n if n >= 0 && n <= 3650 => Right(n)
        case _ => Left("DEVICE_REAUTH_DAYS は 0〜3650（日. 0 なら無期限）にしてください")
      }
    } yield AppConfig(
      port = int("HTTP_PORT").getOrElse(8080),
      db = DbConfig(dbUrl, dbUser, dbPass, int("DATABASE_POOL_SIZE").getOrElse(16)),
      oidc = oidc,
      api = ApiConfig(
        cookieSecure = pub.startsWith("https://"),
        publicUrl = pub,
        sessionTtl = int("SESSION_DAYS").getOrElse(14).days,
        devLogin = devLogin,
        rateLimit = rate,
        serverName = opt("SERVER_NAME").getOrElse(hostOf(pub).getOrElse("stiti")).take(60),
        // 端末に配る中継と STUN（既定は PUBLIC_URL のホスト）
        relayUrl = opt("RELAY_URL").orElse(Option.when(roles.contains(Role.Relay))(WsUrl.of(pub, "/relay"))),
        // STUN の役目がないノードは、STUN_PUBLIC で指定しない限り配らない（中継の URL と同じ扱い）
        stun = Some(list("STUN_PUBLIC")).filter(_.nonEmpty).getOrElse(
          if roles.contains(Role.Stun) then hostOf(pub).map(h => s"$h:${stunPort.value}").toList else Nil
        ),
        // サーバー全体の管理者（IdP の sub. 開発用のログインは dev:名前）. 利用者を無効にできる
        admins = list("ADMIN_SUBS").toSet,
        memberAddPerMinute = memberAdd
      ),
      staticDir = opt("STATIC_DIR"),
      bindHost = bind,
      roles = roles,
      stunPort = stunPort,
      stunBind = stunBind,
      relayRate = relayRate,
      reauthDays = reauthDays,
      cluster = cluster
    )).left.map(new IllegalArgumentException(_))
  )
}
