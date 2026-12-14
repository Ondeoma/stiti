<script lang="scala">
import stiti.web.*
import stiti.shared.*
import org.scalajs.dom

import java.util.UUID

// 自分の端末: 名前・状態・入っているネットワークと仮想 IP. ネットワークに入れる・外す、名前の変更、削除
case class State(list: RV[List[DeviceDto]] = RV(Nil),
                 nets: RV[List[NetworkDto]] = RV(Nil),
                 loaded: RV[Boolean] = RV(false),
                 joinTo: RV[Map[UUID, String]] = RV(Map.empty))

def initState() = State()

def load(s: State): Unit = {
  Toasts.report(Api.devices()) { l => s.list := l; s.loaded := true }
  Toasts.report(Api.networks())(s.nets := _)
}

def mounted(s: State): Unit = {
  pageTitle("端末")
  load(s)
  useVisiblePolling(15000)(load(s))
}

/** その端末がまだ入っていない、自分がメンバーのネットワーク. */
def joinable(s: State, d: DeviceDto) = s.nets.mapC(_.filterNot(n => d.networks.exists(_.id == n.id)))
def chosen(s: State, d: DeviceDto) = s.joinTo.mapC(_.getOrElse(d.id, ""))

def join(s: State, d: DeviceDto): Unit = s.joinTo.v.get(d.id).filter(_.nonEmpty).foreach { net =>
  Toasts.report(Api.joinNetwork(UUID.fromString(net), d.id)) { _ =>
    s.joinTo := s.joinTo.v - d.id
    Toasts.show(s"「${d.name}」をネットワークに入れました")
    load(s)
  }
}

def leave(s: State, d: DeviceDto, n: DeviceNetDto): Unit =
  Dialog.confirm(s"「${d.name}」を「${n.name}」から外しますか？仮想 IP（${n.address}）は空きます。", "外す") {
    Toasts.report(Api.leaveNetwork(n.id, d.id))(_ => load(s))
  }

def copyIp(d: DeviceDto, n: DeviceNetDto): Unit =
  Dom.copy(n.address, s"${d.name} の仮想 IP（${n.name}: ${n.address}）をコピーしました")

def rename(s: State, d: DeviceDto): Unit =
  Dialog.prompt("端末の名前（1〜63 文字）", d.name, "変える") { v =>
    Toasts.report(Api.renameDevice(d.id, v.trim))(_ => load(s))
  }

def remove(s: State, d: DeviceDto): Unit = {
  val now = if (d.online) "この端末は今つながっています。" else ""
  Dialog.confirm(s"「${d.name}」を削除しますか？${now}端末のトークンが無効になり、すべてのネットワークから外れます（仮想 IP も空きます）。もう一度使うには、端末でログインし直してください。", "削除する") {
    Toasts.report(Api.deleteDevice(d.id)) { _ => Toasts.show("削除しました"); load(s) }
  }
}

def origin = dom.window.location.origin
def empty(s: State) = computed(s.loaded.v && s.list.v.isEmpty)
</script>

<template>
  <div class="page">
    <div class="row head"><h1 class="grow">端末</h1><RouterLink to="/device" class="btn">コードで端末を承認</RouterLink></div>
    <p class="muted small">端末のアプリ（stiti）でこのサーバーにログインすると、ここに出ます。秘密鍵は端末の中にだけあり、サーバーには公開鍵だけを送っています。</p>
    <section v-if="empty(s)" class="panel">
      <p>まだ端末がありません。端末のアプリで「サーバーを追加」を押し、このサーバーの URL を入れてください。</p>
      <p class="row url"><span class="mono">{{ origin }}</span><button type="button" class="small" @click='Dom.copy(origin, "サーバーの URL をコピーしました")'>URL をコピー</button></p>
    </section>
    <div v-for="d in s.list" class="panel device">
      <div class="row top">
        <b class="grow">{{ d.name }}</b>
        <span :class='if (d.online) "st st-up" else "st"' :title="Fmt.seenTitle(d.online, d.lastSeen)">{{ Fmt.seen(d.online, d.lastSeen) }}</span>
      </div>
      <div class="small muted">{{ Fmt.os(d.os) }} · 登録 {{ Fmt.dateTime(d.createdAt) }} · 公開鍵の指紋 <span class="mono" :title="d.deviceKey">{{ Fmt.fingerprint(d.deviceKey) }}</span></div>
      <div class="nets">
        <div v-for="n in d.networks" class="net">
          <RouterLink :to='s"/networks/${n.id}"' class="net-name">{{ n.name }}</RouterLink>
          <span class="mono">{{ n.address }}</span>
          <button type="button" class="small ghost" :aria-label='s"${n.name} での仮想 IP をコピー"' @click="copyIp(d, n)">コピー</button>
          <button type="button" class="small ghost danger" :aria-label='s"${n.name} から外す"' title="このネットワークから外す" @click="leave(s, d, n)">外す</button>
        </div>
        <span v-if="d.networks.isEmpty" class="muted small">どのネットワークにも入っていません。下の欄から入れてください。</span>
      </div>
      <div class="row actions">
        <select v-if="joinable(s, d).mapC(_.nonEmpty)" :value="chosen(s, d)" aria-label="入れるネットワーク" @change="s.joinTo := s.joinTo.v + (d.id -> Dom.value(event))">
          <option value="">ネットワークに入れる…</option>
          <option v-for="n in joinable(s, d)" :value="n.id.toString">{{ n.name }}（{{ n.cidr }}）</option>
        </select>
        <button v-if="joinable(s, d).mapC(_.nonEmpty)" class="small" :disabled="chosen(s, d).mapC(_.isEmpty)" @click="join(s, d)">入れる</button>
        <span class="grow"></span>
        <button class="small" @click="rename(s, d)">名前を変える</button>
        <button class="small ghost danger" @click="remove(s, d)">削除</button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.head { align-items: center; }
.device { display: flex; flex-direction: column; gap: .5rem; }
.top { align-items: center; }
.mono { font-family: ui-monospace, monospace; }
.nets { display: flex; flex-direction: column; gap: .2rem; }
.net { display: flex; align-items: center; gap: .6rem; padding: .3rem .5rem; border: 1px solid var(--line); border-radius: 8px; flex-wrap: wrap; }
.net-name { font-weight: 600; min-width: 8rem; }
.actions { gap: .4rem; align-items: center; flex-wrap: wrap; }
.url { align-items: center; gap: .6rem; }
</style>
