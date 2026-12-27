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
    Message { conv, id: id.into(), auteur: "Alix".into(), moi, texte: format!("texte {id}"), date, etat: Etat::Envoye, media: None }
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

#[test]
fn medias_du_telechargement_a_l_oubli() {
    let (mut h, l) = hub();
    let e = h.emetteur(Reseau::Telegram);
    let c = IdConv::new(Reseau::Telegram, "a");
    let photo = |r: &str| Some(Media { genre: Genre::Image, largeur: 4, hauteur: 3, reference: r.into(), fichier: None });
    let avec = |r: &str| Message { texte: String::new(), media: photo(r), ..msg("1", false, 10) };
    // Un ancien message texte reçoit son média, puis une adresse plus fraîche.
    e.emettre(Evenement::Message { msg: msg("1", false, 10), nouveau: false });
    e.emettre(Evenement::Message { msg: avec("vieux"), nouveau: false });
    e.emettre(Evenement::Message { msg: avec("neuf"), nouveau: false });
    e.media_pret("a".into(), "1".into(), b"octets");
    e.emettre(Evenement::Message { msg: avec("trop tard"), nouveau: false });
    e.avatar("a".into(), b"un");
    e.avatar("a".into(), b"deux");
    e.emettre(Evenement::MediaEchec { conv: "a".into(), id: "9".into() });
    assert_eq!(h.relever().medias_echec, [(c.clone(), "9".to_string())]);
    let k = h.base().messages(&c, 9).unwrap().remove(0).media.unwrap();
    assert_eq!((k.reference.as_str(), h.medias().lire(&k.fichier.clone().unwrap()).unwrap()), ("neuf", b"octets".to_vec()));
    let avatar = h.conversations().unwrap()[0].avatar.clone().unwrap();
    assert_eq!(h.medias().lire(&avatar).unwrap(), b"deux");
    assert_eq!(std::fs::read_dir(h.medias().dossier().join("telegram")).unwrap().count(), 2, "l'ancienne photo est effacée");

    // Envoi d'une photo sans légende ; l'écho arrivé d'abord garde le fichier local.
    h.envoyer_media(&c, "", Some(Media { reference: String::new(), ..k.clone() })).unwrap();
    let Some(Commande::Envoyer { local, media: Some(_), .. }) = l.lock().unwrap().last().cloned() else { panic!() };
    assert_eq!(h.conversations().unwrap()[0].apercu, "Photo");
    e.emettre(Evenement::Message { msg: Message { id: "2".into(), moi: true, ..avec("x") }, nouveau: false });
    e.emettre(Evenement::Accuse { conv: "a".into(), local, distant: Some("2".into()), etat: Etat::Envoye });
    h.relever();
    assert_eq!(h.base().message(&c, "2").unwrap().unwrap().media.unwrap().fichier, k.fichier);

    for x in ["../lazarus.db", "telegram/../../x", "telegram/", "autre/00000000000000000000000000000000"] {
        assert!(h.medias().chemin(x).is_none(), "{x}");
    }
    h.deconnecter(Reseau::Telegram).unwrap();
    assert!(!h.medias().dossier().join("telegram").exists());
}

#[test]
fn base_d_une_ancienne_version_completee() {
    let d = std::env::temp_dir().join(id_local().replace(':', "-"));
    std::fs::create_dir_all(&d).unwrap();
    let p = d.join("lazarus.db");
    let c = IdConv::new(Reseau::Telegram, "a");
    drop(Base::ouvrir(&p).unwrap());
    let cx = rusqlite::Connection::open(&p).unwrap();
    // Avant la synchro : ni journal, ni ses déclencheurs.
    let sql = "SELECT 'DROP '||type||' '||name||';' FROM sqlite_master WHERE name LIKE 'journal%' AND type IN ('trigger','table') ORDER BY type DESC";
    let retraits: Vec<String> = cx.prepare(sql).unwrap().query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect();
    assert!(retraits.len() > 5);
    cx.execute_batch(&retraits.concat()).unwrap();
    for (t, k) in [("messages", "m_genre"), ("messages", "m_ref"), ("conversations", "avatar")] {
        cx.execute_batch(&format!("ALTER TABLE {t} DROP COLUMN {k}")).unwrap();
    }
    cx.execute_batch("INSERT INTO messages(reseau,conv,id,auteur,moi,texte,date,etat) VALUES('telegram','a','1','',1,'avant',1,2)")
        .unwrap();
    drop(cx);
    let b = Base::ouvrir(&p).unwrap();
    assert_eq!(b.messages(&c, 9).unwrap()[0].texte, "avant");
    // L'historique d'avant partira aussi vers les autres appareils.
    let n: i64 = b.cx.query_row("SELECT count(*) FROM journal WHERE genre=1 AND conv='a' AND id='1'", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 1);
    std::fs::remove_dir_all(d).unwrap();
}

#[test]
fn suppression_modification_et_reactions() {
    let (mut h, l) = hub();
    let e = h.emetteur(Reseau::Telegram);
    let c = IdConv::new(Reseau::Telegram, "a");
    // Un petit groupe dont la clé commence comme celle d'un canal, et un canal dont la clé n'y ressemble pas.
    let groupe = IdConv::new(Reseau::Telegram, "-1001234567");
    let canal = IdConv::new(Reseau::Telegram, "-1010000000000");
    for (conv, id, d) in [(&c, "1", 1), (&c, "2", 2), (&groupe, "2", 3), (&canal, "2", 4)] {
        e.emettre(Evenement::Message { msg: Message { conv: conv.clone(), ..msg(id, false, d) }, nouveau: false });
    }
    e.emettre(Evenement::Modifie { conv: "a".into(), id: "1".into(), texte: "corrigé".into() });
    e.emettre(Evenement::Modifie { conv: "a".into(), id: "2".into(), texte: "texte 2".into() });
    for (auteur, emoji) in [("Noor", "👍"), ("Noor", "🔥"), ("Sacha", "🔥"), ("Alix", "👍"), ("Alix", "")] {
        e.emettre(Evenement::Reaction { conv: "a".into(), id: "1".into(), auteur: auteur.into(), emoji: emoji.into() });
    }
    h.relever();
    h.reagir(&c, "1", "🔥").unwrap();
    assert!(matches!(l.lock().unwrap().last(), Some(Commande::Reagir { .. })));
    let n = h.base().notes(&c).unwrap();
    assert_eq!(n["1"], Notes { modifie: true, reactions: vec![("🔥".into(), 3, true)] });
    assert!(!n.contains_key("2"), "même texte : pas « modifié »");
    let liste = vec![("❤".to_string(), 5, true), ("👍".to_string(), 1, false)];
    e.emettre(Evenement::Reactions { conv: "a".into(), id: "1".into(), liste: liste.clone() });
    // Sans conversation : le canal, numéroté à part, n'est pas touché.
    e.emettre(Evenement::Supprime { conv: None, id: "2".into() });
    h.relever();
    assert_eq!(h.base().notes(&c).unwrap()["1"].reactions, liste);
    assert_eq!(h.base().messages(&canal, 9).unwrap().len(), 1);
    assert!(h.base().messages(&groupe, 9).unwrap().is_empty());
    let a = h.conversations().unwrap().into_iter().find(|x| x.cle == c).unwrap();
    assert_eq!((h.base().messages(&c, 9).unwrap().len(), a.apercu.as_str()), (1, "corrigé"));
}

/// Une version sans médias n'a gardé que « [photo] » : l'ouverture redemande ces messages, et la réponse les complète.
#[test]
fn vocal_a_part_du_texte() {
    let (h, l) = hub();
    let c = IdConv::new(Reseau::Telegram, "a");
    let f = h.medias().ranger(c.reseau, b"OggS").unwrap();
    h.envoyer_media(&c, "avec un mot", Some(Media::vocal(f, 2500))).unwrap();
    let envois: Vec<_> = l
        .lock()
        .unwrap()
        .iter()
        .map(|x| match x {
            Commande::Envoyer { texte, media, .. } => (texte.clone(), media.as_ref().map(|k| (k.genre, k.largeur))),
            _ => panic!(),
        })
        .collect();
    assert_eq!(envois, [(String::new(), Some((Genre::Audio, 2500))), ("avec un mot".into(), None)]);
    // Gardé par une version qui n'en montrait que l'étiquette : à redemander.
    let vieux = |id: &str, texte: &str| Message { texte: texte.into(), ..msg(id, false, 5) };
    let (mut h, _) = hub();
    for m in [vieux("1", "[vocal]"), vieux("2", "[vocal] à vue unique, à ouvrir sur le téléphone")] {
        h.emetteur(c.reseau).emettre(Evenement::Message { msg: m, nouveau: false });
    }
    h.relever();
    let ids: Vec<_> = h.base().medias_perdus(&c, 1, 9).unwrap().into_iter().map(|r| r.id).collect();
    assert_eq!(ids, ["1"]);
}

#[test]
fn photos_gardees_sans_media_redemandees() {
    let (mut h, l) = hub();
    h.ajouter(Box::new(Faux(Reseau::WhatsApp, l.clone())));
    let e = h.emetteur(Reseau::WhatsApp);
    let c = IdConv::new(Reseau::WhatsApp, "a");
    let recu = |id: &str, date, texte: &str| {
        let m = Message { conv: c.clone(), texte: texte.into(), ..msg(id, false, date) };
        e.emettre(Evenement::Message { msg: m, nouveau: false });
    };
    recu("vieille", 1, "[photo]");
    for i in 0..60 {
        recu(&format!("t{i}"), 10 + i, "salut");
    }
    recu("photo", 100, "[photo] la mer");
    recu("meme", 100, "même seconde");
    recu("apres", 101, "belle");
    recu("unique", 102, "[photo] à vue unique, à ouvrir sur le téléphone");
    h.relever();
    let demande = |h: &Hub| {
        l.lock().unwrap().clear();
        h.ouvrir(&c).unwrap();
        l.lock().unwrap().iter().find_map(|x| match x {
            Commande::RetrouverMedias { avant, .. } => Some(avant.iter().map(|r| r.id.clone()).collect::<Vec<_>>()),
            _ => None,
        })
    };
    assert_eq!(demande(&h).unwrap(), ["apres", "t0"]);
    let k = Media { genre: Genre::Image, largeur: 4, hauteur: 3, reference: "r".into(), fichier: None };
    for (id, date) in [("vieille", 1), ("photo", 100)] {
        let m = Message { conv: c.clone(), texte: String::new(), media: Some(k.clone()), ..msg(id, false, date) };
        e.emettre(Evenement::Message { msg: m, nouveau: false });
    }
    h.relever();
    assert_eq!(h.base().message(&c, "photo").unwrap().unwrap().media, Some(k));
    assert_eq!(demande(&h), None);
}

/// Un aperçu suit son message, et disparaît avec lui, fichiers compris.
#[test]
fn apercus_ranges_et_effaces() {
    use lazarus_core::liens::Apercu;
    let mut h = Hub::new(Base::memoire().unwrap(), Arc::new(|| {})).unwrap();
    let e = h.emetteur(Reseau::WhatsApp);
    let c = IdConv::new(Reseau::WhatsApp, "a");
    let fichier = || h.medias().ranger(Reseau::WhatsApp, b"GIF89a").unwrap();
    let (image, film, orpheline) = (fichier(), fichier(), fichier());
    let msg = Message {
        conv: c.clone(),
        id: "local:1".into(),
        auteur: String::new(),
        moi: true,
        texte: "https://youtu.be/x".into(),
        date: 1,
        etat: Etat::EnCours,
        media: None,
    };
    let a = Apercu { url: "https://youtu.be/x".into(), titre: "T".into(), image: Some(image.clone()), ..Default::default() };
    e.emettre(Evenement::Message { msg, nouveau: false });
    e.emettre(Evenement::Apercu { conv: "a".into(), id: "local:1".into(), apercu: Some(a.clone()) });
    e.emettre(Evenement::Accuse { conv: "a".into(), local: "local:1".into(), distant: Some("9".into()), etat: Etat::Envoye });
    e.emettre(Evenement::Film { conv: "a".into(), id: "9".into(), fichier: Some(film.clone()) });
    // Message inconnu : rien n'est gardé.
    let perdu = Apercu { image: Some(orpheline.clone()), ..a.clone() };
    e.emettre(Evenement::Apercu { conv: "a".into(), id: "absent".into(), apercu: Some(perdu) });
    e.emettre(Evenement::Apercu { conv: "a".into(), id: "9".into(), apercu: None });
    let r = h.relever();
    assert_eq!(r.medias_echec, [(c.clone(), "9".to_string())]);
    let l = h.base().apercus(&c).unwrap();
    assert_eq!((l.len(), &l["9"]), (1, &Apercu { film: Some(film.clone()), ..a }));
    assert!(h.medias().lire(&film).is_ok() && h.medias().lire(&orpheline).is_err());
    e.emettre(Evenement::Supprime { conv: Some("a".into()), id: "9".into() });
    h.relever();
    assert!(h.base().apercus(&c).unwrap().is_empty());
    assert!(h.medias().lire(&film).is_err() && h.medias().lire(&image).is_err());
}

#[test]
fn mention_des_autres_images_effacee() {
    let (mut h, _) = hub();
    let c = IdConv::new(Reseau::Instagram, "a");
    let e = h.emetteur(c.reseau);
    let recu = |texte: &str| {
        let k = Media { genre: Genre::Image, largeur: 4, hauteur: 3, reference: "r".into(), fichier: None };
        let m = Message { conv: c.clone(), texte: texte.into(), media: Some(k), ..msg("1", false, 5) };
        e.emettre(Evenement::Message { msg: m, nouveau: false });
    };
    recu("[+ 7 à voir sur Instagram]");
    // L'image est déjà sur le disque : elle y reste.
    e.emettre(Evenement::MediaPret { conv: "a".into(), id: "1".into(), fichier: "f".into() });
    recu("");
    h.relever();
    let m = h.base().message(&c, "1").unwrap().unwrap();
    assert_eq!((m.texte.as_str(), m.media.unwrap().fichier.as_deref()), ("", Some("f")));
}
