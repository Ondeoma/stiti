package stiti

import io.github.ondeoma.scalactive.components.ComponentManager.*
import org.scalajs.dom.document.body

object Main {
  @main
  def start(): Unit = {
    App()(using body, AddMethod.appendS(IdSelector("app"))).init()
  }
}
