//! One person on several networks. The grouping is local, and always decided by the user: a name is chosen freely, it
//! doesn't prove who is writing.
use crate::base::{Base, Res};
use crate::model::{ConvId, Conversation, Network};
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Their conversations, one per account, in the order of networks. Never empty; a group is always alone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub accounts: Vec<Conversation>,
}

impl Person {
    /// The first real name: a number or an identifier is only used for lack of one.
    pub fn name(&self) -> &str {
        let real_one = |c: &&Conversation| c.title.chars().any(char::is_alphabetic) && !c.title.contains('@');
        &self.accounts.iter().find(real_one).unwrap_or(&self.accounts[0]).title
    }

    pub fn a(&self, c: &ConvId) -> bool {
        self.accounts.iter().any(|x| x.key == *c)
    }

    pub fn unread(&self) -> u32 {
        self.accounts.iter().fold(0, |n, c| n.saturating_add(c.unread))
    }

    pub fn recent_one(&self) -> &Conversation {
        self.accounts.iter().max_by_key(|c| c.last).unwrap_or(&self.accounts[0])
    }

    /// Conversation to show when the person is tapped: an unread message first, otherwise the one already open,
    /// otherwise the most recent. `network`: only look at that one, if it is there.
    pub fn to_open(&self, network: Option<Network>, active: Option<&ConvId>) -> &Conversation {
        let mut l: Vec<_> = self.accounts.iter().filter(|c| network.is_none_or(|r| r == c.key.network)).collect();
        if l.is_empty() {
            l = self.accounts.iter().collect();
        }
        l.into_iter().max_by_key(|c| (c.unread > 0, active == Some(&c.key), c.last)).unwrap_or(&self.accounts[0])
    }
}

/// Words of a name, without case or accents; no numbers, no initials.
fn words(t: &str) -> HashSet<String> {
    let t = simple(t);
    let l = t.split(|c: char| !c.is_alphabetic()).filter(|m| m.chars().count() >= 3);
    l.map(str::to_string).collect()
}

/// Shape of a text for searching: no case, no accents, no decorated letters (“𝐌𝐚𝐫𝐢𝐧” becomes “marin”).
pub fn simple(t: &str) -> String {
    t.nfkd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
}

/// Number of words shared by the names of two people: enough to suggest, never enough to decide.
pub fn likeness(a: &Person, b: &Person) -> usize {
    let names = |p: &Person| p.accounts.iter().flat_map(|c| words(&c.title)).collect::<HashSet<_>>();
    names(a).intersection(&names(b)).count()
}

impl Base {
    /// All conversations, grouped by person, the most recent first.
    pub fn persons(&self) -> Res<Vec<Person>> {
        let mut s = self.cx.prepare_cached("SELECT reseau,conv,personne FROM personnes")?;
        let mut links: HashMap<ConvId, i64> = HashMap::new();
        for x in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))? {
            let (r, c, p) = x?;
            if let Some(r) = Network::from_key(&r) {
                links.insert(ConvId::new(r, c), p);
            }
        }
        let mut l: Vec<Person> = vec![];
        let mut ranks: HashMap<i64, usize> = HashMap::new();
        // Conversations come from the most recent to the oldest: the first one gives the person their place.
        for c in self.conversations()? {
            let p = links.get(&c.key).filter(|_| !c.is_group);
            match p.and_then(|p| ranks.get(p)) {
                Some(&i) => l[i].accounts.push(c),
                None => {
                    if let Some(p) = p {
                        ranks.insert(*p, l.len());
                    }
                    l.push(Person { accounts: vec![c] });
                }
            }
        }
        l.iter_mut().for_each(|p| p.accounts.sort_by(|a, b| (a.key.network, &a.key.id).cmp(&(b.key.network, &b.key.id))));
        Ok(l)
    }

    /// `a` and `b` are the same person, with all the accounts already grouped on either side.
    pub fn group_with(&self, a: &ConvId, b: &ConvId) -> Res<()> {
        self.as_a_whole(|| {
            let link = |c: &ConvId| -> Res<Option<i64>> {
                let sql = "SELECT personne FROM personnes WHERE reseau=?1 AND conv=?2";
                self.cx.query_row(sql, params![c.network.key(), c.id], |r| r.get(0)).optional()
            };
            let (pa, pb) = (link(a)?, link(b)?);
            let p = match pa.or(pb) {
                Some(p) => p,
                None => self.cx.query_row("SELECT ifnull(max(personne),0)+1 FROM personnes", [], |r| r.get(0))?,
            };
            if let Some(pb) = pb {
                self.cx.execute("UPDATE personnes SET personne=?1 WHERE personne=?2", [p, pb])?;
            }
            for c in [a, b] {
                // Only a one-to-one conversation that we know.
                self.cx.execute(
                    "INSERT OR REPLACE INTO personnes SELECT reseau,id,?3 FROM conversations WHERE reseau=?1 AND id=?2 AND groupe=0",
                    params![c.network.key(), c.id, p],
                )?;
            }
            crate::sync::note_people(&self.cx)
        })
    }

    /// Sets this account apart again. No message is touched.
    pub fn separate(&self, c: &ConvId) -> Res<()> {
        self.cx.execute("DELETE FROM personnes WHERE reseau=?1 AND conv=?2", params![c.network.key(), c.id])?;
        crate::sync::note_people(&self.cx)
    }

    /// All or nothing. SAVEPOINT and not BEGIN: a transaction may already be open.
    fn as_a_whole(&self, f: impl FnOnce() -> Res<()>) -> Res<()> {
        self.cx.execute_batch("SAVEPOINT personnes")?;
        let r = f();
        self.cx.execute_batch(if r.is_ok() { "RELEASE personnes" } else { "ROLLBACK TO personnes; RELEASE personnes" })?;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::store_conversation;

    fn conv(b: &Base, r: Network, id: &str, title: &str, last: i64, unread: u32) -> ConvId {
        let c = Conversation {
            key: ConvId::new(r, id),
            title: title.into(),
            is_group: id.starts_with('g'),
            unread: 0,
            last,
            preview: String::new(),
            avatar: None,
        };
        store_conversation(&b.cx, &c, Some(unread)).unwrap();
        c.key
    }

    fn views(b: &Base) -> Vec<Vec<String>> {
        b.persons().unwrap().into_iter().map(|p| p.accounts.into_iter().map(|c| c.key.id).collect()).collect()
    }

    #[test]
    fn group_then_separate() {
        let b = Base::in_memory().unwrap();
        let i = conv(&b, Network::Instagram, "i", "noor_92", 40, 0);
        let x = conv(&b, Network::Telegram, "x", "Sacha", 30, 0);
        let w = conv(&b, Network::WhatsApp, "w", "+33600000000", 20, 2);
        let t = conv(&b, Network::Telegram, "t", "Noor", 10, 1);
        let g = conv(&b, Network::WhatsApp, "g", "Projet", 5, 0);
        b.group_with(&i, &w).unwrap();
        b.group_with(&x, &t).unwrap();
        assert_eq!(views(&b), [vec!["w", "i"], vec!["t", "x"], vec!["g"]]);
        // Two people already grouped become one; a group or an unknown doesn't get in.
        b.group_with(&w, &t).unwrap();
        b.group_with(&w, &g).unwrap();
        b.group_with(&w, &ConvId::new(Network::Telegram, "absent")).unwrap();
        assert_eq!(views(&b), [vec!["w", "t", "x", "i"], vec!["g"]]);
        b.separate(&x).unwrap();
        b.group_with(&w, &w).unwrap();
        assert_eq!(views(&b), [vec!["w", "t", "i"], vec!["x"], vec!["g"]]);

        let p = &b.persons().unwrap()[0];
        assert_eq!((p.name(), p.unread(), p.recent_one().key.id.as_str()), ("Noor", 3, "i"));
        // Unread first, then the conversation already open, then the most recent.
        assert_eq!(p.to_open(None, Some(&i)).key, w);
        assert_eq!(p.to_open(Some(Network::Instagram), None).key, i);
        b.mark_read(&w).unwrap();
        b.mark_read(&t).unwrap();
        let p = &b.persons().unwrap()[0];
        assert_eq!((&p.to_open(None, Some(&t)).key, &p.to_open(None, None).key), (&t, &i));

        // Network disconnected: its links leave with its conversations, and don't come back with them.
        b.forget_network(Network::WhatsApp).unwrap();
        conv(&b, Network::WhatsApp, "w", "Noor", 50, 0);
        assert_eq!(views(&b), [vec!["w"], vec!["t", "i"], vec!["x"]]);
    }

    #[test]
    fn close_names() {
        let p = |t: &str| {
            let b = Base::in_memory().unwrap();
            conv(&b, Network::Telegram, "a", t, 0, 0);
            b.persons().unwrap().remove(0)
        };
        for (a, b, n) in [
            ("Zoé Martin", "zoe.martin_7", 2),
            ("Noor", "NOOR 🌸", 1),
            ("Al B", "al b", 0),
            ("+33612345678", "33612345678", 0),
            ("Sacha", "Camille", 0),
        ] {
            assert_eq!(likeness(&p(a), &p(b)), n, "{a} / {b}");
        }
    }

    #[test]
    fn decorated_names_found() {
        for (t, expected) in [("𝐌𝐚𝐫𝐢𝐧", "marin"), ("Élise ÇA", "elise ca"), ("Ｍina ⓩ", "mina z"), ("Юлия", "юлия")]
        {
            assert_eq!(simple(t), expected);
        }
    }
}
