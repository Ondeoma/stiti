package stiti.api

import cats.effect.*
import org.http4s.*
import sbirds.auth.Crypto
import sbirds.http.HttpParts
import stiti.auth.DeviceTokens
import stiti.db.*

/** 端末の認証（`Authorization: Bearer stitid_...`. DB にはハッシュだけ）. */
final class DeviceAuth(devices: DeviceStore) {
  def fromRequest(req: Request[IO]): IO[Option[DeviceRow]] =
    HttpParts.bearer(req).map(_.trim).filter(DeviceTokens.looksLike) match {
      case Some(t) => devices.byToken(Crypto.sha256(t))
      case None => IO.pure(None)
    }
}
