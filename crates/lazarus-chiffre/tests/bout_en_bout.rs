//! Deux applis complètes (hub, base, connecteur) contre le vrai relais lancé en local par Node.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_chiffre::service::Lazarus;
use lazarus_core::base::{Base, EtatContact};
use lazarus_core::connecteur::{Commande, EtatConnexion};
use lazarus_core::hub::Hub;
use lazarus_core::modele::{Etat, IdConv, Message, Reseau};
use lazarus_core::pilote::Pilote;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Relais(Child, String);

impl Relais {
    fn lancer(port: u16, base: &Path) -> Self {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../server/test/dev-server.ts");
        let mut p = Command::new("node")
            .args(["--experimental-strip-types", script, &port.to_string()])
            .arg(base)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("node est nécessaire pour ce test");
        let mut l = String::new();
        BufReader::new(p.stdout.take().unwrap()).read_line(&mut l).unwrap();
        let url = l.trim().rsplit(' ').next().unwrap().to_string();
        assert!(url.starts_with("http://127.0.0.1:"), "{l}");
        Self(p, url)
    }
}

impl Drop for Relais {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Appli {
    rt: Option<tokio::runtime::Runtime>,
    hub: Hub,
    recus: Vec<Message>,
}

impl Appli {
    fn lancer(dossier: &Path) -> Self {
        std::fs::create_dir_all(dossier).unwrap();
        let f = dossier.join("lazarus.db");
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let mut hub = Hub::new(Base::ouvrir(&f).unwrap(), Arc::new(|| {})).unwrap();
        hub.ajouter(Box::new(Pilote::new(Lazarus::new(&f).unwrap(), hub.emetteur(Reseau::Lazarus), rt.handle())));
        Self { rt: Some(rt), hub, recus: vec![] }
    }

    fn attendre(&mut self, quoi: &str, f: impl Fn(&Self) -> bool) {
        let fin = Instant::now() + Duration::from_secs(20);
        while !f(self) {
            assert!(Instant::now() < fin, "trop long : {quoi} ({:?})", self.hub.etat(Reseau::Lazarus));
            std::thread::sleep(Duration::from_millis(20));
            self.recus.extend(self.hub.relever().nouveaux);
        }
    }

    fn inscrire(&mut self, nom: &str, relais: &str) {
        self.hub.commander(Reseau::Lazarus, Commande::Connecter);
        for r in [relais, nom] {
            self.attendre("question", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::Attend(_)));
            self.hub.commander(Reseau::Lazarus, Commande::Repondre(r.into()));
            self.attendre(
                "réponse prise",
                |a| !matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::Attend(d) if (d.titre == "Votre nom") == (r == nom)),
            );
        }
        self.connecte();
    }

    fn connecte(&mut self) {
        self.attendre("connexion", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::Connecte { .. }) && a.hub.ticket().is_some());
    }

    fn conv(&self) -> Option<IdConv> {
        self.hub.conversations().unwrap().first().map(|c| c.cle.clone())
    }

    fn a_recu(&mut self, t: &str) {
        self.attendre(t, |a| a.recus.iter().any(|m| m.texte == t));
    }

    fn ecrire(&self, t: &str) {
        self.hub.envoyer(&self.conv().unwrap(), t).unwrap();
    }

    fn arreter(mut self) {
        self.rt.take().unwrap().shutdown_timeout(Duration::from_secs(2));
    }
}

struct Dossier(PathBuf);

impl Drop for Dossier {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn deux_applis_un_relais() {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    let d = Dossier(std::env::temp_dir().join(format!("lazarus-e2e-{:x}", u64::from_ne_bytes(b))));
    std::fs::create_dir_all(&d.0).unwrap();
    let base_relais = d.0.join("relais.db");
    let relais = Relais::lancer(0, &base_relais);
    let port: u16 = relais.1.rsplit(':').next().unwrap().parse().unwrap();

    let (mut a, mut b) = (Appli::lancer(&d.0.join("a")), Appli::lancer(&d.0.join("b")));
    a.inscrire("NOM-CLAIR-ALICE", &relais.1);
    b.inscrire("NOM-CLAIR-BOB", &relais.1);

    // Alice ajoute Bob ; Bob voit la demande et accepte.
    let t = b.hub.ticket().unwrap().to_string();
    a.hub.commander(Reseau::Lazarus, Commande::AjouterContact(t));
    b.attendre("demande", |b| b.conv().is_some());
    let c = b.conv().unwrap();
    assert_eq!(b.hub.base().contact(&c.id).unwrap().unwrap().etat, EtatContact::Demande);
    b.hub.commander(Reseau::Lazarus, Commande::AccepterContact { conv: c.id.clone() });
    b.attendre("acceptation", |b| b.hub.base().contact(&c.id).unwrap().unwrap().etat == EtatContact::Accepte);

    // En direct : la WebSocket réveille le destinataire bien avant la relève de secours (30 s).
    let debut = Instant::now();
    a.ecrire("TEXTE-CLAIR-UN");
    b.a_recu("TEXTE-CLAIR-UN");
    b.ecrire("TEXTE-CLAIR-DEUX");
    a.a_recu("TEXTE-CLAIR-DEUX");
    assert!(debut.elapsed() < Duration::from_secs(15), "{:?}", debut.elapsed());
    a.attendre("accusé", |a| {
        a.hub.base().messages(&a.conv().unwrap(), 9).unwrap().iter().filter(|m| m.moi).all(|m| m.etat == Etat::Envoye)
    });

    // Bob éteint, Alice écrit, Bob revient.
    b.arreter();
    for i in 0..3 {
        a.ecrire(&format!("TEXTE-CLAIR-ABSENT-{i}"));
    }
    a.attendre("dépôt", |a| {
        a.hub.base().messages(&a.conv().unwrap(), 9).unwrap().iter().filter(|m| m.moi).all(|m| m.etat == Etat::Envoye)
    });
    // Le relais n'a rien de lisible, ni dans ses fichiers bruts, ni dans les enveloppes une fois le base64 retiré.
    let mut contenu = std::fs::read(&base_relais).unwrap();
    contenu.extend(std::fs::read(d.0.join("relais.db-wal")).unwrap_or_default());
    let cx = rusqlite::Connection::open(&base_relais).unwrap();
    let corps: Vec<String> =
        cx.prepare("SELECT corps FROM messages").unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert_eq!(corps.len(), 3);
    drop(cx);
    corps.iter().for_each(|c| contenu.extend(B64.decode(c).unwrap()));
    let moi = a.conv().unwrap().id; // adresse de Bob ; celle d'Alice est chez Bob
    for motif in ["TEXTE-CLAIR", "NOM-CLAIR", "lazarus1:", &moi, &c.id] {
        assert!(!contenu.windows(motif.len()).any(|w| w == motif.as_bytes()), "« {motif} » visible sur le relais");
    }
    let mut b = Appli::lancer(&d.0.join("b"));
    for i in 0..3 {
        b.a_recu(&format!("TEXTE-CLAIR-ABSENT-{i}"));
    }

    // Relais coupé pendant un envoi : le message part tout seul à son retour, une seule fois.
    drop(relais);
    a.ecrire("TEXTE-CLAIR-COUPURE");
    a.attendre("hors ligne", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::HorsLigne(_)));
    let _relais = Relais::lancer(port, &base_relais);
    a.connecte();
    b.a_recu("TEXTE-CLAIR-COUPURE");
    let n = b.hub.base().messages(&b.conv().unwrap(), 99).unwrap().iter().filter(|m| m.texte == "TEXTE-CLAIR-COUPURE").count();
    assert_eq!(n, 1);

    // Déconnexion : plus aucune trace du compte sur le relais ni du contact ici.
    a.hub.deconnecter(Reseau::Lazarus).unwrap();
    a.attendre("départ", |a| a.hub.etat(Reseau::Lazarus) == EtatConnexion::Absent);
    assert!(a.conv().is_none() && a.hub.ticket().is_none());
    a.arreter();
    b.arreter();
}
