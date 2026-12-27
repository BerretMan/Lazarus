//! Échanges entre coffres, avec un faux relais en mémoire qui peut perdre, mélanger, répéter ou mentir.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_chiffre::coffre::{Action, Coffre, Erreur, Paquet, Quoi, Recu};
use lazarus_chiffre::piece::Piece;
use lazarus_core::appel::{Offre, Signal};
use lazarus_core::base::{self, Base, EtatContact};
use lazarus_core::modele::{Etat, Genre, IdConv, Media, Message, Reseau};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::PathBuf;

struct Pers {
    c: Coffre,
    cles: Value,
    fichier: PathBuf,
}

impl Drop for Pers {
    fn drop(&mut self) {
        for s in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{s}", self.fichier.display()));
        }
    }
}

fn pers(nom: &str, n: u8) -> Pers {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    let fichier = std::env::temp_dir().join(format!("lazarus-coffre-{:x}.db", u64::from_ne_bytes(b)));
    let mut c = Coffre::ouvrir(&fichier).unwrap();
    let cles = c.creer(nom, "https://relais.example").unwrap();
    c.inscrit(&format!("{n:032x}")).unwrap();
    Pers { c, cles, fichier }
}

impl Pers {
    fn ticket(&self) -> String {
        self.c.ticket().unwrap().ecrire()
    }

    fn id(&self) -> String {
        self.c.ticket().unwrap().empreinte.iter().map(|x| format!("{x:02x}")).collect()
    }

    /// Ce que le relais rend à qui demande des clés : une à usage unique tant qu'il en reste.
    fn paquet(&mut self) -> Value {
        let mut prendre = |k: &str| self.cles[k].as_array_mut().unwrap().pop();
        let (unique, kyber) = (prendre("uniques"), prendre("kyber_uniques"));
        json!({
            "identite": self.cles["identite"], "enregistrement": self.cles["enregistrement"], "signee": self.cles["signee"],
            "unique": unique, "kyber": kyber.unwrap_or(self.cles["kyber"].clone()),
        })
    }

    fn ecrire(&mut self, a: &mut Pers, texte: &str) -> Vec<u8> {
        self.envoyer(a, Quoi::Texte(texte), None);
        self.sortir()
    }

    /// Met en file, avec les clés de `a` s'il le faut.
    fn envoyer(&mut self, a: &mut Pers, quoi: Quoi<'_>, local: Option<&str>) -> bool {
        match self.c.chiffrer(&a.id(), quoi, local, None) {
            Err(Erreur::SansSession) => {
                let p: Paquet = serde_json::from_value(a.paquet()).unwrap();
                self.c.chiffrer(&a.id(), quoi, local, Some(&p)).unwrap()
            }
            r => r.unwrap(),
        }
    }

    /// Le fichier en attente est réputé déposé.
    fn deposer(&mut self) {
        let d = self.c.prochain_depot(&HashSet::new()).unwrap().expect("un fichier à déposer");
        self.c.fichier_depose(d.n).unwrap();
    }

    fn messages(&self, de: &str) -> Vec<Message> {
        self.base().messages(&IdConv::new(Reseau::Lazarus, de), 99).unwrap()
    }

    /// Comme l'appli : le message est en base avant d'être confié au connecteur.
    fn noter(&self, a: &str, local: &str, texte: &str, media: Option<Media>) {
        let m = Message {
            conv: IdConv::new(Reseau::Lazarus, a),
            id: local.into(),
            auteur: String::new(),
            moi: true,
            texte: texte.into(),
            date: 1,
            etat: Etat::EnCours,
            media,
        };
        base::enregistrer_message(&self.base().cx, &m, false).unwrap();
    }

    fn sortir(&mut self) -> Vec<u8> {
        let mut l = self.c.envois().unwrap();
        assert_eq!(l.len(), 1);
        self.c.retirer(l[0].n, Etat::Envoye).unwrap();
        B64.decode(l.remove(0).corps).unwrap()
    }

    fn lire(&mut self, e: &[u8]) -> String {
        match self.c.recevoir(e).unwrap() {
            Recu::Message(m) => m.texte,
            r => panic!("{r:?}"),
        }
    }

    fn base(&self) -> Base {
        Base::ouvrir(&self.fichier).unwrap()
    }

    fn textes(&self, de: &str) -> Vec<String> {
        self.base().messages(&IdConv::new(Reseau::Lazarus, de), 99).unwrap().into_iter().map(|m| m.texte).collect()
    }

    /// Simule un arrêt brutal puis un redémarrage.
    fn relancer(&mut self) {
        self.c = Coffre::ouvrir(&self.fichier).unwrap();
    }
}

fn amis() -> (Pers, Pers) {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    a.c.ajouter(&b.ticket()).unwrap();
    let e = a.ecrire(&mut b, "bonjour");
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Demande("Alice".into()));
    b.c.accepter(&a.id()).unwrap();
    let r = b.ecrire(&mut a, "salut");
    assert_eq!(a.lire(&r), "salut");
    (a, b)
}

#[test]
fn demande_acceptation_echange_et_numero_de_securite() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    a.c.ajouter(&b.ticket()).unwrap();
    let e = a.ecrire(&mut b, "secret-alice");
    // Rien de lisible pour le relais : ni le texte, ni le nom, ni l'adresse de l'expéditeur.
    for motif in [&b"secret"[..], b"Alice", a.id().as_bytes(), a.ticket().as_bytes()] {
        assert!(!e.windows(motif.len()).any(|w| w == motif));
    }
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Demande("Alice".into()));
    assert_eq!(b.textes(&a.id()), ["secret-alice"]);
    // Pas de réponse possible avant d'avoir accepté.
    assert!(matches!(b.c.chiffrer(&a.id(), Quoi::Texte("x"), None, None), Err(Erreur::Refus(_))));
    assert_eq!(b.base().contact(&a.id()).unwrap().unwrap().etat, EtatContact::Demande);
    b.c.accepter(&a.id()).unwrap();
    let r = b.ecrire(&mut a, "retour");
    assert_eq!(a.lire(&r), "retour");
    let (na, nb) = (a.base().contact(&b.id()).unwrap().unwrap().securite, b.base().contact(&a.id()).unwrap().unwrap().securite);
    assert_eq!(na, nb);
    assert!(na.len() == 60 && na.bytes().all(|x| x.is_ascii_digit()));
}

#[test]
fn desordre_perte_doublon_et_redemarrages() {
    let (mut a, mut b) = amis();
    let l: Vec<_> = (0..6).map(|i| a.ecrire(&mut b, &format!("m{i}"))).collect();
    for i in [5, 0, 3, 1] {
        b.relancer();
        assert_eq!(b.lire(&l[i]), format!("m{i}")); // 2 et 4 se font attendre
        assert_eq!(b.c.recevoir(&l[i]).unwrap(), Recu::Rien, "doublon");
    }
    a.relancer();
    let r = b.ecrire(&mut a, "ok");
    assert_eq!(a.lire(&r), "ok");
    let e = a.ecrire(&mut b, "suite");
    assert_eq!(b.lire(&e), "suite");
    assert_eq!(b.lire(&l[2]), "m2", "retardataire d'une chaîne précédente");
}

#[test]
fn enveloppe_abimee_sans_effet() {
    let (mut a, mut b) = amis();
    let e = a.ecrire(&mut b, "intact");
    for i in [0, 1, 40, e.len() / 2, e.len() - 1] {
        let mut x = e.clone();
        x[i] ^= 0x80; // octet 0 : version majeure (libsignal ignore la mineure, dans les bits bas)
        assert!(matches!(b.c.recevoir(&x), Err(Erreur::Refus(_))), "octet {i}");
    }
    assert!(b.c.recevoir(&[]).is_err() && b.c.recevoir(&e[..e.len() - 1]).is_err());
    assert_eq!(b.lire(&e), "intact");
}

#[test]
fn relais_menteur_refuse() {
    let (mut a, mut b, mut m) = (pers("Alice", 1), pers("Bob", 2), pers("Mallory", 3));
    a.c.ajouter(&b.ticket()).unwrap();
    // Clés entières d'une autre personne.
    let p: Paquet = serde_json::from_value(m.paquet()).unwrap();
    assert!(matches!(a.c.chiffrer(&b.id(), Quoi::Texte("x"), None, Some(&p)), Err(Erreur::Refus(_))));
    // Bonne identité, mais clé signée ou clé Kyber remplacée.
    for k in ["signee", "kyber"] {
        let mut p = b.paquet();
        p[k] = m.paquet()[k].clone();
        let p: Paquet = serde_json::from_value(p).unwrap();
        assert!(matches!(a.c.chiffrer(&b.id(), Quoi::Texte("x"), None, Some(&p)), Err(Erreur::Refus(_))), "{k}");
    }
    assert!(a.c.envois().unwrap().is_empty());
}

#[test]
fn cles_uniques_epuisees_et_rejeu_refuse() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    b.cles["uniques"] = json!([]);
    b.cles["kyber_uniques"] = json!([]);
    a.c.ajouter(&b.ticket()).unwrap();
    let e = a.ecrire(&mut b, "dernier recours");
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Demande("Alice".into()));
    // Rejeu du tout premier message : aucun doublon, aucune nouvelle session.
    assert!(!matches!(b.c.recevoir(&e), Ok(Recu::Message(_) | Recu::Demande(_))));
    assert_eq!(b.textes(&a.id()).len(), 1);
}

#[test]
fn les_deux_ecrivent_en_meme_temps() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    a.c.ajouter(&b.ticket()).unwrap();
    b.c.ajouter(&a.ticket()).unwrap();
    let (x, y) = (a.ecrire(&mut b, "de alice"), b.ecrire(&mut a, "de bob"));
    assert_eq!((b.lire(&x), a.lire(&y)), ("de alice".into(), "de bob".into()));
    for i in 0..4 {
        let e = a.ecrire(&mut b, &format!("a{i}"));
        assert_eq!(b.lire(&e), format!("a{i}"));
        let e = b.ecrire(&mut a, &format!("b{i}"));
        assert_eq!(a.lire(&e), format!("b{i}"));
    }
}

#[test]
fn blocage_et_file_sans_doublon() {
    let (mut a, mut b) = amis();
    // Renvoi du même message local : une seule enveloppe.
    for _ in 0..2 {
        a.c.chiffrer(&b.id(), Quoi::Texte("une fois"), Some("local:abc"), None).unwrap();
    }
    a.relancer();
    let e = a.sortir();
    b.c.bloquer(&a.id()).unwrap();
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Rien);
    assert!(b.textes(&a.id()).is_empty() && b.base().conversations().unwrap().is_empty());
    assert!(matches!(b.c.chiffrer(&a.id(), Quoi::Texte("x"), None, None), Err(Erreur::Refus(_))));
}

#[test]
fn renouvellement_des_cles() {
    let (mut a, mut b) = amis();
    b.c.renouvele().unwrap();
    assert!(b.c.renouveler(60, 60).unwrap().is_none());
    let v = b.c.renouveler(3, 60).unwrap().unwrap();
    assert_eq!((v["uniques"].as_array().unwrap().len(), v["kyber_uniques"].as_array().unwrap().len()), (57, 0));
    // Les anciennes clés signées marchent encore, les nouvelles aussi.
    let mut c = pers("Carole", 3);
    for (k, x) in v.as_object().unwrap() {
        b.cles[k] = x.clone();
    }
    c.c.ajouter(&b.ticket()).unwrap();
    let e = c.ecrire(&mut b, "nouvelle clé");
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Demande("Carole".into()));
    let e = a.ecrire(&mut b, "toujours là");
    assert_eq!(b.lire(&e), "toujours là");
}

#[test]
fn message_trop_long_refuse() {
    let (mut a, b) = amis();
    assert!(matches!(a.c.chiffrer(&b.id(), Quoi::Texte(&"x".repeat(70_000)), None, None), Err(Erreur::Refus(_))));
}

fn image(fichier: &str) -> Media {
    Media { genre: Genre::Image, largeur: 4, hauteur: 3, reference: String::new(), fichier: Some(fichier.into()) }
}

#[test]
fn image_jointe_attend_son_fichier_et_son_acceptation() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    a.c.ajouter(&b.ticket()).unwrap();
    let piece = Piece::preparer(b"octets de l'image").unwrap();
    let media = image("lazarus/x");
    a.noter(&b.id(), "local:abc", "ma photo", Some(media.clone()));
    let quoi = Quoi::Fichier { legende: "ma photo", media: &media, piece: &piece };
    assert!(a.envoyer(&mut b, quoi, Some("local:abc")));
    assert!(!a.envoyer(&mut b, quoi, Some("local:abc")), "une seule fois");
    // L'enveloppe ne part pas avant son fichier ; l'avancement survit à un arrêt.
    assert!(a.c.envois().unwrap().is_empty());
    let n = a.c.prochain_depot(&HashSet::new()).unwrap().unwrap().n;
    assert!(a.c.morceau_depose(n, 7).unwrap());
    a.relancer();
    let d = a.c.prochain_depot(&HashSet::new()).unwrap().unwrap();
    assert!((d.faits, d.fichier.as_str()) == (7, "lazarus/x") && d.piece == piece);
    assert!(a.c.prochain_depot(&HashSet::from([d.adresse.relais])).unwrap().is_none());
    a.c.fichier_depose(n).unwrap();
    let e = a.sortir();
    assert_eq!(a.messages(&b.id())[0].etat, Etat::Envoye);
    assert!(!a.envoyer(&mut b, quoi, Some("local:abc")), "déjà envoyé");

    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Demande("Alice".into()));
    let m = b.messages(&a.id()).remove(0);
    let k = m.media.unwrap();
    assert_eq!((m.texte.as_str(), k.genre, k.largeur, k.hauteur, &k.fichier), ("ma photo", Genre::Image, 4, 3, &None));
    // Rien à télécharger tant que l'inconnu n'est pas accepté.
    assert!(b.c.media_a_charger(&a.id(), &m.id).unwrap().is_none());
    b.c.accepter(&a.id()).unwrap();
    assert!(b.c.media_a_charger(&a.id(), &m.id).unwrap() == Some(piece.clone()));
    assert!(b.c.media_charge(&a.id(), &m.id, &piece, "lazarus/y").unwrap());
    assert!(!b.c.media_charge(&a.id(), &m.id, &piece, "lazarus/z").unwrap());
    let k = b.messages(&a.id()).remove(0).media.unwrap();
    assert_eq!((k.fichier.as_deref(), k.reference.as_str()), (Some("lazarus/y"), ""), "clé oubliée une fois le fichier reçu");
    assert_eq!(b.c.effacements().unwrap(), std::slice::from_ref(&piece.id));
}

#[test]
fn bloquer_efface_les_fichiers() {
    let (mut a, mut b) = amis();
    let pieces: Vec<_> = (0..3).map(|i| Piece::preparer(&[i]).unwrap()).collect();
    let media = image("lazarus/x");
    for p in &pieces[..2] {
        a.envoyer(&mut b, Quoi::Fichier { legende: "", media: &media, piece: p }, None);
        a.deposer();
        let e = a.sortir();
        assert_eq!(b.lire(&e), "");
    }
    a.envoyer(&mut b, Quoi::Photo { version: "v", photo: Some(("lazarus/p", &pieces[2])) }, None);
    a.deposer();
    let e = a.sortir();
    b.c.recevoir(&e).unwrap();
    // Une image déjà téléchargée, une autre et la photo de profil encore sur le relais, un envoi en route vers le contact.
    let id = b.messages(&a.id()).into_iter().find(|m| m.media.as_ref().is_some_and(|k| k.reference.contains(&pieces[0].id))).unwrap().id;
    assert!(b.c.media_charge(&a.id(), &id, &pieces[0], "lazarus/recu").unwrap());
    let neuve = Piece::preparer(b"z").unwrap();
    b.envoyer(&mut a, Quoi::Fichier { legende: "", media: &media, piece: &neuve }, None);
    assert_eq!(b.c.bloquer(&a.id()).unwrap(), ["lazarus/recu"]);
    let mut voulu: Vec<_> = pieces.iter().map(|p| p.id.clone()).collect();
    voulu.sort();
    assert_eq!(b.c.effacements().unwrap(), voulu);
    assert!(b.c.prochain_depot(&HashSet::new()).unwrap().is_none() && b.c.envois().unwrap().is_empty());
    assert!(b.c.photos_a_charger().unwrap().is_empty());
}

#[test]
fn photo_de_profil_aux_seuls_contacts_acceptes() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    let (p1, p2) = (Piece::preparer(b"une").unwrap(), Piece::preparer(b"deux").unwrap());
    a.c.ajouter(&b.ticket()).unwrap();
    b.c.changer_photo(Some(("lazarus/b", "vb"))).unwrap();
    a.c.changer_photo(Some(("lazarus/1", "v1"))).unwrap();
    assert_eq!(a.c.contacts_sans_ma_photo().unwrap(), [b.id()]);
    a.envoyer(&mut b, Quoi::Photo { version: "v1", photo: Some(("lazarus/1", &p1)) }, None);
    assert!(a.c.contacts_sans_ma_photo().unwrap().is_empty(), "une fois suffit");
    a.deposer();
    let e = a.sortir();
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Demande("Alice".into()));
    // Bob n'a rien accepté : il ne télécharge rien et n'envoie pas la sienne.
    assert!(b.c.photos_a_charger().unwrap().is_empty() && b.c.contacts_sans_ma_photo().unwrap().is_empty());
    assert!(matches!(b.c.chiffrer(&a.id(), Quoi::Photo { version: "vb", photo: None }, None, None), Err(Erreur::Refus(_))));
    b.c.accepter(&a.id()).unwrap();
    assert_eq!(b.c.contacts_sans_ma_photo().unwrap(), [a.id()]);
    assert!(b.c.photos_a_charger().unwrap() == [(a.id(), p1.clone())]);
    assert_eq!(b.c.photo_chargee(&a.id(), &p1, Some("lazarus/r1")).unwrap(), None);
    assert_eq!(b.base().conversations().unwrap()[0].avatar.as_deref(), Some("lazarus/r1"));
    // Téléchargement terminé trop tard : le fichier est rendu, la photo en place ne bouge pas.
    assert_eq!(b.c.photo_chargee(&a.id(), &p2, Some("lazarus/r2")).unwrap().as_deref(), Some("lazarus/r2"));

    // Une photo remplacée avant d'être partie ne part plus, puis le retrait arrive chez Bob.
    a.c.changer_photo(Some(("lazarus/2", "v2"))).unwrap();
    a.envoyer(&mut b, Quoi::Photo { version: "v2", photo: Some(("lazarus/2", &p2)) }, None);
    a.c.changer_photo(None).unwrap();
    assert!(a.c.prochain_depot(&HashSet::new()).unwrap().is_none() && a.c.envois().unwrap().is_empty());
    assert_eq!(a.c.contacts_sans_ma_photo().unwrap(), [b.id()]);
    a.envoyer(&mut b, Quoi::Photo { version: "", photo: None }, None);
    let r = a.sortir();
    assert_eq!(b.c.recevoir(&r).unwrap(), Recu::SansPhoto(Some("lazarus/r1".into())));
    assert_eq!(b.base().conversations().unwrap()[0].avatar, None);
}

#[test]
fn accuses_de_lecture() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    a.c.ajouter(&b.ticket()).unwrap();
    let mut l = vec![];
    for i in 0..2 {
        let (local, t) = (format!("local:{i}"), format!("m{i}"));
        a.noter(&b.id(), &local, &t, None);
        a.envoyer(&mut b, Quoi::Texte(&t), Some(&local));
        l.push(a.sortir());
    }
    b.c.recevoir(&l[0]).unwrap();
    let lire = |p: &Pers, c: &str| p.base().marquer_lu(&IdConv::new(Reseau::Lazarus, c)).unwrap();
    // Lu, mais l'inconnu n'est pas accepté : aucun accusé possible.
    lire(&b, &a.id());
    assert!(b.c.lus_a_accuser().unwrap().is_empty());
    assert!(matches!(b.c.chiffrer(&a.id(), Quoi::Lus, None, None), Err(Erreur::Refus(_))));
    b.c.accepter(&a.id()).unwrap();
    assert_eq!(b.c.lus_a_accuser().unwrap(), [a.id()]);
    // Un message arrivé depuis, pas encore vu : on n'accuse rien trop tôt.
    b.lire(&l[1]);
    assert!(!b.envoyer(&mut a, Quoi::Lus, None));
    lire(&b, &a.id());
    assert!(b.envoyer(&mut a, Quoi::Lus, None));
    assert!(!b.envoyer(&mut a, Quoi::Lus, None), "accusé une seule fois");
    let e = b.sortir();
    assert_eq!(a.c.recevoir(&e).unwrap(), Recu::Rien);
    assert!(a.messages(&b.id()).iter().all(|m| m.etat == Etat::Lu));
}

#[test]
fn message_jamais_mis_en_file_repris() {
    let (mut a, mut b) = amis();
    a.noter(&b.id(), "local:f00", "oublié", Some(image("lazarus/x")));
    a.relancer();
    let o = a.c.orphelins().unwrap().remove(0);
    assert_eq!((o.contact, o.texte.as_str(), o.media), (b.id(), "oublié", Some(image("lazarus/x"))));
    a.envoyer(&mut b, Quoi::Texte("oublié"), Some("local:f00"));
    assert!(a.c.orphelins().unwrap().is_empty());
}

/// Base créée par la première version, avec un message texte encore en file.
#[test]
fn base_de_la_premiere_version() {
    let (mut a, mut b) = amis();
    a.envoyer(&mut b, Quoi::Texte("d'avant"), None);
    a.base()
        .cx
        .execute_batch(
            "ALTER TABLE lz_envois DROP COLUMN genre; DROP TABLE lz_pieces; DROP TABLE lz_photo;
             DROP TABLE lz_photos_envoyees; DROP TABLE lz_photos_recues; DROP TABLE lz_effacements;
             DROP TABLE lz_retraits; DROP TABLE lz_rangs; DROP TABLE lz_gestes_envoyes; DROP TABLE lz_gestes_recus;",
        )
        .unwrap();
    a.relancer();
    let e = a.sortir();
    assert_eq!(b.lire(&e), "d'avant");
    a.c.changer_photo(Some(("lazarus/1", "v1"))).unwrap();
    assert_eq!(a.c.contacts_sans_ma_photo().unwrap(), [b.id()]);
}

impl Pers {
    fn geste(&mut self, a: &mut Pers, message: &str, action: Action<'_>) -> Vec<u8> {
        assert!(self.envoyer(a, Quoi::Geste { message, action }, None));
        self.sortir()
    }

    /// Écrit un message connu de sa propre base, comme l'appli.
    fn dire(&mut self, a: &mut Pers, id: &str, texte: &str) -> Vec<u8> {
        let local = format!("local:{id}");
        self.noter(&a.id(), &local, texte, None);
        self.envoyer(a, Quoi::Texte(texte), Some(&local));
        self.sortir()
    }

    fn reactions(&self, de: &str, id: &str) -> Vec<(String, u32, bool)> {
        self.base().notes(&IdConv::new(Reseau::Lazarus, de)).unwrap().remove(id).unwrap_or_default().reactions
    }
}

#[test]
fn reagir_modifier_supprimer() {
    let (mut a, mut b) = amis();
    let e = a.dire(&mut b, "a1", "premier");
    assert_eq!(b.lire(&e), "premier");

    // Chacun réagit au même message, qui n'a pas le même nom des deux côtés.
    let g = b.geste(&mut a, "r:a1", Action::Reagir("👍"));
    a.c.recevoir(&g).unwrap();
    assert_eq!(a.reactions(&b.id(), "local:a1"), [("👍".into(), 1, false)]);
    let g = a.geste(&mut b, "local:a1", Action::Reagir("🎉"));
    b.c.recevoir(&g).unwrap();
    assert_eq!(b.reactions(&a.id(), "r:a1"), [("🎉".into(), 1, false)]);
    let g = a.geste(&mut b, "local:a1", Action::Reagir(""));
    b.c.recevoir(&g).unwrap();
    assert!(b.reactions(&a.id(), "r:a1").is_empty());

    let g = a.geste(&mut b, "local:a1", Action::Modifier(" corrigé "));
    assert_eq!(g.len(), e.len(), "le relais ne distingue pas une modification d'un message court");
    b.c.recevoir(&g).unwrap();
    assert_eq!((a.textes(&b.id())[0].as_str(), b.textes(&a.id())[1].as_str()), ("corrigé", "corrigé"));

    // Droits, avant même l'envoi.
    let refuse = |p: &mut Pers, c: &str, message: &str, action| {
        assert!(matches!(p.c.chiffrer(c, Quoi::Geste { message, action }, None, None), Err(Erreur::Refus(_))));
    };
    refuse(&mut b, &a.id(), "r:a1", Action::Modifier("usurpé"));
    refuse(&mut b, &a.id(), "r:a1", Action::Supprimer);
    refuse(&mut a, &b.id(), "local:a1", Action::Modifier("  "));
    refuse(&mut a, &b.id(), "local:a1", Action::Reagir("pas un emoji"));
    refuse(&mut a, &b.id(), "local:absent", Action::Supprimer);

    // Demandée deux fois, une suppression ne part qu'une fois ; elle n'est visible ici qu'une fois partie.
    let q = Quoi::Geste { message: "local:a1", action: Action::Supprimer };
    assert!(a.envoyer(&mut b, q, None) && !a.envoyer(&mut b, q, None));
    a.relancer();
    assert_eq!(a.textes(&b.id()).len(), 2);
    let g = a.sortir();
    assert_eq!(a.textes(&b.id()), ["salut"]);
    b.c.recevoir(&g).unwrap();
    assert!(!b.textes(&a.id()).contains(&"corrigé".into()));
}

#[test]
fn geste_refuse_par_le_relais_sans_effet_ici() {
    let (mut a, mut b) = amis();
    a.dire(&mut b, "a1", "reste");
    let conv = IdConv::new(Reseau::Lazarus, b.id());
    a.base().reagir(&conv, "local:a1", "", "👍").unwrap();
    for action in [Action::Supprimer, Action::Reagir("👍")] {
        a.envoyer(&mut b, Quoi::Geste { message: "local:a1", action }, None);
        let n = a.c.envois().unwrap()[0].n;
        a.c.retirer(n, Etat::Echec).unwrap();
        assert!(a.textes(&b.id()).contains(&"reste".into()));
    }
    assert!(a.reactions(&b.id(), "local:a1").is_empty());
}

#[test]
fn geste_arrive_avant_son_message() {
    let (mut a, mut b) = amis();
    let e1 = a.dire(&mut b, "a1", "un");
    let e2 = a.dire(&mut b, "a2", "deux");
    let l = [
        a.geste(&mut b, "local:a1", Action::Modifier("un bis")),
        a.geste(&mut b, "local:a1", Action::Reagir("🎉")),
        a.geste(&mut b, "local:a2", Action::Supprimer),
    ];
    for g in &l {
        assert_eq!(b.c.recevoir(g).unwrap(), Recu::Rien);
    }
    b.relancer();
    assert_eq!(b.lire(&e1), "un bis");
    assert_eq!(b.reactions(&a.id(), "r:a1"), [("🎉".into(), 1, false)]);
    assert_eq!(b.c.recevoir(&e2).unwrap(), Recu::Rien, "supprimé avant d'arriver : ni affiché ni notifié");
    let mut vus = b.textes(&a.id());
    vus.sort();
    assert_eq!(vus, ["bonjour", "un bis"]);
}

#[test]
fn gestes_d_un_contact_en_attente_ignores() {
    let (mut a, mut b) = (pers("Alice", 1), pers("Bob", 2));
    a.c.ajouter(&b.ticket()).unwrap();
    let e = a.dire(&mut b, "a1", "origine");
    b.c.recevoir(&e).unwrap();
    for action in [Action::Modifier("changé"), Action::Reagir("👍"), Action::Supprimer] {
        let g = a.geste(&mut b, "local:a1", action);
        b.c.recevoir(&g).unwrap();
    }
    assert_eq!(b.textes(&a.id()), ["origine"]);
    assert!(b.reactions(&a.id(), "r:a1").is_empty());
    // Et je ne réagis pas à un inconnu : il saurait que je l'ai lu.
    let q = Quoi::Geste { message: "r:a1", action: Action::Reagir("👍") };
    assert!(matches!(b.c.chiffrer(&a.id(), q, None, None), Err(Erreur::Refus(_))));
}

#[test]
fn supprimer_efface_le_fichier_partout() {
    let (mut a, mut b) = amis();
    let ranger = |p: &Pers| p.base().medias.ranger(Reseau::Lazarus, b"octets").unwrap();
    let mut pieces = vec![];
    for i in 0..3 {
        let (p, local) = (Piece::preparer(b"octets").unwrap(), format!("local:a{i}"));
        let media = image(&ranger(&a));
        a.noter(&b.id(), &local, "", Some(media.clone()));
        a.envoyer(&mut b, Quoi::Fichier { legende: "", media: &media, piece: &p }, Some(&local));
        pieces.push((p, media.fichier.unwrap()));
        // Le troisième est supprimé avant que son fichier ne soit déposé.
        if i < 2 {
            a.deposer();
            let e = a.sortir();
            b.lire(&e);
        }
    }
    // Bob a téléchargé le premier seulement.
    let recu = ranger(&b);
    assert!(b.c.media_charge(&a.id(), "r:a0", &pieces[0].0, &recu).unwrap());
    b.c.efface(&pieces[0].0.id).unwrap();
    for (i, (_, fichier)) in pieces.iter().enumerate() {
        let g = a.geste(&mut b, &format!("local:a{i}"), Action::Supprimer);
        b.c.recevoir(&g).unwrap();
        assert!(a.base().medias.lire(fichier).is_err());
    }
    assert!(b.base().medias.lire(&recu).is_err());
    assert_eq!(b.c.effacements().unwrap(), [pieces[1].0.id.clone()]);
    let mut ids: Vec<_> = pieces.iter().map(|p| p.0.id.clone()).collect();
    ids.sort();
    let retraits: Vec<_> = a.c.retraits().unwrap().into_iter().map(|r| r.1).collect();
    assert_eq!(retraits, ids);
    assert!(a.c.prochain_depot(&HashSet::new()).unwrap().is_none() && a.c.envois().unwrap().is_empty());
}

#[test]
fn appel_reserve_aux_contacts_acceptes() {
    let h = |c: char| c.to_string().repeat(32);
    let offre = Signal { id: h('a'), offre: Some(Offre { adresse: "ADRESSE-CLAIRE".into(), secret: h('b') }), occupe: false };
    let (mut a, mut b) = amis();
    for s in [offre.clone(), Signal::fin(&h('a'))] {
        assert!(a.envoyer(&mut b, Quoi::Appel(&s), None));
        let env = a.sortir();
        assert!(!env.windows(14).any(|w| w == b"ADRESSE-CLAIRE"));
        match b.c.recevoir(&env).unwrap() {
            Recu::Appel(de, recu, age) => assert!(de == a.id() && recu == s && (0..10_000).contains(&age)),
            r => panic!("{r:?}"),
        }
        assert_eq!(b.c.recevoir(&env).unwrap(), Recu::Rien, "une offre rejouée ne sonne pas");
    }
    assert!(b.messages(&a.id()).iter().all(|m| !m.texte.contains("appel")), "le texte est pour les anciennes versions");

    // Un inconnu, même avec mon ticket, ne fait rien sonner.
    let mut c = pers("Carole", 9);
    c.c.ajouter(&b.ticket()).unwrap();
    c.envoyer(&mut b, Quoi::Appel(&offre), None);
    let env = c.sortir();
    assert!(!matches!(b.c.recevoir(&env).unwrap(), Recu::Appel(..)));
}
