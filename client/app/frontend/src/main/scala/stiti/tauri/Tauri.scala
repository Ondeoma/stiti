package stiti.tauri

import scala.concurrent.{ExecutionContext, Future}
import scala.scalajs.js

/** Tauri の JS API（`window.__TAURI__`）の Scala.js ファサード. */
object Tauri {
  given ExecutionContext = scala.scalajs.concurrent.JSExecutionContext.queue

  private def tauri: js.Dynamic = js.Dynamic.global.__TAURI__

  /** Tauri の中で動いているか（ブラウザで画面だけ開いたときは false） */
  def available: Boolean = js.typeOf(js.Dynamic.global.__TAURI__) != "undefined"

  /** Rust のコマンドを呼ぶ */
  def invoke[A](cmd: String, args: js.Object = js.Dynamic.literal()): Future[A] =
    if (!available) Future.failed(new IllegalStateException(s"Tauri の外では $cmd を呼べません"))
    else tauri.core.invoke(cmd, args).asInstanceOf[js.Promise[A]].toFuture

  /** Rust から送られるイベントを受け取る */
  def listen[A](event: String)(f: A => Unit): Unit =
    if (available) tauri.event.listen(event, (e: js.Dynamic) => f(e.payload.asInstanceOf[A]))

  /** エラーの文字列（Rust のコマンドは文字列でエラーを返す） */
  def errorMessage(e: Throwable): String = e match {
    case js.JavaScriptException(v) => v.toString
    case other                     => other.getMessage
  }
}
