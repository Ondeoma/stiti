package stiti.web

import io.github.ondeoma.scalactive.components.ComponentManager.*
import stiti.shared.*

/** 画面全体の状態. */
object Store {

  val me: RV[Option[MeDto]] = RV(None)
  val config: RV[Option[ClientConfigDto]] = RV(None)
  val loading: RV[Boolean] = RV(false)

  def go(path: String): Unit = Router.go(path)
}

/** アイコン（sbirds-lib の parts/Avatar.st）に出す人. */
extension (u: UserBrief) {
  def person: Person = Person(u.id.toString, u.name, u.avatarUrl)
}

/** この端末だけの表示の設定（localStorage. 使えないときは既定値）. */
object Prefs extends sbirds.web.LocalPrefs("stiti")

/** 画面の色（自動 = OS の設定、ライト、ダーク）. */
object Theme extends sbirds.web.ThemeSwitch(Prefs, sbirds.web.ThemeSwitch.Plain)
