//! Échanges entre coffres, avec un faux relais en mémoire qui peut perdre, mélanger, répéter ou mentir.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_chiffre::coffre::{Coffre, Erreur, Paquet, Recu};
use lazarus_core::base::{Base, EtatContact};
use lazarus_core::modele::{IdConv, Reseau};
use serde_json::{Value, json};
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
        let id = a.id();
        match self.c.chiffrer(&id, Some(texte), None, None) {
            Err(Erreur::SansSession) => {
                let p: Paquet = serde_json::from_value(a.paquet()).unwrap();
                self.c.chiffrer(&id, Some(texte), None, Some(&p)).unwrap();
            }
            r => r.unwrap(),
        }
        self.sortir()
    }

    fn sortir(&mut self) -> Vec<u8> {
        let mut l = self.c.envois().unwrap();
        assert_eq!(l.len(), 1);
        self.c.retirer(l[0].n).unwrap();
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
    assert!(matches!(b.c.chiffrer(&a.id(), Some("x"), None, None), Err(Erreur::Refus(_))));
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
    assert!(matches!(a.c.chiffrer(&b.id(), Some("x"), None, Some(&p)), Err(Erreur::Refus(_))));
    // Bonne identité, mais clé signée ou clé Kyber remplacée.
    for k in ["signee", "kyber"] {
        let mut p = b.paquet();
        p[k] = m.paquet()[k].clone();
        let p: Paquet = serde_json::from_value(p).unwrap();
        assert!(matches!(a.c.chiffrer(&b.id(), Some("x"), None, Some(&p)), Err(Erreur::Refus(_))), "{k}");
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
        a.c.chiffrer(&b.id(), Some("une fois"), Some("local:abc"), None).unwrap();
    }
    a.relancer();
    let e = a.sortir();
    b.c.bloquer(&a.id()).unwrap();
    assert_eq!(b.c.recevoir(&e).unwrap(), Recu::Rien);
    assert!(b.textes(&a.id()).is_empty() && b.base().conversations().unwrap().is_empty());
    assert!(matches!(b.c.chiffrer(&a.id(), Some("x"), None, None), Err(Erreur::Refus(_))));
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
    assert!(matches!(a.c.chiffrer(&b.id(), Some(&"x".repeat(70_000)), None, None), Err(Erreur::Refus(_))));
}
