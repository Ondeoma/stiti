<script lang="scala">
import stiti.web.*
import stiti.web.parts.*
import stiti.shared.*

import scala.scalajs.concurrent.JSExecutionContext.Implicits.queue
import scala.util.{Failure, Success}

// ネットワーク（仮想の LAN）の一覧と作成. 自分がメンバーのものだけ見える
case class Edit(name: RV[String] = RV(""), cidr: RV[String] = RV(""), error: RV[String] = RV(""))

case class State(list: RV[List[NetworkDto]] = RV(Nil), edit: RV[Option[Edit]] = RV(None), loaded: RV[Boolean] = RV(false))

def initState() = State()

def load(s: State): Unit = Toasts.report(Api.networks()) { l => s.list := l; s.loaded := true }

def mounted(s: State): Unit = {
  pageTitle("ネットワーク")
  load(s)
  useVisiblePolling(15000)(load(s))
}

def create(s: State, e: Edit): Unit =
  Api.createNetwork(NetworkReq(e.name.v.trim, Option(e.cidr.v.trim).filter(_.nonEmpty))).onComplete {
    case Success(n) => s.edit := None; Store.go(s"/networks/${n.id}")
    case Failure(x) => e.error := x.getMessage
  }

def edits(s: State) = s.edit.mapC(_.toList)
def empty(s: State) = computed(s.loaded.v && s.list.v.isEmpty)
</script>

<template>
  <div class="page">
    <div class="row head"><h1 class="grow">ネットワーク</h1><button class="primary" @click="s.edit := Some(Edit())">＋ ネットワークを作る</button></div>
    <p class="muted small">ネットワークは仮想の LAN です。入っている端末どうしが、WireGuard のトンネルで直接（つながらなければ中継で）つながります。</p>
    <p v-if="empty(s)" class="panel muted">まだネットワークがありません。作るか、管理者にメンバーに加えてもらってください。</p>
    <div class="nets">
      <RouterLink v-for="n in s.list" :to='s"/networks/${n.id}"' class="net">
        <div class="net-main">
          <span class="net-name">{{ n.name }}</span>
          <span class="net-cidr mono">{{ n.cidr }}</span>
        </div>
        <span :class='if (n.role == NetRole.Owner) "role owner" else "role"'>{{ NetRole.label(n.role) }}</span>
        <div class="stat"><b>{{ n.members }}</b><span>メンバー</span></div>
        <div class="stat"><b>{{ n.devices }}</b><span>端末</span></div>
        <div class="stat"><b :class='if (n.myDevices > 0) "" else "zero"'>{{ n.myDevices }}</b><span>自分の端末</span></div>
        <div class="stat"><b :class='if (n.online > 0) "on" else ""'>{{ n.online }}</b><span>オンライン</span></div>
        <span class="chev" aria-hidden="true">›</span>
      </RouterLink>
    </div>
    <Modal v-for="e in edits(s)" :onClose="_ => s.edit := None">
      <h2>ネットワークを作る</h2>
      <form @submit.prevent="create(s, e)">
        <label class="field"><span>名前</span><input type="text" v-model="e.name" maxlength="100" placeholder="開発"></label>
        <label class="field"><span>CIDR（任意. 空なら 100.80.x.0/24 から空いているものを選びます）</span><input type="text" v-model="e.cidr" placeholder="100.80.1.0/24"></label>
        <p class="muted small">端末がいる間は CIDR を変えられません。ほかのネットワークと重ならないようにすると、同じ端末で同時に使えます。</p>
        <p v-if="e.error.mapC(_.nonEmpty)" class="error">{{ e.error }}</p>
        <div class="actions"><button type="button" @click="s.edit := None">やめる</button><button type="submit" class="primary">作る</button></div>
      </form>
    </Modal>
  </div>
</template>

<style scoped>
.head { align-items: center; }
.mono { font-family: ui-monospace, monospace; }
.nets { display: flex; flex-direction: column; gap: .6rem; }
.net { display: grid; grid-template-columns: minmax(0, 1fr) auto repeat(4, 6rem) 1.5rem; align-items: center; gap: 1.2rem;
  padding: 1rem 1.4rem; background: var(--surface); border: 1px solid var(--line); border-radius: 12px;
  color: var(--fg); text-decoration: none; transition: border-color .15s, background .15s; }
.net:hover { border-color: var(--accent); background: var(--hover); }
.net-main { display: flex; flex-direction: column; gap: .2rem; min-width: 0; }
.net-name { font-size: 1.15rem; font-weight: 700; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
.net-cidr { color: var(--muted); font-size: .9rem; }
.role { font-size: .8rem; padding: .15rem .6rem; border-radius: 999px; border: 1px solid var(--line); color: var(--muted); white-space: nowrap; }
.role.owner { border-color: var(--accent); color: var(--accent); }
.stat { display: flex; flex-direction: column; align-items: flex-end; line-height: 1.2; }
.stat b { font-size: 1.3rem; }
.stat b.on { color: var(--ok); }
.stat b.zero { color: var(--muted); }
.stat span { font-size: .75rem; color: var(--muted); }
.chev { font-size: 1.6rem; color: var(--muted); text-align: right; }
@media (max-width: 700px) {
  .net { grid-template-columns: repeat(4, auto); gap: .6rem 1rem; padding: .9rem 1rem; }
  .net-main { grid-column: 1 / -1; }
  .role { justify-self: start; }
  .chev { display: none; }
}
</style>
