use super::*;
use crate::connecteur::Connecteur;
use std::cell::Cell;
use std::sync::{Arc, Mutex};

type File<T> = Arc<Mutex<Vec<T>>>;

struct Fil(File<Ordre>);
impl Liaison for Fil {
    fn ordonner(&self, o: Ordre) {
        self.0.lock().unwrap().push(o);
    }
}

struct Faux(Reseau, File<Commande>);
impl Connecteur for Faux {
    fn reseau(&self) -> Reseau {
        self.0
    }
    fn commander(&self, c: Commande) {
        self.1.lock().unwrap().push(c);
    }
}

struct Session(File<String>);
impl Comptes for Session {
    fn possede(&self, _: Reseau) -> bool {
        !self.0.lock().unwrap().is_empty()
    }
    fn lire(&self, r: Reseau) -> Option<String> {
        self.0.lock().unwrap().first().cloned().filter(|_| r == Reseau::Instagram)
    }
    fn poser(&self, _: Reseau, d: &str) -> bool {
        self.0.lock().unwrap().push(d.into());
        true
    }
}

struct Poste {
    nom: &'static str,
    h: Hub,
    sortie: File<Ordre>,
    entree: mpsc::Sender<Nouvelle>,
    commandes: File<Commande>,
    session: File<String>,
    rel: Releve,
}

impl Poste {
    fn new(nom: &'static str) -> Self {
        let mut h = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
        // Créée d'ordinaire par le module de chiffrement.
        h.base().cx.execute_batch("CREATE TABLE lz_compte(boite TEXT)").unwrap();
        let (sortie, commandes, session): (File<Ordre>, File<Commande>, File<String>) = Default::default();
        for r in Reseau::TOUS {
            h.ajouter(Box::new(Faux(r, commandes.clone())));
        }
        let (entree, rx) = mpsc::channel();
        h.synchroniser(Box::new(Fil(sortie.clone())), Box::new(Session(session.clone())), rx).unwrap();
        Self { nom, h, sortie, entree, commandes, session, rel: Releve::default() }
    }

    fn relier(mut self, r: Reseau, compte: &str) -> Self {
        self.h.emetteur(r).etat(EtatConnexion::Connecte { compte: compte.into() });
        if r == Reseau::WhatsApp {
            self.h.emetteur(r).emettre(Evenement::Identite { nom: "Moi".into(), numero: compte.into() });
        }
        self.passer();
        self
    }

    fn compte_lazarus(self) -> Self {
        self.h.base().cx.execute("INSERT INTO lz_compte VALUES('b')", []).unwrap();
        self
    }

    fn passer(&mut self) {
        let r = self.h.relever();
        self.rel.nouveaux.extend(r.nouveaux);
        self.rel.medias_echec.extend(r.medias_echec);
        self.rel.synchro.extend(r.synchro);
        self.rel.etats.extend(r.etats);
    }

    fn recevoir(&mut self, r: Reseau, conv: &str, id: &str, date: i64) {
        self.h.emetteur(r).emettre(Evenement::Message { msg: msg(r, conv, id, date), nouveau: true });
        self.passer();
    }

    fn ids(&self, r: Reseau, conv: &str) -> Vec<String> {
        self.h.base().messages(&IdConv::new(r, conv), 5000).unwrap().into_iter().map(|m| m.id).collect()
    }

    fn commandes(&self) -> Vec<Commande> {
        std::mem::take(&mut self.commandes.lock().unwrap())
    }

    fn reglage(&self, c: &str) -> String {
        self.h.base().reglage(c).unwrap().unwrap_or_default()
    }
}

fn msg(r: Reseau, conv: &str, id: &str, date: i64) -> Message {
    let conv = IdConv::new(r, conv);
    Message { conv, id: id.into(), auteur: "Alix".into(), moi: false, texte: format!("texte {id}"), date, etat: Etat::Envoye, media: None }
}

/// Transporte tout ce que les deux se disent, jusqu'au silence. Renvoie le nombre de messages échangés.
fn echanger(a: &mut Poste, b: &mut Poste) -> usize {
    let n = Cell::new(0);
    let porter = |de: &Poste, vers: &Poste| {
        for o in std::mem::take(&mut *de.sortie.lock().unwrap()) {
            if let Ordre::Envoyer { pair, texte, blob } = o {
                assert_eq!(pair, vers.nom);
                n.set(n.get() + 1);
                vers.entree.send(Nouvelle::Recu { pair: de.nom.into(), texte, blob }).unwrap();
            }
        }
    };
    let mut calme = 0;
    for _ in 0..2000 {
        let avant = n.get();
        a.passer();
        b.passer();
        porter(a, b);
        porter(b, a);
        calme = if n.get() == avant { calme + 1 } else { 0 };
        if calme == 3 {
            return n.get();
        }
    }
    panic!("les deux appareils ne se taisent jamais");
}

fn joindre(a: &mut Poste, b: &mut Poste) {
    for (x, y) in [(&*a, &*b), (&*b, &*a)] {
        let l = vec![Appareil { id: y.nom.into(), nom: y.nom.into(), present: true }];
        x.entree.send(Nouvelle::Appareils(l)).unwrap();
        x.entree.send(Nouvelle::Ouverte(y.nom.into())).unwrap();
    }
    echanger(a, b);
}

fn couper(a: &mut Poste, b: &mut Poste) {
    a.entree.send(Nouvelle::Fermee(b.nom.into())).unwrap();
    b.entree.send(Nouvelle::Fermee(a.nom.into())).unwrap();
    echanger(a, b);
}

const W: Reseau = Reseau::WhatsApp;
const L: Reseau = Reseau::Lazarus;

fn deux() -> (Poste, Poste) {
    (Poste::new("pc").relier(W, "33612345678"), Poste::new("tel").relier(W, "33612345678"))
}

#[test]
fn historique_dans_les_deux_sens_puis_en_direct() {
    let (mut a, mut b) = deux();
    let l: Vec<_> = (0..1000).map(|i| Evenement::Message { msg: msg(W, "x", &format!("{i:04}"), 1000 + i), nouveau: false }).collect();
    l.into_iter().for_each(|e| a.h.emetteur(W).emettre(e));
    a.passer();
    b.recevoir(W, "y", "z", 5);
    b.rel.nouveaux.clear();
    joindre(&mut a, &mut b);
    assert_eq!((b.ids(W, "x").len(), a.ids(W, "x").len()), (1000, 1000));
    assert_eq!(a.ids(W, "y"), ["z"]);
    // L'historique ne sonne pas.
    assert!(b.rel.nouveaux.is_empty());

    // Un message en direct arrive par l'autre appareil avant le réseau : prévenu une fois, compté une fois.
    let m = msg(W, "x", "neuf", maintenant());
    a.h.emetteur(W).emettre(Evenement::Message { msg: m.clone(), nouveau: true });
    echanger(&mut a, &mut b);
    b.h.emetteur(W).emettre(Evenement::Message { msg: m, nouveau: true });
    echanger(&mut a, &mut b);
    assert_eq!(b.rel.nouveaux.len(), 1);
    let c = b.h.conversations().unwrap().into_iter().find(|c| c.cle.id == "x").unwrap();
    assert_eq!(c.non_lus, 1);
    assert_eq!(echanger(&mut a, &mut b), 0);
}

#[test]
fn reprise_sans_tout_renvoyer() {
    let (mut a, mut b) = deux();
    a.recevoir(W, "x", "1", 1);
    joindre(&mut a, &mut b);
    couper(&mut a, &mut b);
    a.recevoir(W, "x", "2", 2);
    // Effacé ici pendant la coupure, sans le dire : il ne doit pas revenir, preuve qu'on ne reprend pas de zéro.
    b.h.base().cx.execute("DELETE FROM messages WHERE id='1'", []).unwrap();
    joindre(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["2"]);
}

#[test]
fn autre_numero_rien_ne_passe() {
    let mut a = Poste::new("pc").relier(W, "33612345678");
    let mut b = Poste::new("tel").relier(W, "33700000000");
    a.recevoir(W, "x", "1", 1);
    joindre(&mut a, &mut b);
    assert!(b.ids(W, "x").is_empty());
    // Le même numéro ensuite : tout arrive.
    b.h.emetteur(W).emettre(Evenement::Identite { nom: "Moi".into(), numero: "33612345678".into() });
    echanger(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["1"]);
}

#[test]
fn suppression_propagee_mais_pas_la_deconnexion() {
    let (mut a, mut b) = deux();
    for id in ["1", "2"] {
        a.recevoir(W, "x", id, 1);
    }
    joindre(&mut a, &mut b);
    a.h.emetteur(W).emettre(Evenement::Supprime { conv: Some("x".into()), id: "1".into() });
    echanger(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["2"]);
    b.h.deconnecter(W).unwrap();
    b.h.emetteur(W).etat(EtatConnexion::Absent);
    echanger(&mut a, &mut b);
    assert_eq!((a.ids(W, "x").len(), b.ids(W, "x").len()), (1, 0));
    // Relié à nouveau : tout revient, sauf le message supprimé.
    b.h.emetteur(W).emettre(Evenement::Identite { nom: "Moi".into(), numero: "33612345678".into() });
    echanger(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["2"]);
}

#[test]
fn session_instagram_confiee_une_fois() {
    let (mut a, mut b) = deux();
    a.session.lock().unwrap().push("cookies".into());
    a.h.emetteur(Reseau::Instagram).etat(EtatConnexion::Connecte { compte: "moi".into() });
    a.passer();
    joindre(&mut a, &mut b);
    assert_eq!(*b.session.lock().unwrap(), ["cookies"]);
    assert_eq!(b.commandes(), [Commande::Connecter]);
    // Déconnecté exprès : ne pas la reprendre.
    b.h.deconnecter(Reseau::Instagram).unwrap();
    b.session.lock().unwrap().clear();
    couper(&mut a, &mut b);
    joindre(&mut a, &mut b);
    assert!(b.session.lock().unwrap().is_empty());
}

#[test]
fn invite_passe_par_celui_qui_a_les_cles() {
    let mut a = Poste::new("pc").compte_lazarus();
    let mut b = Poste::new("tel");
    a.h.emetteur(L).emettre(Evenement::Ticket("lazarus1:x".into()));
    let sql = "INSERT INTO contacts(id,nom,etat,verifie,securite) VALUES('c','Alix',1,0,'123')";
    a.h.base().cx.execute(sql, []).unwrap();
    a.recevoir(L, "c", "1", maintenant());
    joindre(&mut a, &mut b);
    assert!(b.h.invite() && !a.h.invite());
    assert_eq!(b.h.etat(L), EtatConnexion::Connecte { compte: "par pc".into() });
    assert_eq!(b.h.ticket(), Some("lazarus1:x"));
    assert_eq!((b.ids(L, "c"), b.rel.nouveaux.len()), (vec!["1".to_string()], 1));
    assert_eq!(b.h.base().contact("c").unwrap().unwrap().securite, "123");
    a.commandes();

    // Écrit hors ligne : part à la reconnexion, une seule fois, avec son fichier.
    couper(&mut a, &mut b);
    assert!(matches!(b.h.etat(L), EtatConnexion::HorsLigne(_)));
    let c = IdConv::new(L, "c");
    let f = b.h.medias().ranger(L, b"image").unwrap();
    let k = Media { genre: Genre::Image, largeur: 1, hauteur: 1, reference: String::new(), fichier: Some(f) };
    b.h.envoyer_media(&c, "salut", Some(k)).unwrap();
    joindre(&mut a, &mut b);
    let l = a.commandes();
    let [Commande::Envoyer { conv, texte, local, media }] = &l[..] else { panic!("{} commandes", l.len()) };
    assert_eq!((conv.as_str(), texte.as_str()), ("c", "salut"));
    assert_eq!(a.h.medias().lire(media.as_ref().unwrap().fichier.as_ref().unwrap()).unwrap(), b"image");
    // L'accusé revient sur le même message, sans doublon.
    a.h.emetteur(L).emettre(Evenement::Accuse { conv: "c".into(), local: local.clone(), distant: None, etat: Etat::Lu });
    echanger(&mut a, &mut b);
    assert_eq!(b.h.base().message(&c, local).unwrap().unwrap().etat, Etat::Lu);
    assert_eq!((a.ids(L, "c").len(), b.ids(L, "c").len()), (2, 2));

    // Une image reçue là-bas se charge ici, comme le demande l'interface une fois prévenue que le compte est relié.
    assert!(b.rel.etats.contains(&L));
    let mut m = msg(L, "c", "photo", maintenant());
    m.media = Some(Media { genre: Genre::Image, largeur: 1, hauteur: 1, reference: String::new(), fichier: None });
    a.h.emetteur(L).emettre(Evenement::Message { msg: m.clone(), nouveau: true });
    let f = a.h.medias().ranger(L, b"photo").unwrap();
    a.h.emetteur(L).emettre(Evenement::MediaPret { conv: "c".into(), id: "photo".into(), fichier: f });
    echanger(&mut a, &mut b);
    b.h.commander(L, Commande::ChargerMedia { conv: "c".into(), id: "photo".into(), media: m.media.unwrap() });
    echanger(&mut a, &mut b);
    let f = b.h.base().message(&c, "photo").unwrap().unwrap().media.unwrap().fichier.unwrap();
    assert_eq!(b.h.medias().lire(&f).unwrap(), b"photo");
    b.h.base().retirer(L, Some("c"), "photo").unwrap();

    // Lu et vérifié ici : l'autre le sait.
    b.h.lire(&c).unwrap();
    b.h.verifier_contact("c", true).unwrap();
    echanger(&mut a, &mut b);
    assert!(a.h.base().contact("c").unwrap().unwrap().verifie);
    assert_eq!(a.h.conversations().unwrap()[0].non_lus, 0);

    // Le compte fermé là-bas disparaît ici, et rien d'autre.
    a.h.base().cx.execute("DELETE FROM lz_compte", []).unwrap();
    a.h.emetteur(L).etat(EtatConnexion::Absent);
    echanger(&mut a, &mut b);
    assert!(!b.h.invite() && b.ids(L, "c").is_empty());
}

#[test]
fn deux_comptes_lazarus_restent_separes() {
    let mut a = Poste::new("pc").compte_lazarus();
    let mut b = Poste::new("tel").compte_lazarus();
    a.recevoir(L, "c", "1", 1);
    joindre(&mut a, &mut b);
    assert!(!a.h.invite() && !b.h.invite() && b.ids(L, "c").is_empty());
}

#[test]
fn deux_comptes_lazarus_n_en_font_plus_qu_un() {
    let mut a = Poste::new("pc").compte_lazarus().relier(L, "a");
    let mut b = Poste::new("tel").compte_lazarus().relier(L, "b");
    a.recevoir(L, "c", "1", 1);
    b.recevoir(L, "c", "perdu", 1);
    joindre(&mut a, &mut b);
    assert_eq!((a.h.double_compte(), b.h.double_compte()), (Some("tel"), Some("pc")));
    b.h.adopter_compte().unwrap();
    assert!(matches!(b.commandes()[..], [Commande::Deconnecter]));
    // Clés effacées, fermeture pas encore annoncée : trop tôt.
    b.h.base().cx.execute("DELETE FROM lz_compte", []).unwrap();
    echanger(&mut a, &mut b);
    assert!(!b.h.invite());
    b.h.emetteur(L).etat(EtatConnexion::Absent);
    echanger(&mut a, &mut b);
    assert!(b.h.invite() && !a.h.invite());
    assert_eq!((b.ids(L, "c"), a.ids(L, "c")), (vec!["1".to_string()], vec!["1".to_string()]));
    assert_eq!((a.h.double_compte(), b.h.double_compte()), (None, None));
}

#[test]
fn appareil_inconnu_ou_sujet_non_demande() {
    let (mut a, mut b) = deux();
    joindre(&mut a, &mut b);
    let lot = |sujet: &str| {
        let articles = vec![Article::Mort { conv: "x".into(), id: "1".into() }];
        serde_json::to_string(&Envoi::Lot { sujet: sujet.into(), articles, jusqua: 9, fini: true }).unwrap()
    };
    a.recevoir(W, "x", "1", 1);
    a.recevoir(L, "x", "1", 1);
    for (pair, sujet) in [("intrus", "whatsapp"), ("tel", "lazarus")] {
        a.entree.send(Nouvelle::Recu { pair: pair.into(), texte: lot(sujet), blob: vec![] }).unwrap();
    }
    a.entree.send(Nouvelle::Recu { pair: "tel".into(), texte: "{pas du json".into(), blob: vec![] }).unwrap();
    a.passer();
    assert_eq!((a.ids(W, "x").len(), a.ids(L, "x").len()), (1, 1));
}

#[test]
fn image_demandee_a_l_autre_appareil() {
    let (mut a, mut b) = deux();
    let mut m = msg(W, "x", "1", 1);
    m.media = Some(Media { genre: Genre::Image, largeur: 2, hauteur: 2, reference: "r".into(), fichier: None });
    a.h.emetteur(W).emettre(Evenement::Message { msg: m, nouveau: false });
    a.passer();
    let c = IdConv::new(W, "x");
    joindre(&mut a, &mut b);
    let echec = |b: &Poste| b.h.emetteur(W).emettre(Evenement::MediaEchec { conv: "x".into(), id: "1".into() });
    // L'autre ne l'a pas non plus : l'échec se voit.
    echec(&b);
    echanger(&mut a, &mut b);
    assert_eq!(std::mem::take(&mut b.rel.medias_echec), [(c.clone(), "1".to_string())]);
    let f = a.h.medias().ranger(W, b"octets").unwrap();
    a.h.base().media_pret(&c, "1", &f).unwrap();
    echec(&b);
    echanger(&mut a, &mut b);
    let f = b.h.base().message(&c, "1").unwrap().unwrap().media.unwrap().fichier.unwrap();
    assert_eq!(b.h.medias().lire(&f).unwrap(), b"octets");
    assert!(b.rel.medias_echec.is_empty());
}

#[test]
fn regroupements_et_brouillons() {
    let (mut a, mut b) = deux();
    for p in [&mut a, &mut b] {
        p.recevoir(W, "x", "1", 1);
        p.recevoir(Reseau::Telegram, "t", "1", 1);
    }
    let (x, t, i) = (IdConv::new(W, "x"), IdConv::new(Reseau::Telegram, "t"), IdConv::new(Reseau::Instagram, "i"));
    // Instagram n'est connu que d'ici : sa place dans le groupe survit à ce que dit l'autre appareil.
    b.recevoir(Reseau::Instagram, "i", "1", 1);
    b.h.base().regrouper(&x, &i).unwrap();
    joindre(&mut a, &mut b);
    std::thread::sleep(std::time::Duration::from_millis(5));
    a.h.base().cx.execute("DELETE FROM personnes WHERE reseau='instagram'", []).unwrap();
    a.h.base().regrouper(&x, &t).unwrap();
    a.h.base().garder_brouillon(&x, "à finir").unwrap();
    echanger(&mut a, &mut b);
    let l = b.h.base().personnes().unwrap();
    assert_eq!(l.iter().map(|p| p.comptes.len()).collect::<Vec<_>>(), [3]);
    assert_eq!(b.h.base().brouillon(&x).unwrap(), "à finir");
}

#[test]
fn demande_par_whatsapp() {
    let (mut a, mut b) = deux();
    b.h.chercher_appareils(true);
    assert!(matches!(b.sortie.lock().unwrap().pop(), Some(Ordre::Proposer)));
    let t = TicketAppareil { adresse: "ici".into(), secret: "s".into(), nom: "Téléphone".into(), date: maintenant() };
    b.entree.send(Nouvelle::Ticket(t.clone(), "123456".into())).unwrap();
    b.passer();
    let l = b.commandes();
    let [Commande::Envoyer { conv, texte, local, .. }] = &l[..] else { panic!() };
    assert_eq!(conv, "33612345678@s.whatsapp.net");
    // Le code ne voyage pas avec la demande : il se lit sur l'écran.
    assert!(!texte.contains("123456") && b.h.ma_demande().is_some_and(|d| d.1 == "123456" && d.2));
    b.h.emetteur(W).emettre(Evenement::Accuse { conv: conv.clone(), local: local.clone(), distant: Some("M1".into()), etat: Etat::Envoye });

    // Le même texte venu de quelqu'un d'autre n'est qu'un message.
    let mut m = msg(W, conv, "M1", 1);
    m.texte.clone_from(texte);
    a.h.emetteur(W).emettre(Evenement::Message { msg: m.clone(), nouveau: true });
    a.passer();
    assert_eq!(a.h.demande_de_liaison(), None);
    m.moi = true;
    for p in [&mut a, &mut b] {
        p.h.emetteur(W).emettre(Evenement::Message { msg: m.clone(), nouveau: true });
        p.passer();
    }
    assert_eq!((a.h.demande_de_liaison(), b.h.demande_de_liaison()), (Some("Téléphone"), None));
    assert!(b.ids(W, conv).is_empty());
    a.h.repondre_demande(Some("123 456"));
    assert!(matches!(a.sortie.lock().unwrap().pop(), Some(Ordre::Lier(x, c)) if x == t && c == "123456"));

    // Relié : la demande s'efface de WhatsApp.
    b.entree.send(Nouvelle::Lie("pc".into())).unwrap();
    b.passer();
    assert_eq!(b.commandes(), [Commande::Supprimer { conv: conv.clone(), id: "M1".into() }]);
    assert!(b.h.ma_demande().is_none() && b.rel.synchro.len() == 1);
    assert!(TicketAppareil::lire(&TicketAppareil { date: 5, ..t }.ecrire()).is_none());
}

#[test]
fn base_refaite_reprend_de_zero() {
    let (mut a, mut b) = deux();
    a.recevoir(W, "x", "1", 1);
    joindre(&mut a, &mut b);
    couper(&mut a, &mut b);
    assert_ne!(b.reglage("synchro/pc/whatsapp"), "");
    let mut a = Poste::new("pc").relier(W, "33612345678");
    a.recevoir(W, "x", "2", 2);
    joindre(&mut a, &mut b);
    assert_eq!(b.ids(W, "x"), ["1", "2"]);
    assert_eq!(a.ids(W, "x"), ["1", "2"]);
}
