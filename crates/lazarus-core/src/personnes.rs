//! Une même personne sur plusieurs réseaux. Le regroupement est local, et toujours décidé par l'utilisateur :
//! un nom se choisit librement, il ne prouve pas qui écrit.
use crate::base::{Base, Res};
use crate::modele::{Conversation, IdConv, Reseau};
use rusqlite::{OptionalExtension, params};
use std::collections::{HashMap, HashSet};
use unicode_normalization::{UnicodeNormalization, char::is_combining_mark};

/// Ses conversations, une par compte, dans l'ordre des réseaux. Jamais vide ; un groupe est toujours seul.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Personne {
    pub comptes: Vec<Conversation>,
}

impl Personne {
    /// Le premier vrai nom : un numéro ou un identifiant ne sert qu'à défaut.
    pub fn nom(&self) -> &str {
        let vrai = |c: &&Conversation| c.titre.chars().any(char::is_alphabetic) && !c.titre.contains('@');
        &self.comptes.iter().find(vrai).unwrap_or(&self.comptes[0]).titre
    }

    pub fn a(&self, c: &IdConv) -> bool {
        self.comptes.iter().any(|x| x.cle == *c)
    }

    pub fn non_lus(&self) -> u32 {
        self.comptes.iter().fold(0, |n, c| n.saturating_add(c.non_lus))
    }

    pub fn recente(&self) -> &Conversation {
        self.comptes.iter().max_by_key(|c| c.dernier).unwrap_or(&self.comptes[0])
    }

    /// Conversation à montrer quand on touche la personne : un message non lu d'abord, sinon celle déjà ouverte,
    /// sinon la plus récente. `reseau` : ne regarder que celui-là, s'il y est.
    pub fn a_ouvrir(&self, reseau: Option<Reseau>, active: Option<&IdConv>) -> &Conversation {
        let mut l: Vec<_> = self.comptes.iter().filter(|c| reseau.is_none_or(|r| r == c.cle.reseau)).collect();
        if l.is_empty() {
            l = self.comptes.iter().collect();
        }
        l.into_iter().max_by_key(|c| (c.non_lus > 0, active == Some(&c.cle), c.dernier)).unwrap_or(&self.comptes[0])
    }
}

/// Mots d'un nom, sans casse ni accents ; ni numéros, ni initiales.
fn mots(t: &str) -> HashSet<String> {
    let t = simple(t);
    let l = t.split(|c: char| !c.is_alphabetic()).filter(|m| m.chars().count() >= 3);
    l.map(str::to_string).collect()
}

/// Forme d'un texte pour chercher : ni casse, ni accents, ni lettres décorées (« 𝐌𝐚𝐫𝐢𝐧 » devient « marin »).
pub fn simple(t: &str) -> String {
    t.nfkd().filter(|c| !is_combining_mark(*c)).flat_map(char::to_lowercase).collect()
}

/// Nombre de mots en commun entre les noms de deux personnes : de quoi proposer, jamais de quoi décider.
pub fn ressemblance(a: &Personne, b: &Personne) -> usize {
    let noms = |p: &Personne| p.comptes.iter().flat_map(|c| mots(&c.titre)).collect::<HashSet<_>>();
    noms(a).intersection(&noms(b)).count()
}

impl Base {
    /// Toutes les conversations, regroupées par personne, la plus récente d'abord.
    pub fn personnes(&self) -> Res<Vec<Personne>> {
        let mut s = self.cx.prepare_cached("SELECT reseau,conv,personne FROM personnes")?;
        let mut liens: HashMap<IdConv, i64> = HashMap::new();
        for x in s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get(2)?)))? {
            let (r, c, p) = x?;
            if let Some(r) = Reseau::depuis_cle(&r) {
                liens.insert(IdConv::new(r, c), p);
            }
        }
        let mut l: Vec<Personne> = vec![];
        let mut rangs: HashMap<i64, usize> = HashMap::new();
        // Les conversations arrivent de la plus récente à la plus ancienne : la première donne sa place à la personne.
        for c in self.conversations()? {
            let p = liens.get(&c.cle).filter(|_| !c.groupe);
            match p.and_then(|p| rangs.get(p)) {
                Some(&i) => l[i].comptes.push(c),
                None => {
                    if let Some(p) = p {
                        rangs.insert(*p, l.len());
                    }
                    l.push(Personne { comptes: vec![c] });
                }
            }
        }
        l.iter_mut().for_each(|p| p.comptes.sort_by(|a, b| (a.cle.reseau, &a.cle.id).cmp(&(b.cle.reseau, &b.cle.id))));
        Ok(l)
    }

    /// `a` et `b` sont la même personne, avec tous les comptes déjà regroupés de part et d'autre.
    pub fn regrouper(&self, a: &IdConv, b: &IdConv) -> Res<()> {
        self.ensemble(|| {
            let lien = |c: &IdConv| -> Res<Option<i64>> {
                let sql = "SELECT personne FROM personnes WHERE reseau=?1 AND conv=?2";
                self.cx.query_row(sql, params![c.reseau.cle(), c.id], |r| r.get(0)).optional()
            };
            let (pa, pb) = (lien(a)?, lien(b)?);
            let p = match pa.or(pb) {
                Some(p) => p,
                None => self.cx.query_row("SELECT ifnull(max(personne),0)+1 FROM personnes", [], |r| r.get(0))?,
            };
            if let Some(pb) = pb {
                self.cx.execute("UPDATE personnes SET personne=?1 WHERE personne=?2", [p, pb])?;
            }
            for c in [a, b] {
                // Seulement une conversation à deux que l'on connaît.
                self.cx.execute(
                    "INSERT OR REPLACE INTO personnes SELECT reseau,id,?3 FROM conversations WHERE reseau=?1 AND id=?2 AND groupe=0",
                    params![c.reseau.cle(), c.id, p],
                )?;
            }
            crate::synchro::noter_personnes(&self.cx)
        })
    }

    /// Remet ce compte à part. Aucun message n'est touché.
    pub fn separer(&self, c: &IdConv) -> Res<()> {
        self.cx.execute("DELETE FROM personnes WHERE reseau=?1 AND conv=?2", params![c.reseau.cle(), c.id])?;
        crate::synchro::noter_personnes(&self.cx)
    }

    /// Tout ou rien. SAVEPOINT et non BEGIN : une transaction peut déjà être ouverte.
    fn ensemble(&self, f: impl FnOnce() -> Res<()>) -> Res<()> {
        self.cx.execute_batch("SAVEPOINT personnes")?;
        let r = f();
        self.cx.execute_batch(if r.is_ok() { "RELEASE personnes" } else { "ROLLBACK TO personnes; RELEASE personnes" })?;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::base::enregistrer_conversation;

    fn conv(b: &Base, r: Reseau, id: &str, titre: &str, dernier: i64, non_lus: u32) -> IdConv {
        let c = Conversation {
            cle: IdConv::new(r, id),
            titre: titre.into(),
            groupe: id.starts_with('g'),
            non_lus: 0,
            dernier,
            apercu: String::new(),
            avatar: None,
        };
        enregistrer_conversation(&b.cx, &c, Some(non_lus)).unwrap();
        c.cle
    }

    fn vues(b: &Base) -> Vec<Vec<String>> {
        b.personnes().unwrap().into_iter().map(|p| p.comptes.into_iter().map(|c| c.cle.id).collect()).collect()
    }

    #[test]
    fn regrouper_puis_separer() {
        let b = Base::memoire().unwrap();
        let i = conv(&b, Reseau::Instagram, "i", "noor_92", 40, 0);
        let x = conv(&b, Reseau::Telegram, "x", "Sacha", 30, 0);
        let w = conv(&b, Reseau::WhatsApp, "w", "+33600000000", 20, 2);
        let t = conv(&b, Reseau::Telegram, "t", "Noor", 10, 1);
        let g = conv(&b, Reseau::WhatsApp, "g", "Projet", 5, 0);
        b.regrouper(&i, &w).unwrap();
        b.regrouper(&x, &t).unwrap();
        assert_eq!(vues(&b), [vec!["w", "i"], vec!["t", "x"], vec!["g"]]);
        // Deux personnes déjà regroupées n'en font plus qu'une ; un groupe ou un inconnu n'entre pas.
        b.regrouper(&w, &t).unwrap();
        b.regrouper(&w, &g).unwrap();
        b.regrouper(&w, &IdConv::new(Reseau::Telegram, "absent")).unwrap();
        assert_eq!(vues(&b), [vec!["w", "t", "x", "i"], vec!["g"]]);
        b.separer(&x).unwrap();
        b.regrouper(&w, &w).unwrap();
        assert_eq!(vues(&b), [vec!["w", "t", "i"], vec!["x"], vec!["g"]]);

        let p = &b.personnes().unwrap()[0];
        assert_eq!((p.nom(), p.non_lus(), p.recente().cle.id.as_str()), ("Noor", 3, "i"));
        // Non lu d'abord, puis la conversation déjà ouverte, puis la plus récente.
        assert_eq!(p.a_ouvrir(None, Some(&i)).cle, w);
        assert_eq!(p.a_ouvrir(Some(Reseau::Instagram), None).cle, i);
        b.marquer_lu(&w).unwrap();
        b.marquer_lu(&t).unwrap();
        let p = &b.personnes().unwrap()[0];
        assert_eq!((&p.a_ouvrir(None, Some(&t)).cle, &p.a_ouvrir(None, None).cle), (&t, &i));

        // Réseau déconnecté : ses liens partent avec ses conversations, et ne reviennent pas avec elles.
        b.oublier_reseau(Reseau::WhatsApp).unwrap();
        conv(&b, Reseau::WhatsApp, "w", "Noor", 50, 0);
        assert_eq!(vues(&b), [vec!["w"], vec!["t", "i"], vec!["x"]]);
    }

    #[test]
    fn noms_proches() {
        let p = |t: &str| {
            let b = Base::memoire().unwrap();
            conv(&b, Reseau::Telegram, "a", t, 0, 0);
            b.personnes().unwrap().remove(0)
        };
        for (a, b, n) in [
            ("Zoé Martin", "zoe.martin_7", 2),
            ("Noor", "NOOR 🌸", 1),
            ("Al B", "al b", 0),
            ("+33612345678", "33612345678", 0),
            ("Sacha", "Camille", 0),
        ] {
            assert_eq!(ressemblance(&p(a), &p(b)), n, "{a} / {b}");
        }
    }

    #[test]
    fn noms_decores_retrouves() {
        for (t, attendu) in [("𝐌𝐚𝐫𝐢𝐧", "marin"), ("Élise ÇA", "elise ca"), ("Ｍina ⓩ", "mina z"), ("Юлия", "юлия")]
        {
            assert_eq!(simple(t), attendu);
        }
    }
}
