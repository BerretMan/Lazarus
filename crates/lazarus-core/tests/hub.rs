use lazarus_core::base::Base;
use lazarus_core::connecteur::{Commande, Connecteur, Evenement};
use lazarus_core::hub::Hub;
use lazarus_core::modele::*;
use std::sync::{Arc, Mutex};

struct Faux(Reseau, Arc<Mutex<Vec<Commande>>>);
impl Connecteur for Faux {
    fn reseau(&self) -> Reseau {
        self.0
    }
    fn commander(&self, c: Commande) {
        self.1.lock().unwrap().push(c);
    }
}

fn hub() -> (Hub, Arc<Mutex<Vec<Commande>>>) {
    let mut h = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
    let l = Arc::new(Mutex::new(vec![]));
    h.ajouter(Box::new(Faux(Reseau::Telegram, l.clone())));
    (h, l)
}

fn msg(id: &str, moi: bool, date: i64) -> Message {
    let conv = IdConv::new(Reseau::Telegram, "a");
    Message { conv, id: id.into(), auteur: "Alix".into(), moi, texte: format!("texte {id}"), date, etat: Etat::Envoye }
}

#[test]
fn doublon_compte_une_fois() {
    let (mut h, _) = hub();
    let e = h.emetteur(Reseau::Telegram);
    for _ in 0..3 {
        e.emettre(Evenement::Message { msg: msg("1", false, 10), nouveau: true });
    }
    e.emettre(Evenement::Message { msg: msg("0", false, 5), nouveau: false });
    assert_eq!(h.relever().nouveaux.len(), 1);
    let c = &h.conversations().unwrap()[0];
    assert_eq!((c.non_lus, c.dernier, c.apercu.as_str(), c.titre.as_str()), (1, 10, "texte 1", "Alix"));
    let ids: Vec<_> = h.base().messages(&c.cle, 50).unwrap().into_iter().map(|m| m.id).collect();
    assert_eq!(ids, ["0", "1"]);
}

#[test]
fn envoi_puis_accuse_et_echo_dans_les_deux_ordres() {
    for echo_avant in [true, false] {
        let (mut h, l) = hub();
        let c = IdConv::new(Reseau::Telegram, "a");
        h.envoyer(&c, "  bonjour ").unwrap();
        let Commande::Envoyer { texte, local, .. } = l.lock().unwrap()[0].clone() else { panic!() };
        assert_eq!(texte, "bonjour");
        assert_eq!(h.base().messages(&c, 9).unwrap()[0].etat, Etat::EnCours);
        let e = h.emetteur(Reseau::Telegram);
        let echo = Evenement::Message { msg: msg("77", true, maintenant()), nouveau: true };
        let acc = Evenement::Accuse { conv: "a".into(), local, distant: Some("77".into()), etat: Etat::Envoye };
        let (x, y) = if echo_avant { (echo, acc) } else { (acc, echo) };
        e.emettre(x);
        e.emettre(y);
        assert!(h.relever().nouveaux.is_empty());
        let m = h.base().messages(&c, 9).unwrap();
        assert_eq!((m.len(), m[0].id.as_str(), m[0].etat), (1, "77", Etat::Envoye));
    }
}

#[test]
fn etat_ne_recule_pas() {
    let (mut h, _) = hub();
    let e = h.emetteur(Reseau::Telegram);
    e.emettre(Evenement::Message { msg: msg("1", true, 1), nouveau: false });
    for etat in [Etat::Lu, Etat::Envoye, Etat::Echec] {
        e.emettre(Evenement::Accuse { conv: "a".into(), local: "1".into(), distant: None, etat });
    }
    h.relever();
    assert_eq!(h.base().messages(&IdConv::new(Reseau::Telegram, "a"), 9).unwrap()[0].etat, Etat::Lu);
}

#[test]
fn renvoi_apres_echec() {
    let (mut h, l) = hub();
    let c = IdConv::new(Reseau::Telegram, "a");
    h.envoyer(&c, "test").unwrap();
    let id = h.base().messages(&c, 9).unwrap()[0].id.clone();
    h.renvoyer(&c, &id).unwrap(); // encore en cours : rien
    assert_eq!(l.lock().unwrap().len(), 1);
    h.emetteur(Reseau::Telegram).emettre(Evenement::Accuse { conv: "a".into(), local: id.clone(), distant: None, etat: Etat::Echec });
    h.relever();
    h.renvoyer(&c, &id).unwrap();
    assert_eq!(l.lock().unwrap().len(), 2);
    assert_eq!(h.base().messages(&c, 9).unwrap().len(), 1);
}

#[test]
fn un_connecteur_reste_dans_son_reseau() {
    let (mut h, _) = hub();
    h.emetteur(Reseau::Instagram).emettre(Evenement::Message { msg: msg("1", false, 1), nouveau: true });
    h.relever();
    assert_eq!(h.conversations().unwrap()[0].cle.reseau, Reseau::Instagram);
}

#[test]
fn persistance_droits_et_envoi_interrompu() {
    let d = std::env::temp_dir().join(id_local().replace(':', "-"));
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("l.db");
    let c = IdConv::new(Reseau::Telegram, "a");
    {
        let mut h = Hub::new(Base::ouvrir(&p).unwrap(), Arc::new(|| {})).unwrap();
        h.ajouter(Box::new(Faux(Reseau::Telegram, Default::default())));
        h.envoyer(&c, "coupé").unwrap();
        h.base().garder_brouillon(&c, "suite").unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(std::fs::metadata(&p).unwrap().permissions().mode() & 0o777, 0o600);
    }
    let h = Hub::new(Base::ouvrir(&p).unwrap(), Arc::new(|| {})).unwrap();
    assert_eq!(h.base().messages(&c, 9).unwrap()[0].etat, Etat::Echec);
    assert_eq!(h.base().brouillon(&c).unwrap(), "suite");
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn commande_jamais_lisible_dans_un_journal() {
    assert!(!format!("{:?}", Commande::Repondre("motdepasse".into())).contains("motdepasse"));
}

#[test]
fn lus_jusqua_ne_touche_que_mes_messages_envoyes() {
    let (mut h, _) = hub();
    let c = IdConv::new(Reseau::Telegram, "a");
    h.envoyer(&c, "en attente").unwrap();
    let e = h.emetteur(Reseau::Telegram);
    for (id, moi) in [("1", true), ("2", false), ("3", true)] {
        e.emettre(Evenement::Message { msg: msg(id, moi, 1), nouveau: false });
    }
    e.emettre(Evenement::LusJusqua { conv: "a".into(), id: 2 });
    h.relever();
    let lus: Vec<_> = h.base().messages(&c, 9).unwrap().into_iter().filter(|m| m.etat == Etat::Lu).map(|m| m.id).collect();
    assert_eq!(lus, ["1"]);
}

#[test]
fn un_nom_connu_n_est_pas_remplace_par_celui_du_message() {
    let (mut h, _) = hub();
    let e = h.emetteur(Reseau::WhatsApp);
    let id = "33600000000@s.whatsapp.net";
    let m = |i: &str, moi, auteur: &str| Message { conv: IdConv::new(Reseau::WhatsApp, id), auteur: auteur.into(), ..msg(i, moi, 1) };
    let titre = |h: &mut Hub| {
        h.relever();
        h.conversations().unwrap()[0].titre.clone()
    };
    e.emettre(Evenement::Nom { conv: id.into(), nom: "Fantôme".into() });
    h.relever();
    assert!(h.conversations().unwrap().is_empty());
    e.emettre(Evenement::Message { msg: m("1", true, ""), nouveau: false });
    assert_eq!(titre(&mut h), "+33600000000");
    e.emettre(Evenement::Message { msg: m("2", false, "pseudo"), nouveau: false });
    assert_eq!(titre(&mut h), "pseudo");
    e.emettre(Evenement::Nom { conv: id.into(), nom: "Camille".into() });
    e.emettre(Evenement::Message { msg: m("3", false, "autre pseudo"), nouveau: false });
    assert_eq!(titre(&mut h), "Camille");
}
