package stiti.api

import cats.effect.*
import cats.syntax.all.*
import org.http4s.*
import sbirds.http.BodyLimit
import stiti.core.ErrorCode
import stiti.db.*

/** アプリの REST API をまとめる（ログイン・ネットワーク・端末）. WebSocket（コントロール・中継）は Main で足す. */
object ApiRoutes {
  def apply(oidc: Option[sbirds.auth.OidcClient],
            users: UserStore,
            sess: SessionAuth,
            cfg: ApiConfig,
            extra: HttpRoutes[IO],
            avatarSync: sbirds.http.AvatarSync = sbirds.http.AvatarSync.none): HttpRoutes[IO] = {
    val rest = new AuthRoutes(oidc, users, sess, cfg, avatarSync).routes <+> extra
    // 本文は MaxBody まで（大きな本文でメモリを使い切らせない. アイコンの 1MB より大きくしておく）. 超えていれば 413
    val all = BodyLimit(MaxBody, ErrorCode.RequestTooLarge)(rest)
    // IP ごとの回数の制限（数え方は全サービス共通. sbirds-lib の RateLimit.standard）.
    // ログインせずに呼べる端末の登録も数える（申し込みは auth の枠、承認を待つ確かめは 2 秒ごとなので public の枠）.
    // 確認用のコードで申し込みを見る・承認するのも auth の枠で数える（コードの総当たりを防ぐ）.
    // メンバーの追加も auth の枠で数える（1 回ごとに IdP に問い合わせるため. 利用者ごとの枠は NetworkRoutes で別に数える）
    sbirds.http.RateLimit.standard(all, cfg.rateLimit, ErrorCode.TooManyRequests)(b => {
      case sbirds.http.RateLimit.Path("api" :: "device" :: ("start" | "auth" | "approve") :: Nil) => b.auth
      case sbirds.http.RateLimit.Path("api" :: "device" :: "token" :: Nil) => b.public
      case req @ sbirds.http.RateLimit.Path("api" :: "networks" :: _ :: "members" :: Nil)
          if req.method == Method.POST =>
        b.auth
    })
  }

  val MaxBody: Long = 2L * 1024 * 1024
}
