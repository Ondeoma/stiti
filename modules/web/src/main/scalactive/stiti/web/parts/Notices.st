<script lang="scala">
import stiti.web.*
import stiti.shared.*

import scala.scalajs.concurrent.JSExecutionContext.Implicits.queue

// 自分あての知らせ（画面を開いたときに、どの画面の上にも出す. 知らせは DB にあるので、別のブラウザ・端末でも出る）:
//  - 自分の名前で端末が承認された. 自分で承認したものなら閉じ、心当たりがなければその場で外す
//  - ネットワークのメンバーに加えられた（本人の同意なしに加えられるため）. 心当たりがなければその場で抜ける
case class State(devices: RV[List[DeviceNoticeDto]] = RV(Nil), members: RV[List[MemberNoticeDto]] = RV(Nil))

def initState() = State()

def mounted(s: State): Unit = {
  Toasts.report(Api.deviceNotices())(s.devices := _)
  Toasts.report(Api.memberNotices())(s.members := _)
}

def any(s: State) = computed(s.devices.v.nonEmpty || s.members.v.nonEmpty)

private def drop(s: State, n: DeviceNoticeDto): Unit = s.devices := s.devices.v.filterNot(_.id == n.id)
private def dropMember(s: State, n: MemberNoticeDto): Unit = s.members := s.members.v.filterNot(_.id == n.id)

/** 自分で承認した端末: 既読にする. */
def dismiss(s: State, n: DeviceNoticeDto): Unit = Toasts.report(Api.readDeviceNotice(n.id))(_ => drop(s, n))

/** 心当たりがない端末: 外して（端末のトークンが無効になり、すべてのネットワークから外れる）既読にする. */
def remove(s: State, n: DeviceNoticeDto): Unit = n.deviceId.foreach { id =>
  Dialog.confirm(s"「${n.name}」を削除しますか？端末のトークンが無効になり、すべてのネットワークから外れます。だれかに承認させられた疑いがあるときは、ネットワークのほかの端末の様子も確かめてください。", "削除する") {
    Toasts.report(Api.deleteDevice(id).flatMap(_ => Api.readDeviceNotice(n.id))) { _ =>
      Toasts.show(s"「${n.name}」を削除しました")
      drop(s, n)
    }
  }
}

/** メンバーに加えられた知らせ: 既読にする. */
def dismissMember(s: State, n: MemberNoticeDto): Unit = Toasts.report(Api.readMemberNotice(n.id))(_ => dropMember(s, n))

/** ネットワークを開いて、既読にする. */
def open(s: State, n: MemberNoticeDto): Unit = n.networkId.foreach { net =>
  Toasts.report(Api.readMemberNotice(n.id)) { _ => dropMember(s, n); Store.go(s"/networks/$net") }
}

/** 加わりたくないネットワーク: 抜けて（自分の端末もそのネットワークから外れる）既読にする. */
def leave(s: State, n: MemberNoticeDto): Unit = (n.networkId, Store.me.v.map(_.id)) match {
  case (Some(net), Some(me)) =>
    Dialog.confirm(s"ネットワーク「${n.networkName}」から抜けますか？自分の端末もこのネットワークから外れます。", "抜ける") {
      Toasts.report(Api.removeMember(net, me).flatMap(_ => Api.readMemberNotice(n.id))) { _ =>
        Toasts.show(s"「${n.networkName}」から抜けました")
        dropMember(s, n)
        Store.go("/")
      }
    }
  case _ => ()
}
</script>

<template>
  <div v-if="any(s)" class="notices">
    <section v-for="n in s.devices" :key="n.id.toString" class="notice" role="status">
      <p><b>新しい端末が加わりました</b>: 「{{ n.name }}」（{{ Fmt.os(n.os) }}）が、あなたの名前で承認されました。</p>
      <p class="small muted">申し込んだ IP {{ n.clientIp.getOrElse("不明") }} · 承認 <span :title="Fmt.dateTime(n.approvedAt)">{{ Fmt.at(n.approvedAt) }}</span></p>
      <p v-if="n.deviceId.isEmpty" class="small muted">この端末はもう削除されています。</p>
      <div class="row actions">
        <button v-if="n.deviceId.isDefined" class="small danger" @click="remove(s, n)">自分ではない（削除する）</button>
        <button class="small" @click="dismiss(s, n)">{{ if (n.deviceId.isDefined) "自分で承認しました" else "閉じる" }}</button>
      </div>
    </section>
    <section v-for="n in s.members" :key="n.id.toString" class="notice member" role="status">
      <p><b>ネットワークに加えられました</b>: {{ n.addedBy }} さんがネットワーク「{{ n.networkName }}」にあなたを加えました（{{ NetRole.label(n.role) }}）。</p>
      <p class="small muted" :title="Fmt.dateTime(n.addedAt)">{{ Fmt.at(n.addedAt) }}</p>
      <p v-if="n.networkId.isEmpty" class="small muted">このネットワークはもう削除されています。</p>
      <div class="row actions">
        <button v-if="n.networkId.isDefined" class="small ghost danger" @click="leave(s, n)">抜ける</button>
        <button v-if="n.networkId.isDefined" class="small" @click="open(s, n)">開く</button>
        <button class="small" @click="dismissMember(s, n)">閉じる</button>
      </div>
    </section>
  </div>
</template>

<style scoped>
.notices { max-width: 1200px; margin: 0 auto; padding: 1.2rem 1.2rem 0; }
@media (max-width: 720px) { .notices { padding: .8rem .8rem 0; } }
.notice { border: 1px solid var(--warn); border-radius: 10px; padding: .7rem 1rem; margin: 0 0 1rem; background: var(--bg); }
.notice.member { border-color: var(--line); }
.notice p { margin: .2rem 0; }
.actions { gap: .4rem; justify-content: flex-end; flex-wrap: wrap; margin-top: .4rem; align-items: center; }
</style>
