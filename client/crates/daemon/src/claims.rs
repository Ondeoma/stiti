//! 同時に使うネットワークの CIDR の重なりの確認（サーバーをまたいで）.
//!
//! 決め方（先着順にはしない. 起動の順で結果が変わらないように）:
//! - 重ならなければ使う
//! - 重なる相手があるとき、自分だけが「前に使っていた」（状態ファイルに覚えている）なら自分を使い、相手は使わない
//! - それ以外（どちらも新しい・どちらも前に使っていた）は、どちらも使わず、理由を status に出す
//!
//! 変わったら `subscribe` の番号が進むので、各サーバーは決め直す.

use crate::state::ActiveNetwork;
use crate::util::lock;
use std::sync::Mutex;
use stiti_proto::cidr::Cidr;
use tokio::sync::{mpsc, watch};

#[derive(Debug, Clone, PartialEq)]
pub struct Claim {
    pub server: String,
    pub network: String,
    pub name: String,
    pub cidr: Cidr,
}

impl Claim {
    fn same(&self, server: &str, network: &str) -> bool {
        self.server == server && self.network == network
    }
}

#[derive(Default)]
struct Inner {
    /// 各サーバーが使いたいネットワーク
    wants: Vec<Claim>,
    /// 前に使っていたネットワーク（優先する）
    sticky: Vec<Claim>,
}

pub struct Claims {
    inner: Mutex<Inner>,
    changed: watch::Sender<u64>,
    /// 優先が変わったら知らせる（デーモンが状態ファイルに書く）
    persist: Option<mpsc::UnboundedSender<()>>,
}

impl Claims {
    pub fn new(active: &[ActiveNetwork], persist: Option<mpsc::UnboundedSender<()>>) -> Claims {
        let sticky = active
            .iter()
            .filter_map(|a| {
                Some(Claim {
                    server: a.server.clone(),
                    network: a.network.clone(),
                    name: String::new(),
                    cidr: a.cidr.parse().ok()?,
                })
            })
            .collect();
        Claims { inner: Mutex::new(Inner { wants: Vec::new(), sticky }), changed: watch::channel(0).0, persist }
    }

    /// 変わるたびに進む番号
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    fn bump(&self) {
        self.changed.send_modify(|n| *n = n.wrapping_add(1));
    }

    fn sticky_changed(&self) {
        if let Some(p) = &self.persist {
            let _ = p.send(());
        }
    }

    /// サーバーの使いたいネットワークを入れ替える. 入っていない（Netmap から消えた・使わない）ものは、優先も外す
    pub fn set_wants(&self, server: &str, wants: Vec<Claim>) {
        let (changed, sticky_changed) = {
            let mut g = lock(&self.inner);
            let before: Vec<Claim> = g.wants.iter().filter(|c| c.server == server).cloned().collect();
            g.wants.retain(|c| c.server != server);
            let n = g.sticky.len();
            g.sticky.retain(|s| s.server != server || wants.iter().any(|w| w.same(&s.server, &s.network)));
            let sticky_changed = g.sticky.len() != n;
            let changed = before != wants || sticky_changed;
            g.wants.extend(wants);
            (changed, sticky_changed)
        };
        if sticky_changed {
            self.sticky_changed();
        }
        if changed {
            self.bump();
        }
    }

    /// サーバーが止まった（down など）. 使いたいものは外すが、優先は覚えておく
    pub fn withdraw(&self, server: &str) {
        let changed = {
            let mut g = lock(&self.inner);
            let n = g.wants.len();
            g.wants.retain(|c| c.server != server);
            g.wants.len() != n
        };
        if changed {
            self.bump();
        }
    }

    /// サーバーから抜けた. 優先も忘れる
    pub fn forget_server(&self, server: &str) {
        lock(&self.inner).sticky.retain(|c| c.server != server);
        self.withdraw(server);
        self.sticky_changed();
        self.bump();
    }

    /// そのネットワークを使ってよいか. だめなら理由
    pub fn decide(&self, server: &str, network: &str) -> Result<(), String> {
        let g = lock(&self.inner);
        let Some(me) = g.wants.iter().find(|c| c.same(server, network)) else {
            return Err("使うネットワークとして登録されていません".into());
        };
        let is_sticky = |c: &Claim| g.sticky.iter().any(|s| s.same(&c.server, &c.network) && s.cidr == c.cidr);
        // 相手: ほかの使いたいもの + まだつないでいない（優先だけ覚えている）もの
        let mut rivals: Vec<(&Claim, bool)> = g
            .wants
            .iter()
            .filter(|c| !c.same(server, network) && c.cidr.overlaps(&me.cidr))
            .map(|c| (c, is_sticky(c)))
            .collect();
        for s in &g.sticky {
            if !s.same(server, network)
                && s.cidr.overlaps(&me.cidr)
                && !g.wants.iter().any(|w| w.same(&s.server, &s.network))
            {
                rivals.push((s, true));
            }
        }
        if rivals.is_empty() {
            return Ok(());
        }
        let me_sticky = is_sticky(me);
        let names = rivals.iter().map(|(c, _)| describe(c)).collect::<Vec<_>>().join("・");
        if me_sticky && rivals.iter().all(|(_, s)| !s) {
            return Ok(());
        }
        if rivals.iter().any(|(_, s)| *s) && !me_sticky {
            Err(format!("CIDR {} が、前から使っている {names} と重なるので使いません", me.cidr))
        } else {
            Err(format!(
                "CIDR {} が {names} と重なるので、どちらも使いません（片方を使わないようにしてください）",
                me.cidr
            ))
        }
    }

    /// 実際に使い始めた. 次からは優先する
    pub fn mark_active(&self, server: &str, network: &str) {
        let added = {
            let mut g = lock(&self.inner);
            let Some(me) = g.wants.iter().find(|c| c.same(server, network)).cloned() else { return };
            if g.sticky.iter().any(|s| s.same(server, network) && s.cidr == me.cidr) {
                false
            } else {
                g.sticky.retain(|s| !s.same(server, network));
                g.sticky.push(me);
                true
            }
        };
        if added {
            self.sticky_changed();
            self.bump();
        }
    }

    /// 状態ファイルに書く優先の一覧
    pub fn active_list(&self) -> Vec<ActiveNetwork> {
        lock(&self.inner)
            .sticky
            .iter()
            .map(|c| ActiveNetwork { server: c.server.clone(), network: c.network.clone(), cidr: c.cidr.to_string() })
            .collect()
    }

    /// 使っている・使いたいすべての CIDR（エンドポイントや手元のアドレスから除く）
    pub fn all_cidrs(&self) -> Vec<Cidr> {
        let g = lock(&self.inner);
        let mut v: Vec<Cidr> = g.wants.iter().chain(g.sticky.iter()).map(|c| c.cidr).collect();
        v.dedup();
        v
    }
}

fn describe(c: &Claim) -> String {
    let name = if c.name.is_empty() { c.network.as_str() } else { c.name.as_str() };
    format!("「{name}」（{}・{}）", c.server, c.cidr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn claim(server: &str, network: &str, cidr: &str) -> Claim {
        Claim { server: server.into(), network: network.into(), name: network.into(), cidr: cidr.parse().unwrap() }
    }

    #[test]
    fn both_new_overlapping_are_stopped() {
        let c = Claims::new(&[], None);
        c.set_wants("s1", vec![claim("s1", "n1", "100.80.1.0/24")]);
        assert!(c.decide("s1", "n1").is_ok(), "重ならなければ使う");
        c.set_wants("s2", vec![claim("s2", "n9", "100.80.0.0/16"), claim("s2", "n2", "100.81.0.0/24")]);
        // 先着順ではない: どちらも止める
        assert!(c.decide("s1", "n1").unwrap_err().contains("どちらも"));
        assert!(c.decide("s2", "n9").unwrap_err().contains("どちらも"));
        assert!(c.decide("s2", "n2").is_ok());
        // 片方が使わなくなれば、もう片方は使える（Netmap から消えた・使わない）
        c.set_wants("s2", vec![claim("s2", "n2", "100.81.0.0/24")]);
        assert!(c.decide("s1", "n1").is_ok());
    }

    #[test]
    fn previously_active_wins_regardless_of_order() {
        let active = [ActiveNetwork { server: "s1".into(), network: "n1".into(), cidr: "100.80.1.0/24".into() }];
        let c = Claims::new(&active, None);
        // s2 が先につないでも、s1 がまだつないでいなくても、前から使っている s1 を優先する
        c.set_wants("s2", vec![claim("s2", "n9", "100.80.0.0/16")]);
        assert!(c.decide("s2", "n9").unwrap_err().contains("前から使っている"));
        c.set_wants("s1", vec![claim("s1", "n1", "100.80.1.0/24")]);
        assert!(c.decide("s1", "n1").is_ok());
        assert!(c.decide("s2", "n9").is_err());
        // down しても優先は残る. ログアウトしたら忘れる
        c.withdraw("s1");
        assert!(c.decide("s2", "n9").is_err());
        c.forget_server("s1");
        assert!(c.decide("s2", "n9").is_ok());
        c.mark_active("s2", "n9");
        assert_eq!(c.active_list().len(), 1);
    }

    #[test]
    fn changes_are_signalled() {
        let c = Claims::new(&[], None);
        let mut rx = c.subscribe();
        c.set_wants("s1", vec![claim("s1", "n1", "100.80.1.0/24")]);
        assert!(rx.has_changed().unwrap());
        rx.borrow_and_update();
        // 同じものを入れ直しても進まない（決め直しが回り続けない）
        c.set_wants("s1", vec![claim("s1", "n1", "100.80.1.0/24")]);
        assert!(!rx.has_changed().unwrap());
    }
}
