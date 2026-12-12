<script lang="scala">
import stiti.web.*
import stiti.shared.*

// サーバー全体の管理: 利用者を無効にする・戻す（ADMIN_SUBS の人だけ）.
// 利用をやめた人（IdP で外した人など）を無効にすると、ログイン・API トークン・端末がすぐに使えなくなる
case class State(list: RV[List[AdminUserDto]] = RV(Nil), denied: RV[Boolean] = RV(false), q: RV[String] = RV(""))

def initState() = State()

def load(s: State): Unit =
  Api.adminUsers().onComplete {
    case scala.util.Success(l) => s.list := l
    case scala.util.Failure(_) => s.denied := true
  }(scala.scalajs.concurrent.JSExecutionContext.Implicits.queue)

def mounted(s: State): Unit = {
  pageTitle("利用者の管理")
  load(s)
}

def shown(s: State) = computed {
  val q = s.q.v.trim.toLowerCase
  s.list.v.filter(u => q.isEmpty || u.name.toLowerCase.contains(q) || u.email.exists(_.toLowerCase.contains(q)))
}

def disable(s: State, u: AdminUserDto): Unit =
  Dialog.confirm(s"「${u.name}」を無効にしますか？ログイン・API トークンが使えなくなり、端末（${u.devices} 台）は VPN から切られます。端末とメンバーの登録は残るので、戻すとまた使えます。", "無効にする") {
    Toasts.report(Api.setUserDisabled(u.id, disabled = true)) { _ => Toasts.show("無効にしました"); load(s) }
  }

def enable(s: State, u: AdminUserDto): Unit =
  Dialog.confirm(s"「${u.name}」を有効に戻しますか？", "戻す", danger = false) {
    Toasts.report(Api.setUserDisabled(u.id, disabled = false)) { _ => Toasts.show("有効に戻しました"); load(s) }
  }

def lastLogin(u: AdminUserDto): String = u.lastLoginAt.map(Fmt.dateTime).getOrElse("未ログイン")
</script>

<template>
  <div class="page">
    <h1>利用者の管理</h1>
    <p v-if="s.denied" class="error">サーバーの管理者だけが開けます。</p>
    <section v-if="!s.denied.v" class="panel">
      <p class="small muted">利用をやめた人は、ここで無効にしてください。IdP（sruru）で外した人は自動で止まり（「IdP で停止中」）、IdP で戻すと自動で戻ります。</p>
      <input type="search" v-model="s.q" placeholder="名前・メールアドレスで絞る" aria-label="名前・メールアドレスで絞る">
      <table class="users">
        <thead><tr><th>名前</th><th>メールアドレス</th><th>最後のログイン</th><th>端末</th><th></th></tr></thead>
        <tbody>
          <tr v-for="u in shown(s)" :class='if (u.disabled || u.idpRevoked) "off" else ""'>
            <td>{{ u.name }}<span v-if="u.idpRevoked" class="small muted">（IdP で停止中）</span></td>
            <td class="small">{{ u.email.getOrElse("—") }}</td>
            <td class="small">{{ lastLogin(u) }}</td>
            <td>{{ u.devices.toString }}</td>
            <td>
              <button v-if="!u.disabled" class="small ghost danger" @click="disable(s, u)">無効にする</button>
              <button v-if="u.disabled" class="small" @click="enable(s, u)">有効に戻す</button>
            </td>
          </tr>
        </tbody>
      </table>
    </section>
  </div>
</template>

<style scoped>
.users { width: 100%; border-collapse: collapse; margin-top: .6rem; }
.users th, .users td { text-align: left; padding: .35rem .4rem; border-bottom: 1px solid var(--line); }
.off td { color: var(--muted); }
</style>
