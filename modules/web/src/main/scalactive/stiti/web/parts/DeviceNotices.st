<script lang="scala">
import stiti.web.*
import stiti.shared.*

import scala.scalajs.concurrent.JSExecutionContext.Implicits.queue

// 自分の名前で端末が承認されたことの知らせ（画面を開いたときに、どの画面の上にも出す）.
// 承認したのとは別のブラウザ・端末でも出る（知らせは DB にある）. 自分で承認したものなら閉じ、心当たりがなければその場で外す
case class State(list: RV[List[DeviceNoticeDto]] = RV(Nil))

def initState() = State()

def mounted(s: State): Unit = Toasts.report(Api.deviceNotices())(s.list := _)

private def drop(s: State, n: DeviceNoticeDto): Unit = s.list := s.list.v.filterNot(_.id == n.id)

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
</script>

<template>
  <div v-if="s.list.mapC(_.nonEmpty)" class="notices">
    <section v-for="n in s.list" :key="n.id.toString" class="notice" role="status">
      <p><b>新しい端末が加わりました</b>: 「{{ n.name }}」（{{ Fmt.os(n.os) }}）が、あなたの名前で承認されました。</p>
      <p class="small muted">申し込んだ IP {{ n.clientIp.getOrElse("不明") }} · 承認 {{ Fmt.dateTime(n.approvedAt) }}</p>
      <p v-if="n.deviceId.isEmpty" class="small muted">この端末はもう削除されています。</p>
      <div class="row actions">
        <button v-if="n.deviceId.isDefined" class="small danger" @click="remove(s, n)">自分ではない（削除する）</button>
        <button class="small" @click="dismiss(s, n)">{{ if (n.deviceId.isDefined) "自分で承認しました" else "閉じる" }}</button>
      </div>
    </section>
  </div>
</template>

<style scoped>
.notices { max-width: 1200px; margin: 0 auto; padding: 1.2rem 1.2rem 0; }
@media (max-width: 720px) { .notices { padding: .8rem .8rem 0; } }
.notice { border: 1px solid var(--warn); border-radius: 10px; padding: .7rem 1rem; margin: 0 0 1rem; background: var(--bg); }
.notice p { margin: .2rem 0; }
.actions { gap: .4rem; justify-content: flex-end; flex-wrap: wrap; margin-top: .4rem; }
</style>
