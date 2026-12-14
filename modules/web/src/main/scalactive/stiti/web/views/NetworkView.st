<script lang="scala">
import stiti.web.*
import stiti.web.parts.*
import stiti.shared.*

import java.util.UUID
import scala.scalajs.concurrent.JSExecutionContext.Implicits.queue
import scala.util.{Failure, Success}

// ネットワークの詳細: 端末（仮想 IP）とメンバー. 管理者は名前・CIDR・メンバー・仮想 IP を変えられる
case class Props(networkId: UUID)

case class State(detail: RV[Option[NetworkDetailDto]] = RV(None),
                 notFound: RV[Boolean] = RV(false),
                 mine: RV[List[DeviceDto]] = RV(Nil),
                 name: RV[String] = RV(""),
                 cidr: RV[String] = RV(""),
                 member: RV[String] = RV(""),
                 memberRole: RV[String] = RV(NetRole.Member),
                 addDevice: RV[String] = RV(""))

def initState() = State()

def load(s: State, props: Props): Unit = {
  Api.network(props.networkId).onComplete {
    case Success(d) =>
      val first = s.detail.v.isEmpty
      s.detail := Some(d)
      s.notFound := false
      if (first) { s.name := d.network.name; s.cidr := d.network.cidr; pageTitle(d.network.name) }
    case Failure(_) if s.detail.v.isEmpty => s.notFound := true
    case Failure(x) => Toasts.error(x)
  }
  Toasts.report(Api.devices())(s.mine := _)
}

def mounted(s: State, props: Props): Unit = {
  pageTitle("ネットワーク")
  load(s, props)
  useVisiblePolling(10000)(load(s, props))
}

def owner(s: State) = s.detail.mapC(_.exists(_.network.role == NetRole.Owner))
def net(s: State) = s.detail.mapC(_.map(_.network).toList)
def myId = Store.me.mapC(_.map(_.id))
def loading(s: State) = computed(s.detail.v.isEmpty && !s.notFound.v)

/** 端末は、自分の端末・オンラインのものを上に、その中は仮想 IP の順. */
def devices(s: State) = computed {
  val me = myId.v
  s.detail.v.map(_.devices).getOrElse(Nil).sortBy(d => (!me.contains(d.owner.id), !d.online))
}
def members(s: State) = s.detail.mapC(_.map(_.members).getOrElse(Nil))
def deviceCount(s: State) = s.detail.mapC(_.map(_.devices.size).getOrElse(0))
def range(s: State) = s.detail.mapC(_.map(d => Fmt.assignable(d.network.cidr)).getOrElse(""))

/** 自分の端末のうち、まだ入っていないもの. */
def joinable(s: State) = computed(s.mine.v.filterNot(d => d.networks.exists(n => s.detail.v.exists(_.network.id == n.id))))
def canRemove(s: State, d: NetDeviceDto) = computed(owner(s).v || myId.v.contains(d.owner.id))
def isMine(d: NetDeviceDto) = myId.mapC(_.contains(d.owner.id))

def copyIp(d: NetDeviceDto): Unit = Dom.copy(d.address, s"${d.name} の仮想 IP（${d.address}）をコピーしました")

def save(s: State, props: Props): Unit =
  Toasts.report(Api.updateNetwork(props.networkId, NetworkReq(s.name.v.trim, Some(s.cidr.v.trim)))) { _ =>
    Toasts.show("保存しました"); s.detail := None; load(s, props)
  }

/** 削除は元に戻せないので、メンバーと端末の数を見せ、名前を打ってもらってから消す. */
def remove(s: State, props: Props): Unit = s.detail.v.foreach { d =>
  val n = d.network.name
  Dialog.prompt(s"ネットワーク「$n」を削除します。メンバー ${d.members.size} 人・端末 ${d.devices.size} 台がこのネットワークから外れ、元に戻せません。消すときは、ネットワークの名前を入れてください。", "", "削除する", danger = true, placeholder = n) { v =>
    if (v.trim != n) Toasts.show("名前が違うので、削除しませんでした", error = true)
    else Toasts.report(Api.deleteNetwork(props.networkId)) { _ => Toasts.show("削除しました"); Store.go("/") }
  }
}

/**
 * だれがいるかを探る手段にならないよう、サーバーは加えられなかったときも成功を返す.
 * 加えたかどうかは、読み直したメンバーの一覧にその人がいるかで見分ける（一覧に出るのは、実際に加えられた人だけ）.
 */
def addMember(s: State, props: Props): Unit = {
  val who = s.member.v.trim
  def find(ms: List[MemberDto]) = ms.find(m => m.user.email.exists(_.equalsIgnoreCase(who)) || m.user.id.toString == who)
  val already = find(members(s).v)
  Toasts.report(Api.addMember(props.networkId, MemberReq(who, s.memberRole.v)).flatMap(_ => Api.network(props.networkId))) { d =>
    s.detail := Some(d)
    s.member := ""
    (already, find(d.members)) match {
      case (Some(m), _) => Toasts.show(s"${m.user.name} さんはすでにメンバーなので、役割を「${NetRole.label(s.memberRole.v)}」にしました")
      case (None, Some(m)) => Toasts.show(s"${m.user.name} さんをメンバーに加えました")
      case (None, None) =>
        Toasts.show("メンバーに加えられませんでした。メールアドレスが合っているか、sruru でこの人が stiti を使えるようになっているかを確かめてください。", error = true)
    }
  }
}

/** 自分を管理者から外すと、この画面の設定を変えられなくなるので確かめる. */
def setRole(s: State, props: Props, m: MemberDto, role: String): Unit = {
  def go(): Unit = Toasts.report(Api.setRole(props.networkId, m.user.id, role)) { _ =>
    Toasts.show(s"${m.user.name} さんの役割を「${NetRole.label(role)}」にしました"); load(s, props)
  }
  if (myId.v.contains(m.user.id) && role != NetRole.Owner)
    Dialog.confirm("自分を管理者から外しますか？このネットワークの設定・メンバー・仮想 IP を変えられなくなります。", "外す", onCancel = () => load(s, props))(go())
  else go()
}

def removeMember(s: State, props: Props, m: MemberDto): Unit = {
  val self = myId.v.contains(m.user.id)
  val msg = if (self) "このネットワークから抜けますか？あなたの端末もネットワークから外れます。" else s"${m.user.name} さんをメンバーから外しますか？その人の端末もネットワークから外れます。"
  Dialog.confirm(msg, if (self) "抜ける" else "外す") {
    Toasts.report(Api.removeMember(props.networkId, m.user.id)) { _ => if (self) Store.go("/") else load(s, props) }
  }
}

def join(s: State, props: Props): Unit =
  if (s.addDevice.v.nonEmpty) Toasts.report(Api.joinNetwork(props.networkId, UUID.fromString(s.addDevice.v))) { _ =>
    s.addDevice := ""; Toasts.show("端末を入れました"); load(s, props)
  }

def leave(s: State, props: Props, d: NetDeviceDto): Unit =
  Dialog.confirm(s"「${d.name}」をこのネットワークから外しますか？仮想 IP（${d.address}）は空きます。", "外す") {
    Toasts.report(Api.leaveNetwork(props.networkId, d.id))(_ => load(s, props))
  }

def changeAddress(s: State, props: Props, d: NetDeviceDto): Unit =
  Dialog.prompt(s"「${d.name}」の仮想 IP（${range(s).v} のうち、空いているもの）。ほかの端末の設定（hosts など）に書いた IP は変わらないので、合わせて直してください。", d.address, "変える") { v =>
    Toasts.report(Api.setAddress(props.networkId, d.id, v.trim)) { _ => Toasts.show("仮想 IP を変えました"); load(s, props) }
  }
</script>

<template>
  <div class="page">
    <p><RouterLink to="/">← ネットワーク</RouterLink></p>
    <p v-if="loading(s)" class="muted">読み込んでいます…</p>
    <section v-if="s.notFound" class="panel">
      <p>このネットワークは見つからないか、あなたはメンバーではありません。</p>
      <p><RouterLink to="/">ネットワークの一覧へ</RouterLink></p>
    </section>
    <div v-for="n in net(s)">
      <div class="row head"><h1 class="grow">{{ n.name }}</h1><span class="mono muted" title="このネットワークのアドレスの範囲">{{ n.cidr }}</span></div>
      <section class="panel">
        <h2>端末</h2>
        <p v-if="deviceCount(s).mapC(_ == 0)" class="muted">まだ端末がありません。下の欄から自分の端末を入れるか、端末のアプリでこのサーバーにログインし、承認の画面でこのネットワークを選んでください。</p>
        <div class="devs" v-if="deviceCount(s).mapC(_ > 0)">
          <div class="dev dev-head" aria-hidden="true"><span>仮想 IP</span><span>名前</span><span>持ち主</span><span>OS</span><span>状態</span><span></span></div>
          <div v-for="d in devices(s)" class="dev">
            <span class="ip"><span class="mono">{{ d.address }}</span><button type="button" class="small ghost copy" :aria-label='s"${d.name} の仮想 IP をコピー"' title="仮想 IP をコピー" @click="copyIp(d)">コピー</button></span>
            <span class="name"><b>{{ d.name }}</b><span v-if="isMine(d)" class="mine">自分</span></span>
            <span class="who">{{ d.owner.name }}</span>
            <span class="os">{{ Fmt.os(d.os) }}</span>
            <span class="state"><span :class='if (d.online) "st st-up" else "st"' :title="Fmt.seenTitle(d.online, d.lastSeen)">{{ Fmt.seen(d.online, d.lastSeen) }}</span></span>
            <span class="ops">
              <button v-if="owner(s)" class="small" @click="changeAddress(s, props, d)">IP を変える</button>
              <button v-if="canRemove(s, d)" class="small ghost danger" @click="leave(s, props, d)">外す</button>
            </span>
          </div>
        </div>
        <div class="row add" v-if="joinable(s).mapC(_.nonEmpty)">
          <select v-model="s.addDevice" aria-label="このネットワークに入れる自分の端末">
            <option value="">自分の端末を入れる…</option>
            <option v-for="d in joinable(s)" :value="d.id.toString">{{ d.name }}（{{ Fmt.os(d.os) }}）</option>
          </select>
          <button class="small" @click="join(s, props)">入れる</button>
        </div>
      </section>
      <section class="panel">
        <h2>メンバー</h2>
        <div v-for="m in members(s)" class="row member">
          <Avatar :user="Some(m.user.person)" :size="28" />
          <span class="grow">{{ m.user.name }} <span class="muted small">{{ m.user.email.getOrElse("") }}</span></span>
          <select v-if="owner(s)" :value="m.role" :aria-label='s"${m.user.name} さんの役割"' @change="setRole(s, props, m, Dom.value(event))">
            <option v-for="r in NetRole.all" :value="r">{{ NetRole.label(r) }}</option>
          </select>
          <span v-if="!owner(s).v" class="muted small">{{ NetRole.label(m.role) }}</span>
          <button v-if='owner(s).v || myId.v.contains(m.user.id)' class="small ghost danger" @click="removeMember(s, props, m)">{{ if (myId.v.contains(m.user.id)) "抜ける" else "外す" }}</button>
        </div>
        <form v-if="owner(s)" class="row add" @submit.prevent="addMember(s, props)">
          <input type="email" v-model="s.member" placeholder="加える人のメールアドレス" aria-label="加える人のメールアドレス" class="grow" required>
          <select v-model="s.memberRole" aria-label="加える人の役割"><option v-for="r in NetRole.all" :value="r">{{ NetRole.label(r) }}</option></select>
          <button type="submit" class="small">加える</button>
        </form>
        <p v-if="owner(s)" class="muted small">sruru で stiti を使える人を、メールアドレスで加えられます（まだログインしたことのない人も加えられます。加えた人には画面で知らせます）。メンバーは自分の端末をネットワークに入れられます。管理者はメンバー・端末・仮想 IP・設定を変えられます。</p>
      </section>
      <section v-if="owner(s)" class="panel">
        <h2>設定</h2>
        <form @submit.prevent="save(s, props)">
          <label class="field"><span>名前</span><input type="text" v-model="s.name" maxlength="100" required></label>
          <label class="field"><span>CIDR</span><input type="text" v-model="s.cidr" :disabled="deviceCount(s).mapC(_ > 0)"></label>
          <p v-if="deviceCount(s).mapC(_ > 0)" class="muted small">端末が {{ deviceCount(s) }} 台いるため、CIDR は変えられません。端末に割り当てられる範囲は {{ range(s) }} です。</p>
          <div class="row"><button type="submit" class="primary">保存</button><span class="grow"></span><button type="button" class="ghost danger" @click="remove(s, props)">ネットワークを削除…</button></div>
        </form>
      </section>
    </div>
  </div>
</template>

<style scoped>
.head { align-items: center; }
.mono { font-family: ui-monospace, monospace; }
.devs { display: flex; flex-direction: column; }
.dev { display: grid; grid-template-columns: 11rem minmax(0, 1.4fr) minmax(0, 1fr) 6rem 12rem auto; gap: .8rem; align-items: center;
  padding: .55rem .4rem; border-bottom: 1px solid var(--line); }
.dev-head { color: var(--muted); font-size: .8rem; font-weight: 600; padding-top: 0; }
.ip { display: inline-flex; align-items: center; gap: .3rem; }
.copy { padding: .1rem .45rem; font-size: .75rem; }
.name { display: inline-flex; align-items: center; gap: .4rem; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.mine { font-size: .7rem; padding: 0 .45rem; border-radius: 999px; border: 1px solid var(--accent); color: var(--accent); }
.ops { display: inline-flex; gap: .3rem; justify-content: flex-end; }
.member { align-items: center; gap: .5rem; padding: .3rem 0; border-bottom: 1px solid var(--line); }
.add { align-items: center; gap: .5rem; margin-top: .8rem; flex-wrap: wrap; }
@media (max-width: 720px) {
  .dev-head { display: none; }
  .dev { grid-template-columns: 1fr auto; grid-template-areas: "name state" "ip ip" "who os" "ops ops"; gap: .3rem .6rem; padding: .7rem .2rem; }
  .name { grid-area: name; } .state { grid-area: state; } .ip { grid-area: ip; } .who { grid-area: who; color: var(--muted); font-size: .85rem; }
  .os { grid-area: os; color: var(--muted); font-size: .85rem; text-align: right; } .ops { grid-area: ops; justify-content: flex-start; }
}
</style>
