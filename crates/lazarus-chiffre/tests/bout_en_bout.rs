//! Deux applis complètes (hub, base, connecteur) contre le vrai relais lancé en local par Node.
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use lazarus_chiffre::service::Lazarus;
use lazarus_core::base::{Base, EtatContact};
use lazarus_core::connecteur::{Commande, EtatConnexion, Evenement};
use lazarus_core::hub::Hub;
use lazarus_core::modele::{Etat, Genre, IdConv, Media, Message, Reseau};
use lazarus_core::pilote::Pilote;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Relais(Child, String);

impl Relais {
    fn lancer(port: u16, base: &Path) -> Self {
        Self::fragile(port, base, None)
    }

    /// `panne` : le relais s'arrête net après ce nombre de morceaux de fichier reçus ou rendus.
    fn fragile(port: u16, base: &Path, panne: Option<u32>) -> Self {
        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../server/test/dev-server.ts");
        let mut p = Command::new("node")
            .args(["--experimental-strip-types", script, &port.to_string()])
            .arg(base)
            .envs(panne.map(|n| ("LAZARUS_PANNE_APRES", n.to_string())))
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
        Self::avec_relais(dossier, None)
    }

    fn avec_relais(dossier: &Path, relais: Option<String>) -> Self {
        std::fs::create_dir_all(dossier).unwrap();
        let f = dossier.join("lazarus.db");
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let mut hub = Hub::new(Base::ouvrir(&f).unwrap(), Arc::new(|| {})).unwrap();
        hub.ajouter(Box::new(Pilote::new(Lazarus::avec_relais(&f, relais).unwrap(), hub.emetteur(Reseau::Lazarus), rt.handle())));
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

    fn joindre(&self, genre: Genre, octets: &[u8], legende: &str) {
        let fichier = Some(self.hub.medias().ranger(Reseau::Lazarus, octets).unwrap());
        let m = Media { genre, largeur: 640, hauteur: 480, reference: String::new(), fichier };
        self.hub.envoyer_media(&self.conv().unwrap(), legende, Some(m)).unwrap();
    }

    fn messages(&self) -> Vec<Message> {
        self.hub.base().messages(&self.conv().unwrap(), 99).unwrap()
    }

    fn message(&self, texte: &str) -> Message {
        self.messages().into_iter().find(|m| m.texte == texte).unwrap()
    }

    fn charger(&self, m: &Message) {
        self.hub.commander(
            Reseau::Lazarus,
            Commande::ChargerMedia { conv: m.conv.id.clone(), id: m.id.clone(), media: m.media.clone().unwrap() },
        );
    }

    /// Attend le message, demande son fichier et rend ses octets.
    fn recevoir_media(&mut self, legende: &str) -> Vec<u8> {
        self.a_recu(legende);
        let m = self.message(legende);
        assert_eq!(m.media.as_ref().unwrap().fichier, None, "rien n'est téléchargé sans demande");
        self.charger(&m);
        self.attendre("média", |a| a.message(legende).media.unwrap().fichier.is_some());
        self.hub.medias().lire(&self.message(legende).media.unwrap().fichier.unwrap()).unwrap()
    }

    /// Demande un fichier et attend l'échec.
    fn refuse(&mut self, legende: &str) {
        self.charger(&self.message(legende));
        let fin = Instant::now() + Duration::from_secs(20);
        while self.hub.relever().medias_echec.is_empty() {
            assert!(Instant::now() < fin, "refus attendu ({:?})", self.hub.etat(Reseau::Lazarus));
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(self.message(legende).media.unwrap().fichier, None);
    }

    fn avatar(&self) -> Option<Vec<u8>> {
        let f = self.hub.conversations().unwrap().first()?.avatar.clone()?;
        Some(self.hub.medias().lire(&f).unwrap())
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

fn dossier() -> Dossier {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).unwrap();
    let d = Dossier(std::env::temp_dir().join(format!("lazarus-e2e-{:x}", u64::from_ne_bytes(b))));
    std::fs::create_dir_all(&d.0).unwrap();
    d
}

fn amis(d: &Path, relais: &str) -> (Appli, Appli) {
    let (mut a, mut b) = (Appli::lancer(&d.join("a")), Appli::lancer(&d.join("b")));
    a.inscrire("NOM-CLAIR-ALICE", relais);
    b.inscrire("NOM-CLAIR-BOB", relais);
    a.hub.commander(Reseau::Lazarus, Commande::AjouterContact(b.hub.ticket().unwrap().to_string(), None));
    b.attendre("demande", |b| b.conv().is_some());
    let c = b.conv().unwrap().id;
    b.hub.commander(Reseau::Lazarus, Commande::AccepterContact { conv: c.clone() });
    b.attendre("acceptation", |b| b.hub.base().contact(&c).unwrap().unwrap().etat == EtatContact::Accepte);
    (a, b)
}

/// Octets sans régularité, sauf un motif lisible répété : il trahirait un fichier mal chiffré.
fn fichier(n: usize) -> Vec<u8> {
    let mut b = vec![0; n];
    getrandom::fill(&mut b).unwrap();
    b.chunks_mut(1000).for_each(|c| {
        let m = &b"IMAGE-CLAIRE"[..c.len().min(12)];
        c[..m.len()].copy_from_slice(m);
    });
    b
}

/// Tout ce que le relais possède, y compris une fois le base64 retiré.
fn vu_par_le_relais(base: &Path) -> Vec<u8> {
    let mut l = std::fs::read(base).unwrap();
    let cx = rusqlite::Connection::open(base).unwrap();
    for sql in ["SELECT corps FROM messages", "SELECT corps FROM fichiers"] {
        let mut s = cx.prepare(sql).unwrap();
        for c in s.query_map([], |r| r.get::<_, String>(0)).unwrap() {
            l.extend(B64.decode(c.unwrap()).unwrap());
        }
    }
    l
}

fn compter(base: &Path) -> i64 {
    let cx = rusqlite::Connection::open(base).unwrap();
    cx.busy_timeout(Duration::from_secs(5)).unwrap();
    cx.query_row("SELECT count(*) FROM fichiers", [], |r| r.get(0)).unwrap()
}

#[test]
fn images_photos_de_profil_et_lecture() {
    let d = dossier();
    let base = d.0.join("relais.db");
    let relais = Relais::lancer(0, &base);
    let (mut a, mut b) = amis(&d.0, &relais.1);

    let (image, gif) = (fichier(2_000_000), fichier(900));
    a.joindre(Genre::Image, &image, "LEGENDE-CLAIRE");
    b.a_recu("LEGENDE-CLAIRE");
    let vu = vu_par_le_relais(&base);
    assert!(vu.len() > 2_000_000);
    for motif in ["IMAGE-CLAIRE", "LEGENDE-CLAIRE", "\"legende\"", "\"piece\""] {
        assert!(!vu.windows(motif.len()).any(|w| w == motif.as_bytes()), "« {motif} » visible sur le relais");
    }
    assert!(b.recevoir_media("LEGENDE-CLAIRE") == image);
    let m = b.message("LEGENDE-CLAIRE").media.unwrap();
    assert_eq!((m.genre, m.largeur, m.hauteur), (Genre::Image, 640, 480));
    b.attendre("effacement du relais", |_| compter(&base) == 0);
    b.joindre(Genre::Gif, &gif, "");
    assert!(a.recevoir_media("") == gif);
    a.attendre("envoyé", |a| a.message("LEGENDE-CLAIRE").etat == Etat::Envoye);

    // Accusé de lecture.
    b.hub.lire(&b.conv().unwrap()).unwrap();
    a.attendre("lu", |a| a.message("LEGENDE-CLAIRE").etat == Etat::Lu);

    // Fichier altéré, puis amputé, sur le relais.
    a.joindre(Genre::Image, &image, "ALTEREE");
    b.a_recu("ALTEREE");
    let cx = rusqlite::Connection::open(&base).unwrap();
    let echanger = "UPDATE fichiers SET corps=CASE substr(corps,1,1) WHEN 'A' THEN 'B' ELSE 'A' END||substr(corps,2) WHERE n=1";
    cx.execute(echanger, []).unwrap();
    b.refuse("ALTEREE");
    cx.execute_batch("UPDATE fichiers SET n=9 WHERE n=0; UPDATE fichiers SET n=0 WHERE n=1; UPDATE fichiers SET n=1 WHERE n=9;").unwrap();
    b.refuse("ALTEREE");
    cx.execute("DELETE FROM fichiers WHERE n=1", []).unwrap();
    b.refuse("ALTEREE");
    drop(cx);

    // Photos de profil : posée, changée, retirée.
    let (p1, p2) = (fichier(40_000), fichier(50_000));
    let changer = |x: &Appli, o: Option<&[u8]>| {
        let nom = o.map(|o| x.hub.medias().ranger(Reseau::Lazarus, o).unwrap());
        x.hub.commander(Reseau::Lazarus, Commande::MaPhoto(nom));
    };
    for p in [Some(&p1), Some(&p2), None] {
        changer(&a, p.map(|p| &p[..]));
        b.attendre("photo de profil", |b| b.avatar().as_ref() == p);
    }
    changer(&a, Some(&p1));
    b.attendre("photo de profil", |b| b.avatar().as_ref() == Some(&p1));

    // Un nouveau contact la reçoit en acceptant, pas avant.
    b.attendre("effacement du relais", |_| compter(&base) == 2); // il reste l'image amputée
    let mut c = Appli::lancer(&d.0.join("c"));
    c.inscrire("NOM-CLAIR-CAROLE", &relais.1);
    a.hub.commander(Reseau::Lazarus, Commande::AjouterContact(c.hub.ticket().unwrap().to_string(), None));
    c.attendre("demande", |c| c.conv().is_some());
    a.attendre("photo déposée", |_| compter(&base) == 3);
    std::thread::sleep(Duration::from_millis(500));
    c.hub.relever();
    assert_eq!(c.avatar(), None);
    c.hub.commander(Reseau::Lazarus, Commande::AccepterContact { conv: c.conv().unwrap().id });
    c.attendre("photo de profil", |c| c.avatar().as_ref() == Some(&p1));

    // Bloquer : plus un fichier d'Alice, ni ici ni sur le relais.
    let id = b.conv().unwrap().id;
    b.hub.commander(Reseau::Lazarus, Commande::BloquerContact { conv: id });
    b.attendre("blocage", |b| b.conv().is_none() && compter(&base) == 0);
    let reste = std::fs::read_dir(b.hub.medias().dossier().join("lazarus")).unwrap().count();
    assert_eq!(reste, 0);
}

#[test]
fn reactions_modifications_suppressions() {
    let d = dossier();
    let base = d.0.join("relais.db");
    let relais = Relais::lancer(0, &base);
    let port: u16 = relais.1.rsplit(':').next().unwrap().parse().unwrap();
    let (mut a, mut b) = amis(&d.0, &relais.1);
    let reactions =
        |x: &Appli, t: &str| x.hub.base().notes(&x.conv().unwrap()).unwrap().remove(&x.message(t).id).unwrap_or_default().reactions;
    let modifier = |x: &Appli, t: &str, neuf: &str| {
        let m = x.message(t);
        x.hub.commander(Reseau::Lazarus, Commande::Modifier { conv: m.conv.id, id: m.id, texte: neuf.into() });
    };

    a.ecrire("UN");
    b.a_recu("UN");
    b.hub.reagir(&b.conv().unwrap(), &b.message("UN").id, "👍").unwrap();
    a.attendre("réaction", |a| reactions(a, "UN") == [("👍".to_string(), 1, false)]);
    assert_eq!(reactions(&b, "UN"), [("👍".to_string(), 1, true)]);
    modifier(&a, "UN", "UN-BIS");
    b.attendre("modification", |b| b.messages().iter().any(|m| m.texte == "UN-BIS"));
    assert_eq!(b.hub.conversations().unwrap()[0].apercu, "UN-BIS");

    // Image jamais téléchargée : supprimée, elle disparaît aussi du relais.
    a.joindre(Genre::Image, &fichier(1_000_000), "IMAGE");
    b.a_recu("IMAGE");
    assert_eq!(compter(&base), 2);
    a.hub.supprimer(&a.message("IMAGE")).unwrap();
    for x in [&mut a, &mut b] {
        x.attendre("suppression", |x| !x.messages().iter().any(|m| m.texte == "IMAGE") && compter(&base) == 0);
    }
    assert_eq!(std::fs::read_dir(a.hub.medias().dossier().join("lazarus")).unwrap().count(), 0);

    // Destinataire éteint : l'expéditeur reprend lui-même son fichier.
    b.arreter();
    a.joindre(Genre::Image, &fichier(1_000_000), "IMAGE-ABSENT");
    a.attendre("dépôt", |a| a.message("IMAGE-ABSENT").etat == Etat::Envoye);
    assert_eq!(compter(&base), 2);
    a.hub.supprimer(&a.message("IMAGE-ABSENT")).unwrap();
    a.attendre("fichier repris", |_| compter(&base) == 0);

    // Tout hors ligne, puis arrêt : les gestes et la photo partent au retour, une seule fois.
    a.ecrire("DEUX");
    a.attendre("dépôt", |a| a.message("DEUX").etat == Etat::Envoye);
    drop(relais);
    a.attendre("hors ligne", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::HorsLigne(_)));
    modifier(&a, "UN-BIS", "UN-TER");
    a.hub.reagir(&a.conv().unwrap(), &a.message("UN-BIS").id, "🎉").unwrap();
    a.hub.supprimer(&a.message("DEUX")).unwrap();
    let photo = fichier(30_000);
    a.hub.commander(Reseau::Lazarus, Commande::MaPhoto(Some(a.hub.medias().ranger(Reseau::Lazarus, &photo).unwrap())));
    std::thread::sleep(Duration::from_millis(500));
    a.hub.relever();
    assert!(!a.message("DEUX").texte.is_empty() && !a.message("UN-BIS").texte.is_empty(), "rien ne change avant d'être parti");
    assert_eq!(reactions(&a, "UN-BIS").len(), 2);
    a.arreter();
    let _relais = Relais::lancer(port, &base);
    let mut a = Appli::lancer(&d.0.join("a"));
    a.attendre("suite", |a| a.messages().iter().map(|m| m.texte.as_str()).collect::<Vec<_>>() == ["UN-TER"]);
    let mut b = Appli::lancer(&d.0.join("b"));
    b.attendre("suite", |b| b.messages().iter().map(|m| m.texte.as_str()).collect::<Vec<_>>() == ["UN-TER"]);
    b.attendre("réaction", |b| reactions(b, "UN-TER").len() == 2);
    b.attendre("photo de profil", |b| b.avatar().as_ref() == Some(&photo));
}

#[test]
fn coupures_en_plein_envoi() {
    let d = dossier();
    let base = d.0.join("relais.db");
    let relais = Relais::fragile(0, &base, Some(3));
    let port: u16 = relais.1.rsplit(':').next().unwrap().parse().unwrap();
    let (mut a, mut b) = amis(&d.0, &relais.1);

    // Le relais tombe après trois morceaux et sans répondre au quatrième ; puis Alice s'arrête aussi.
    let image = fichier(6_000_000);
    a.joindre(Genre::Image, &image, "COUPEE");
    a.attendre("hors ligne", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::HorsLigne(_)));
    assert_eq!(a.message("COUPEE").etat, Etat::EnCours);
    a.arreter();
    assert_eq!(compter(&base), 4);
    drop(relais);
    // Celui-ci laisse passer les six morceaux qui manquent, puis tombe au troisième que Bob télécharge.
    let relais = Relais::fragile(port, &base, Some(8));
    let mut a = Appli::lancer(&d.0.join("a"));
    a.connecte();
    a.attendre("envoyé", |a| a.message("COUPEE").etat == Etat::Envoye);
    assert_eq!(compter(&base), 9);
    b.a_recu("COUPEE");
    b.refuse("COUPEE");
    b.attendre("hors ligne", |b| matches!(b.hub.etat(Reseau::Lazarus), EtatConnexion::HorsLigne(_)));
    drop(relais);
    let _relais = Relais::lancer(port, &base);
    a.connecte();
    b.connecte();
    assert!(b.recevoir_media("COUPEE") == image);
    // Un message suivant prouve que rien d'autre n'est en route.
    a.ecrire("APRES");
    b.a_recu("APRES");
    assert_eq!(b.messages().iter().filter(|m| m.texte == "COUPEE").count(), 1);
    b.attendre("effacement du relais", |_| compter(&base) == 0);
}

#[test]
fn deux_applis_un_relais() {
    let d = dossier();
    let base_relais = d.0.join("relais.db");
    let relais = Relais::lancer(0, &base_relais);
    let port: u16 = relais.1.rsplit(':').next().unwrap().parse().unwrap();

    let (mut a, mut b) = (Appli::lancer(&d.0.join("a")), Appli::lancer(&d.0.join("b")));
    a.inscrire("NOM-CLAIR-ALICE", &relais.1);
    b.inscrire("NOM-CLAIR-BOB", &relais.1);

    // Alice ajoute Bob ; Bob voit la demande et accepte.
    let t = b.hub.ticket().unwrap().to_string();
    a.hub.commander(Reseau::Lazarus, Commande::AjouterContact(t, None));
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

#[test]
fn relais_connu_seul_le_nom_est_demande() {
    let d = dossier();
    let r = Relais::lancer(0, &d.0.join("relais.db"));
    let mut a = Appli::avec_relais(&d.0.join("a"), Some(r.1.clone()));
    a.hub.commander(Reseau::Lazarus, Commande::Connecter);
    a.attendre("question", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::Attend(_)));
    assert!(matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::Attend(d) if d.titre == "Votre nom"));
    a.hub.commander(Reseau::Lazarus, Commande::Repondre("Alice".into()));
    a.connecte();
    a.arreter();
}

/// Contre le relais public, avec deux comptes jetables effacés à la fin : `cargo test -p lazarus-chiffre -- --ignored relais_public`.
#[test]
#[ignore = "réseau : relais public"]
fn relais_public() {
    let d = dossier();
    let r = lazarus_chiffre::RELAIS_PUBLIC;
    let (mut a, mut b) = (Appli::avec_relais(&d.0.join("a"), Some(r.into())), Appli::avec_relais(&d.0.join("b"), Some(r.into())));
    for (x, nom) in [(&mut a, "Essai A"), (&mut b, "Essai B")] {
        x.hub.commander(Reseau::Lazarus, Commande::Connecter);
        x.attendre("nom", |x| matches!(x.hub.etat(Reseau::Lazarus), EtatConnexion::Attend(d) if d.titre == "Votre nom"));
        x.hub.commander(Reseau::Lazarus, Commande::Repondre(nom.into()));
        x.connecte();
    }
    a.hub.commander(Reseau::Lazarus, Commande::AjouterContact(b.hub.ticket().unwrap().to_string(), None));
    b.attendre("demande", |b| b.conv().is_some());
    let c = b.conv().unwrap().id;
    b.hub.commander(Reseau::Lazarus, Commande::AccepterContact { conv: c.clone() });
    b.attendre("acceptation", |b| b.hub.base().contact(&c).unwrap().unwrap().etat == EtatContact::Accepte);
    a.ecrire("aller");
    b.a_recu("aller");
    b.ecrire("retour");
    a.a_recu("retour");
    let photo = fichier(200_000);
    a.joindre(Genre::Image, &photo, "photo");
    assert_eq!(b.recevoir_media("photo"), photo);
    for x in [&mut a, &mut b] {
        x.hub.deconnecter(Reseau::Lazarus).unwrap();
        x.attendre("départ", |x| x.hub.etat(Reseau::Lazarus) == EtatConnexion::Absent);
    }
    // La désinscription part juste après : lui laisser le temps d'arriver.
    std::thread::sleep(Duration::from_secs(3));
    a.arreter();
    b.arreter();
}

/// WhatsApp de théâtre : retient les ordres, le test porte lui-même les messages.
struct Porteur(std::sync::mpsc::Sender<Commande>);

impl lazarus_core::connecteur::Connecteur for Porteur {
    fn reseau(&self) -> Reseau {
        Reseau::WhatsApp
    }
    fn commander(&self, c: Commande) {
        let _ = self.0.send(c);
    }
}

struct Telephone {
    ordres: std::sync::mpsc::Receiver<Commande>,
    e: lazarus_core::connecteur::Emetteur,
    numero: &'static str,
}

impl Telephone {
    fn relier(a: &mut Appli, numero: &'static str) -> Self {
        let (tx, ordres) = std::sync::mpsc::channel();
        a.hub.ajouter(Box::new(Porteur(tx)));
        let e = a.hub.emetteur(Reseau::WhatsApp);
        e.emettre(Evenement::Identite { nom: "Nom".into(), numero: numero.into() });
        e.etat(EtatConnexion::Connecte { compte: "Nom".into() });
        a.hub.relever();
        Self { ordres, e, numero }
    }

    fn envoye(&self) -> Option<(String, String)> {
        self.ordres.try_iter().find_map(|c| match c {
            Commande::Envoyer { conv, texte, .. } => Some((conv, texte)),
            _ => None,
        })
    }

    fn recoit(&self, de: &Telephone, texte: &str) {
        let msg = Message {
            conv: IdConv::new(Reseau::WhatsApp, format!("{}@s.whatsapp.net", de.numero)),
            id: format!("m{}", texte.len()),
            auteur: "Autre".into(),
            moi: false,
            texte: texte.into(),
            date: lazarus_core::modele::maintenant(),
            etat: Etat::Envoye,
            media: None,
        };
        self.e.emettre(Evenement::Message { msg, nouveau: true });
    }
}

#[test]
fn ajout_par_numero() {
    let d = dossier();
    let relais = Relais::lancer(0, &d.0.join("relais.db"));
    let (mut a, mut b) = (Appli::lancer(&d.0.join("a")), Appli::lancer(&d.0.join("b")));
    a.inscrire("Alice", &relais.1);
    b.inscrire("Bob", &relais.1);
    assert!(a.hub.inviter_numero("+33 6 22 22 22 22").is_err(), "WhatsApp n'est pas relié");
    let (ta, tb) = (Telephone::relier(&mut a, "33611111111"), Telephone::relier(&mut b, "33622222222"));
    let lazarus = |x: &Appli| x.hub.conversations().unwrap().into_iter().map(|c| c.cle).find(|c| c.reseau == Reseau::Lazarus);
    let ensemble = |x: &Appli| x.hub.base().personnes().unwrap().iter().any(|p| p.comptes.len() == 2);

    // Mon propre numéro, ou un numéro que WhatsApp ne connaît pas : rien ne part.
    assert!(a.hub.inviter_numero("06 11 11 11 11").is_err());
    a.hub.inviter_numero("06 33 33 33 33").unwrap();
    ta.e.emettre(Evenement::Numero(Ok(None)));
    a.hub.relever();
    assert!(ta.envoye().is_none());

    a.hub.inviter_numero("06 22 22 22 22").unwrap();
    assert!(ta.ordres.try_iter().any(|c| c == Commande::ChercherNumero("33622222222".into())));
    ta.e.emettre(Evenement::Numero(Ok(Some("33622222222@s.whatsapp.net".into()))));
    a.hub.relever();
    let (conv, invitation) = ta.envoye().unwrap();
    assert_eq!(conv, "33622222222@s.whatsapp.net");

    // Recevoir une invitation n'ajoute personne : Bob doit accepter.
    tb.recoit(&ta, &invitation);
    b.hub.relever();
    std::thread::sleep(Duration::from_millis(300));
    b.hub.relever();
    assert!(lazarus(&b).is_none());
    let origine = b.conv().unwrap();
    let (t, _) = lazarus_core::invitation::extraire(&invitation).unwrap();
    assert!(b.hub.accepter_invitation(&origine, &t.ecrire()).unwrap());
    b.attendre("contact ajouté", |b| lazarus(b).is_some() && ensemble(b));

    // La réponse de Bob suffit à Alice.
    let (_, reponse) = tb.envoye().unwrap();
    ta.recoit(&tb, &reponse);
    let accepte = |x: &Appli| {
        lazarus(x).is_some_and(|c| x.hub.base().contact(&c.id).unwrap().is_some_and(|k| k.etat == EtatContact::Accepte)) && ensemble(x)
    };
    a.attendre("contact ajouté en retour", accepte);
    assert!(ta.envoye().is_none(), "une réponse n'en appelle pas une autre");
    a.hub.envoyer(&lazarus(&a).unwrap(), "PAR-NUMERO").unwrap();
    b.a_recu("PAR-NUMERO");

    // Déjà en contact : pas de seconde invitation.
    a.hub.inviter_numero("+33622222222").unwrap();
    ta.e.emettre(Evenement::Numero(Ok(Some("33622222222@s.whatsapp.net".into()))));
    a.hub.relever();
    assert!(ta.envoye().is_none());
}

/// Une offre d'appel passe par le vrai relais, et un appel hors ligne échoue tout de suite.
#[test]
fn appel_annonce_au_contact() {
    use lazarus_core::appel::{Nouvelle, Offre, Signal};
    let d = dossier();
    let r = Relais::lancer(0, &d.0.join("relais.db"));
    let (mut a, b) = amis(&d.0, &r.1);
    // Sans `relever` : les appels n'attendent pas l'interface.
    let [chez_a, chez_b] = [&a, &b].map(|x| {
        let (tx, rx) = std::sync::mpsc::channel();
        x.hub.ecouter_appels(move |n| drop(tx.send(n)));
        rx
    });
    let suivant = |x: &std::sync::mpsc::Receiver<Nouvelle>| x.recv_timeout(Duration::from_secs(20)).expect("aucune nouvelle d'appel");
    let commander = a.hub.commandeur(Reseau::Lazarus).unwrap();
    let conv = a.conv().unwrap().id;
    let offre = Signal { id: "a".repeat(32), offre: Some(Offre { adresse: "{}".into(), secret: "b".repeat(32) }), occupe: false };
    for s in [offre.clone(), Signal::fin(&offre.id)] {
        commander(Commande::Signaler { conv: conv.clone(), signal: s.clone() });
        match suivant(&chez_b) {
            Nouvelle::Recu { conv, signal, age } => assert!(conv == b.conv().unwrap().id && signal == s && age < 10_000),
            n => panic!("{n:?}"),
        }
    }
    b.hub.noter_appel(&b.conv().unwrap(), &offre.id, false, "Appel manqué", 5, true).unwrap();
    assert_eq!(b.message("Appel manqué").auteur, "NOM-CLAIR-ALICE");

    drop(r);
    a.attendre("coupure", |a| matches!(a.hub.etat(Reseau::Lazarus), EtatConnexion::HorsLigne(_)));
    a.hub.commander(Reseau::Lazarus, Commande::Signaler { conv, signal: offre.clone() });
    assert_eq!(suivant(&chez_a), Nouvelle::NonParti { id: offre.id });
    a.arreter();
    b.arreter();
}
