<script lang="scala">
import org.scalajs.dom
import stiti.store.*

// stiti の画面: サーバーの追加・一覧、ネットワークの切り替え、相手の一覧、詳細設定
case class State(
    url: RV[String] = RV(""),
    /** サーバーがあるときの「＋ サーバーを追加」の欄を開いているか */
    addOpen: RV[Boolean] = RV(false),
    settingsOpen: RV[Boolean] = RV(false),
    days: RV[String] = RV(""),
    cidrs: RV[String] = RV("")
)

def initState() = State()

def mounted(s: State): Unit = Store.init()

def addServer(s: State): Unit = {
  val u = s.url.v.trim
  if (u.nonEmpty) {
    Store.login(u)
    s.url := ""
    s.addOpen := false
  }
}

def openSettings(s: State): Unit = {
  s.days := Store.autoRotate.v
  s.cidrs := Store.allowedCidrs.v.mkString(", ")
  s.settingsOpen := !s.settingsOpen.v
}

/** 行を開かずにコピーする */
def copyOnly(e: dom.Event, text: String): Unit = {
  e.stopPropagation()
  Store.copy(text)
}

def openAdmin(e: dom.Event, server: String, id: String): Unit = {
  e.preventDefault()
  Store.openAdmin(server, id)
}

def checked(e: dom.Event): Boolean = e.target match {
  case i: dom.HTMLInputElement => i.checked
  case _                       => false
}
</script>

<template>
  <div class="shell">
    <header class="topbar">
      <span class="brand"><img src="/logo.svg" alt="" height="28" class="brand-logo">stiti</span>
      <span class="muted small">{{ Store.version }}</span>
      <span class="grow"></span>
      <button class="small" @click="openSettings(s)">詳細設定</button>
      <button class="switch" role="switch" :aria-checked='Store.up.mapC(_.toString)' :class='Store.up.mapC(u => if (u) "on" else "off")' title="この端末で stiti 全体を使う・使わない" @click="Store.setUp(!Store.up.v)">
        <span class="knob"></span>
        <span>{{ Store.up.mapC(u => if (u) "有効" else "無効") }}</span>
      </button>
    </header>

    <div v-if="Store.daemonError.mapC(_.nonEmpty)" class="banner warn">
      <div><b>デーモン（stitid）につながりません。</b>{{ Store.daemonError.mapC(e => Store.startHelp(Store.os.v, e)._1) }}</div>
      <div class="row">
        <code class="grow mono cmd">{{ Store.daemonError.mapC(e => Store.startHelp(Store.os.v, e)._2) }}</code>
        <button class="small" @click="Store.copy(Store.startHelp(Store.os.v, Store.daemonError.v)._2)">コピー</button>
      </div>
      <details class="small muted"><summary>くわしいエラー</summary><div class="mono">{{ Store.daemonError }}</div></details>
    </div>

    <div v-if="Store.notice.mapC(_.nonEmpty)" class="banner warn">{{ Store.notice }}</div>

    <section v-if="s.settingsOpen" class="card">
      <h3>詳細設定</h3>
      <label class="small">端末の鍵を自動で取り替える間隔（日. 空なら取り替えない）</label>
      <input type="text" class="mono narrow" placeholder="例 90" v-model="s.days">
      <label class="small">受け入れる仮想のネットワークの範囲（100.64.0.0/10 のほかに足すもの. カンマ区切り）</label>
      <input type="text" class="mono" placeholder="例 10.8.0.0/16" v-model="s.cidrs">
      <div class="row">
        <button class="primary" @click="Store.saveSettings(s.days.v, s.cidrs.v)">保存</button>
        <button @click="s.settingsOpen := false">閉じる</button>
      </div>
    </section>

    <section v-if="Store.servers.mapC(_.isEmpty)" class="card">
      <h3>サーバーを追加</h3>
      <div class="muted">管理者から聞いたサーバーの URL を入れて「ログイン」を押してください。ブラウザで承認すると、ここにネットワークが出ます。</div>
      <div class="row">
        <input type="text" class="grow mono" placeholder="vpn.example.com" aria-label="サーバーの URL" v-model="s.url" @keydown.enter="addServer(s)">
        <button class="primary" @click="addServer(s)">ログイン</button>
      </div>
    </section>
    <template v-else>
      <div v-if="s.addOpen" class="card">
        <div class="row">
          <input type="text" class="grow mono" placeholder="vpn.example.com" aria-label="サーバーの URL" v-model="s.url" @keydown.enter="addServer(s)">
          <button class="primary" @click="addServer(s)">ログイン</button>
          <button @click="s.addOpen := false">やめる</button>
        </div>
        <div class="muted small">ブラウザが開くので、ログインして端末を承認してください。</div>
      </div>
      <div v-else class="row">
        <button class="small" @click="s.addOpen := true">＋ サーバーを追加</button>
      </div>
    </template>

    <section class="card" v-for="sv in Store.servers">
      <div class="row">
        <h3 class="grow">{{ sv.title }}</h3>
        <span class="badge" :class="sv.state">{{ Store.stateLabel(sv.state) }}</span>
        <div class="menu-wrap">
          <button class="small" aria-haspopup="true" title="このサーバーの操作" @click="Store.toggleMenu(sv.url)">…</button>
          <div v-if="Store.menus.mapC(_.contains(sv.url))" class="menu" role="menu">
            <button v-if="sv.deviceKey.nonEmpty" role="menuitem" @click="Store.rotateKey(sv)">端末の鍵を取り替える</button>
            <button role="menuitem" class="danger" @click="Store.logout(sv)">このサーバーから外す（端末を削除）</button>
          </div>
        </div>
      </div>
      <div class="muted small mono">{{ sv.url }}</div>
      <div v-if="sv.deviceName.nonEmpty" class="small">この端末: {{ sv.deviceName }}（{{ sv.user }}）</div>
      <div v-if="sv.deviceKey.nonEmpty" class="small muted" :title="sv.deviceKey">鍵の指紋: <span class="mono">{{ sv.fingerprint }}</span></div>

      <div v-if="sv.userCode.nonEmpty" class="pending">
        <div>ブラウザで承認してください。確認用のコード:</div>
        <div class="row">
          <span class="code mono">{{ sv.userCode }}</span>
          <button class="small" @click="Store.copy(sv.userCode)">コピー</button>
          <button v-if="sv.verifyWarning.isEmpty" class="small primary" @click="Store.openUrl(sv.verifyUrl)">承認の画面を開く</button>
        </div>
        <div v-if="sv.verifyWarning.nonEmpty" class="small warn-text">
          <div>{{ sv.verifyWarning }}</div>
          <div class="row"><span class="mono grow">{{ sv.verifyUrl }}</span><button class="small" @click="Store.copy(sv.verifyUrl)">URL をコピー</button></div>
          <div class="muted">ほかの PC やスマートフォンでも承認できます。</div>
        </div>
      </div>
      <div v-if="sv.loginError.nonEmpty" class="small warn-text">ログインできませんでした: {{ sv.loginError }}</div>
      <div v-if="sv.insecure" class="small warn-text">平文の http を許しています（試験用）。トークンが盗まれるおそれがあります。</div>
      <div v-if="sv.message.nonEmpty" class="small warn-text">{{ sv.message }}</div>

      <div class="net" v-for="n in sv.networks">
        <div class="row wrap">
          <label class="grow" title="使わない: この端末だけで止めます（ネットワークのメンバーのままです）。">
            <input type="checkbox" :checked="n.enabled" @change="Store.setNetwork(sv.url, n.id, checked(event))">
            <b>{{ n.name }}</b>
            <span class="muted mono small">{{ n.cidr }}</span>
          </label>
          <button class="small mono" title="押すとコピー" @click="Store.copy(n.address)">自分 {{ n.address }}</button>
          <span class="badge" :class="Store.netBadge(n)._2">{{ Store.netBadge(n)._1 }}</span>
        </div>
        <div v-if="!n.enabled" class="small muted">この端末だけで止めます（ネットワークのメンバーのままです）。</div>
        <div v-if="n.enabled && !n.active" class="small warn-text">
          <div>{{ n.reason }}</div>
          <div>{{ Store.nextStep(n) }} <a href="#" @click="openAdmin(event, sv.url, n.id)">管理画面で開く</a></div>
        </div>
        <div v-if="n.peers.nonEmpty" class="table-wrap">
          <table class="peers">
            <tr><th>名前</th><th>持ち主</th><th>仮想 IP</th><th>状態</th><th>経路</th></tr>
            <template v-for="p in n.peers">
              <tr class="clickable" @click="Store.toggleExpanded(p.key)">
                <td>{{ p.name }} <span class="muted small">{{ Store.osLabel(p.os) }}</span></td>
                <td>{{ p.user }}</td>
                <td><button class="link mono" title="押すとコピー" @click="copyOnly(event, p.address)">{{ p.address }}</button></td>
                <td :class='if (p.online) "ok-text" else "muted"'>{{ if (p.online) "● オンライン" else "○ オフライン" }}</td>
                <td class="small" :class="Store.peerState(p)._2" :title='if (p.route == "relay") Store.relayHelp else ""'>{{ Store.peerState(p)._1 }}</td>
              </tr>
              <tr v-if="Store.expanded.mapC(_.contains(p.key))" class="detail">
                <td colspan="5" class="small muted">
                  <span v-if='p.route == "relay"'>{{ Store.relayHelp }} </span>
                  <span v-if="p.endpoint.nonEmpty">直接の宛先 {{ p.endpoint }}。</span>
                  送った量 {{ Store.bytes(p.txBytes) }}・受け取った量 {{ Store.bytes(p.rxBytes) }}。
                </td>
              </tr>
            </template>
          </table>
        </div>
        <div v-else class="muted small">ほかの端末はありません。</div>
      </div>
    </section>

    <div v-for="c in Store.confirm" class="modal-bg" @click="Store.answer(false)">
      <div class="modal" role="dialog" aria-modal="true" @click="event.stopPropagation()">
        <h3>{{ c.title }}</h3>
        <p>{{ c.body }}</p>
        <div class="row end">
          <button @click="Store.answer(false)">やめる</button>
          <button :class='if (c.danger) "danger" else "primary"' @click="Store.answer(true)">{{ c.ok }}</button>
        </div>
      </div>
    </div>

    <div class="toasts" aria-live="polite">
      <div class="toast" :class='if (t.error) "error" else ""' v-for="t in Store.toasts">
        <span class="grow">{{ t.msg }}</span>
        <button class="close" aria-label="閉じる" @click="Store.closeToast(t.id)">×</button>
      </div>
    </div>
  </div>
</template>
