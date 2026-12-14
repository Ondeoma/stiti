<script lang="scala">
import stiti.web.*
import stiti.shared.*

import java.util.UUID
import scala.concurrent.Future
import scala.scalajs.concurrent.JSExecutionContext.Implicits.queue
import scala.util.{Failure, Success}

// 端末の承認（/device）. 端末のアプリに出ているコードを自分で打ち、端末の情報と入れるネットワークを確かめて承認する.
// コードは URL から受け取らず、ネットワークもはじめから選ばない（他人の申し込みの URL を踏まされても、ボタン 1 つで承認させない）
case class State(code: RV[String] = RV(""),
                 auth: RV[Option[DeviceAuthDto]] = RV(None),
                 name: RV[String] = RV(""),
                 nets: RV[List[NetworkDto]] = RV(Nil),
                 chosen: RV[Set[UUID]] = RV(Set.empty),
                 newNet: RV[String] = RV(""),
                 error: RV[String] = RV(""),
                 done: RV[Boolean] = RV(false),
                 // 申し込んだ IP が自分と違うとき、自分で申し込んだ端末だと確かめたか
                 mine: RV[Boolean] = RV(false),
                 now: RV[Double] = RV(scala.scalajs.js.Date.now()))

def initState() = State()

def lookup(s: State): Unit = {
  s.error := ""
  Api.deviceAuth(s.code.v.trim).onComplete {
    case Success(a) => s.auth := Some(a); s.name := a.name; s.mine := false
    case Failure(x) => s.auth := None; s.error := x.getMessage
  }
}

def mounted(s: State): Unit = {
  pageTitle("端末の承認")
  Toasts.report(Api.networks())(s.nets := _)
  // 残り時間の表示を 1 秒ごとに進める
  useInterval(1000)(s.now := scala.scalajs.js.Date.now())
}

def toggle(s: State, id: UUID): Unit = s.chosen := (if (s.chosen.v.contains(id)) s.chosen.v - id else s.chosen.v + id)
def on(s: State, id: UUID) = s.chosen.mapC(_.contains(id))

/** ネットワークがなければ、名前だけで作ってから入れる. */
private def networksToJoin(s: State): Future[List[UUID]] =
  if (s.nets.v.isEmpty && s.newNet.v.trim.nonEmpty) Api.createNetwork(NetworkReq(s.newNet.v.trim)).map(n => List(n.id))
  else Future.successful(s.chosen.v.toList)

def approve(s: State, a: DeviceAuthDto): Unit = {
  def go(): Unit = networksToJoin(s).flatMap(ids => Api.approveDevice(ApproveReq(a.userCode, ids, Some(s.name.v.trim)))).onComplete {
    case Success(j) =>
      s.done := true
      // 入れなかったネットワーク（空いている仮想 IP がないなど）があれば知らせる
      val failed = j.hcursor.get[List[String]]("joinFailed").getOrElse(Nil)
      val names = s.nets.v.filter(n => failed.contains(n.id.toString)).map(_.name)
      if (names.nonEmpty) Toasts.show(s"次のネットワークには入れませんでした: ${names.mkString("、")}", error = true)
    case Failure(x) => s.error := x.getMessage
  }
  // 何を・どこへ入れるかを、承認の前にもう一度見せる（入れたネットワークの全端末に、この端末から届くようになる）
  val chosen = s.nets.v.filter(n => s.chosen.v.contains(n.id)).map(n => s"「${n.name}」")
  val where =
    if (chosen.nonEmpty) s"ネットワーク ${chosen.mkString("、")} に入れます。入れたネットワークのすべての端末に、この端末から届くようになります。"
    else if (s.newNet.v.trim.nonEmpty) s"ネットワーク「${s.newNet.v.trim}」を作って入れます。"
    else "どのネットワークにも入れません（あとから「端末」の画面で入れられます）。"
  Dialog.confirm(s"端末「${s.name.v.trim}」（${Fmt.os(a.os)}・公開鍵の指紋 ${Fmt.fingerprint(a.deviceKey)}）を、あなたの端末として登録し、$where 承認しますか？", "承認する", danger = chosen.nonEmpty)(go())
}

def auths(s: State) = computed(if (s.done.v) Nil else s.auth.v.toList)
def pending(s: State) = computed(s.auth.v.isEmpty && !s.done.v)
def left(s: State, a: DeviceAuthDto) = s.now.mapC(_ => Fmt.remaining(a.expiresAt))
def expired(s: State, a: DeviceAuthDto) = left(s, a).mapC(_.isEmpty)
def noNets(s: State) = s.nets.mapC(_.isEmpty)
/** 申し込んだ IP が自分と違うのに、自分の端末だと確かめていなければ承認させない. */
def blocked(s: State, a: DeviceAuthDto) = s.mine.mapC(m => !a.sameNetwork && !m)
</script>

<template>
  <div class="page narrow">
    <h1>端末の承認</h1>
    <section v-if="s.done" class="panel">
      <p><b>承認しました。</b>端末のアプリに戻ってください。数秒でつながります。</p>
      <p><RouterLink to="/devices">端末の一覧へ</RouterLink></p>
    </section>
    <section v-if="pending(s)" class="panel">
      <p>端末のアプリに出ている確認用のコードを入れてください。</p>
      <form class="row" @submit.prevent="lookup(s)">
        <input type="text" v-model="s.code" v-focus placeholder="ABCD-EFGH" maxlength="16" class="code" aria-label="確認用のコード" autocomplete="one-time-code" autocapitalize="characters" spellcheck="false" required>
        <button type="submit" class="primary">次へ</button>
      </form>
      <p v-if="s.error.mapC(_.nonEmpty)" class="error">{{ s.error }}</p>
    </section>
    <section v-for="a in auths(s)" class="panel">
      <p>次の端末を、あなた（{{ Store.me.v.map(_.name).getOrElse("") }}）の端末として登録します。<b>端末のアプリに出ているコードが <span class="code">{{ a.userCode }}</span> と同じか</b>確かめてください。自分で始めたものでなければ、承認しないでください。</p>
      <dl class="facts small">
        <dt>OS</dt><dd>{{ Fmt.os(a.os) }}</dd>
        <dt>申し込み</dt><dd>{{ Fmt.time(a.requestedAt) }}（{{ a.clientIp.getOrElse("IP 不明") }}）</dd>
        <dt>公開鍵の指紋</dt><dd class="mono" :title="a.deviceKey">{{ Fmt.fingerprint(a.deviceKey) }}</dd>
        <dt>期限</dt><dd>{{ left(s, a).mapC(_.getOrElse("切れました")) }}</dd>
      </dl>
      <div v-if="!a.sameNetwork" class="warn">
        <p><b>注意: この申し込みは、いまあなたが使っているネットワークとは別の場所（{{ a.clientIp.getOrElse("IP 不明") }}）から来ています。</b>
          だれかから送られたリンクやコードで開いたのなら、承認しないでください。承認すると、その人の端末があなたの端末としてネットワークに入ります。</p>
        <label class="row choice"><input type="checkbox" :checked="s.mine" @change="s.mine := !s.mine.v"> 自分で申し込んだ端末で、端末のアプリに出ているコードと同じことを確かめました</label>
      </div>
      <p v-if="a.sameNetwork" class="small muted">申し込んだ IP が、端末のある場所（自宅・会社など）と大きく違うときは、承認しないでください。</p>
      <p v-if="expired(s, a)" class="error">期限が切れました。端末のアプリで、もう一度ログインしてください。</p>
      <form v-if="!expired(s, a).v" @submit.prevent="approve(s, a)">
        <label class="field"><span>端末の名前</span><input type="text" v-model="s.name" maxlength="63" required></label>
        <div class="field"><span>入れるネットワーク</span>
          <label v-for="n in s.nets" class="row choice"><input type="checkbox" :checked="on(s, n.id)" @change="toggle(s, n.id)"> {{ n.name }} <span class="muted mono small">{{ n.cidr }}</span></label>
          <label v-if="noNets(s)" class="field"><span class="small muted">ネットワークがまだありません。名前を入れると、作ってから入れます（空のままなら、どこにも入れずに承認します）。</span>
            <input type="text" v-model="s.newNet" maxlength="100" placeholder="例: 自宅"></label>
        </div>
        <p v-if="s.error.mapC(_.nonEmpty)" class="error">{{ s.error }}</p>
        <button type="submit" class="primary" :disabled="blocked(s, a)">承認する</button>
      </form>
    </section>
  </div>
</template>

<style scoped>
.code { font-family: ui-monospace, monospace; font-size: 1.2rem; letter-spacing: .1em; text-transform: uppercase; }
.mono { font-family: ui-monospace, monospace; }
.facts { display: grid; grid-template-columns: auto 1fr; gap: .2rem 1rem; margin: .6rem 0; }
.facts dt { color: var(--muted); }
.facts dd { margin: 0; }
.choice { align-items: center; gap: .4rem; }
.warn { border: 1px solid var(--danger, #c33); border-radius: 8px; padding: .5rem .7rem; margin: .6rem 0; }
</style>
