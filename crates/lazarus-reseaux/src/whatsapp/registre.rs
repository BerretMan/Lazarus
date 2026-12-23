//! Qui a écrit quoi. WhatsApp laisse chacun nommer n'importe quel message dans une suppression ou une modification : la
//! bibliothèque sait qui agit, mais pas si le message visé est bien de lui. Ce registre le vérifie. Il sert aussi à réagir,
//! car une réaction doit nommer l'auteur du message.
use super::medias::verrou;
use lazarus_core::connecteur::Evenement;
use lazarus_core::dossiers::{ecrire_prive, fichier_prive};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use whatsapp_rust::waproto::whatsapp as wa;

/// Au-delà, les plus anciens messages sont oubliés au démarrage suivant.
const MAX_FICHES: usize = 100_000;
/// Gestes gardés en attendant le message qu'ils visent.
const MAX_ATTENTE: usize = 500;
const MAX_MEDIAS: usize = 50;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Fiche {
    /// Adresse de l'auteur, telle que WhatsApp l'a donnée ; vide si c'est moi.
    pub auteur: String,
    /// La même personne sous son adresse préférée (numéro s'il est connu).
    pub personne: String,
    /// Autre chose que du texte : une modification ne change que la légende.
    pub joint: bool,
    /// Secondes depuis 1970.
    pub date: i64,
    pub retire: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Acteur {
    /// Droit déjà établi : moi, mon téléphone, ou un administrateur vérifié.
    Sur,
    /// Toutes les adresses connues de celui qui agit : il doit être l'auteur.
    Personne(Vec<String>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Geste {
    Retrait,
    Texte(String),
}

struct Attente {
    conv: String,
    id: String,
    acteur: Acteur,
    geste: Geste,
}

#[derive(Default)]
pub struct Registre {
    chemin: PathBuf,
    fiches: HashMap<String, HashMap<String, Fiche>>,
    /// Lignes pas encore écrites.
    tampon: Vec<u8>,
    attente: VecDeque<Attente>,
    /// Mes derniers médias envoyés : changer une légende oblige à renvoyer le message entier.
    medias: VecDeque<(String, wa::Message)>,
}

impl Fiche {
    fn est_de(&self, a: &Acteur) -> bool {
        match a {
            Acteur::Sur => true,
            Acteur::Personne(l) => !self.auteur.is_empty() && l.iter().any(|x| *x == self.auteur || *x == self.personne),
        }
    }
}

fn evenement(conv: &str, id: &str, g: Geste) -> Evenement {
    let (conv, id) = (conv.to_string(), id.to_string());
    match g {
        Geste::Retrait => Evenement::Supprime { conv: Some(conv), id },
        Geste::Texte(texte) => Evenement::Modifie { conv, id, texte },
    }
}

impl Registre {
    /// Une ligne JSON par message ; pour un même message, la dernière l'emporte.
    pub fn ouvrir(chemin: &Path) -> Self {
        let brut = std::fs::read_to_string(chemin).unwrap_or_default();
        let mut lignes: Vec<&str> = brut.lines().collect();
        if lignes.len() > MAX_FICHES {
            lignes.drain(..lignes.len() - MAX_FICHES / 2);
            if let Err(e) = ecrire_prive(chemin, (lignes.join("\n") + "\n").as_bytes()) {
                log::warn!("registre WhatsApp : {e}");
            }
        }
        let mut r = Self { chemin: chemin.into(), ..Default::default() };
        for (conv, id, f) in lignes.iter().filter_map(|l| serde_json::from_str::<(String, String, Fiche)>(l).ok()) {
            r.fiches.entry(conv).or_default().insert(id, f);
        }
        r
    }

    /// Ajoute au fichier ce qui a changé depuis la dernière fois.
    pub fn ecrire(&mut self) {
        if self.tampon.is_empty() {
            return;
        }
        let r = fichier_prive(&self.chemin)
            .and_then(|()| std::fs::OpenOptions::new().append(true).open(&self.chemin))
            .and_then(|mut f| f.write_all(&self.tampon));
        match r {
            Ok(()) => self.tampon.clear(),
            Err(e) => log::warn!("registre WhatsApp : {e}"),
        }
    }

    fn poser(&mut self, conv: &str, id: &str, f: Fiche) {
        if serde_json::to_writer(&mut self.tampon, &(conv, id, &f)).is_ok() {
            self.tampon.push(b'\n');
        }
        self.fiches.entry(conv.into()).or_default().insert(id.into(), f);
    }

    pub fn fiche(&self, conv: &str, id: &str) -> Option<&Fiche> {
        self.fiches.get(conv)?.get(id)
    }

    /// Enregistre un message reçu ou envoyé. Faux : ne pas le montrer (déjà supprimé, ou identifiant volé à quelqu'un d'autre).
    pub fn noter(&mut self, conv: &str, id: &str, mut f: Fiche) -> bool {
        if let Some(connue) = self.fiche(conv, id) {
            let meme = connue.auteur == f.auteur
                || (!f.auteur.is_empty() && connue.est_de(&Acteur::Personne(vec![f.auteur.clone(), f.personne.clone()])));
            return meme && !connue.retire;
        }
        f.retire = self.attente.iter().any(|a| a.conv == conv && a.id == id && a.geste == Geste::Retrait && f.est_de(&a.acteur));
        let visible = !f.retire;
        self.poser(conv, id, f);
        visible
    }

    /// Un geste sur un message : l'événement à émettre s'il est permis. Message inconnu : le geste attend.
    pub fn agir(&mut self, conv: &str, id: &str, acteur: Acteur, geste: Geste) -> Option<Evenement> {
        let sur = acteur == Acteur::Sur;
        match self.fiche(conv, id).cloned() {
            Some(f) if !f.est_de(&acteur) => return None,
            Some(mut f) => {
                if geste == Geste::Retrait && !f.retire {
                    f.retire = true;
                    self.poser(conv, id, f);
                }
            }
            None => {
                if self.attente.len() >= MAX_ATTENTE {
                    self.attente.pop_front();
                }
                self.attente.push_back(Attente { conv: conv.into(), id: id.into(), acteur, geste: geste.clone() });
                // La base peut connaître un message plus vieux que le registre : le geste sûr s'applique quand même.
                if !sur {
                    return None;
                }
            }
        }
        Some(evenement(conv, id, geste))
    }

    /// Modifications arrivées avant leur message, à émettre juste après lui.
    pub fn reprendre(&mut self, conv: &str, id: &str) -> Vec<Evenement> {
        let Some(f) = self.fiche(conv, id).cloned() else { return vec![] };
        let (vises, reste): (VecDeque<_>, _) = std::mem::take(&mut self.attente).into_iter().partition(|a| a.conv == conv && a.id == id);
        self.attente = reste;
        vises.into_iter().filter(|a| f.est_de(&a.acteur)).map(|a| evenement(conv, id, a.geste)).collect()
    }

    pub fn garder_media(&mut self, id: &str, m: wa::Message) {
        if self.medias.len() >= MAX_MEDIAS {
            self.medias.pop_front();
        }
        self.medias.push_back((id.into(), m));
    }

    pub fn media(&self, id: &str) -> Option<&wa::Message> {
        self.medias.iter().find(|m| m.0 == id).map(|m| &m.1)
    }
}

#[derive(Clone)]
pub struct Partage(Arc<Mutex<Registre>>);

impl Partage {
    pub fn new(r: Registre) -> Self {
        Self(Arc::new(Mutex::new(r)))
    }

    /// À ne pas garder pendant une attente réseau.
    pub fn prendre(&self) -> MutexGuard<'_, Registre> {
        verrou(&self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const G: &str = "1@g.us";

    fn de(a: &str) -> Fiche {
        Fiche { auteur: a.into(), personne: a.into(), ..Default::default() }
    }

    fn par(a: &str) -> Acteur {
        Acteur::Personne(vec![a.into()])
    }

    fn texte(t: &str) -> Geste {
        Geste::Texte(t.into())
    }

    fn supprime(id: &str) -> Evenement {
        Evenement::Supprime { conv: Some(G.into()), id: id.into() }
    }

    fn modifie(id: &str, t: &str) -> Evenement {
        Evenement::Modifie { conv: G.into(), id: id.into(), texte: t.into() }
    }

    #[test]
    fn seul_l_auteur_agit() {
        let mut r = Registre::default();
        assert!(r.noter(G, "A", Fiche { personne: "33@s.whatsapp.net".into(), ..de("7@lid") }));
        assert!(r.noter(G, "M", de("")));
        for id in ["A", "M"] {
            assert_eq!(r.agir(G, id, par("8@lid"), Geste::Retrait), None);
            assert_eq!(r.agir(G, id, par("8@lid"), texte("x")), None);
            assert_eq!(r.agir(G, id, par(""), texte("x")), None);
        }
        // Un message d'une autre conversation n'est pas visé.
        assert_eq!(r.agir("2@g.us", "A", par("7@lid"), Geste::Retrait), None);
        // L'auteur sous l'une ou l'autre de ses adresses.
        assert_eq!(r.agir(G, "A", par("7@lid"), texte("x")), Some(modifie("A", "x")));
        assert_eq!(r.agir(G, "A", par("33@s.whatsapp.net"), Geste::Retrait), Some(supprime("A")));
        assert_eq!(r.agir(G, "M", Acteur::Sur, Geste::Retrait), Some(supprime("M")));
        // Supprimé : une copie en retard ne le fait pas revenir.
        assert!(!r.noter(G, "A", de("7@lid")));
    }

    #[test]
    fn identifiant_vole_ignore() {
        let mut r = Registre::default();
        assert!(r.noter(G, "A", de("7@lid")));
        assert!(!r.noter(G, "A", de("8@lid")));
        assert!(r.noter(G, "A", de("7@lid")));
        assert_eq!(r.agir(G, "A", par("8@lid"), Geste::Retrait), None);
    }

    #[test]
    fn geste_avant_son_message() {
        let mut r = Registre::default();
        assert_eq!(r.agir(G, "A", par("7@lid"), Geste::Retrait), None);
        assert_eq!(r.agir(G, "B", par("7@lid"), texte("x")), None);
        assert_eq!(r.agir(G, "C", par("8@lid"), Geste::Retrait), None);
        assert!(!r.noter(G, "A", de("7@lid")));
        assert!(r.noter(G, "B", de("7@lid")));
        assert_eq!(r.reprendre(G, "B"), [modifie("B", "x")]);
        assert!(r.reprendre(G, "B").is_empty());
        // Demandé par un autre que l'auteur : le message reste.
        assert!(r.noter(G, "C", de("7@lid")));
        assert!(r.reprendre(G, "C").is_empty());
        for i in 0..MAX_ATTENTE * 2 {
            r.agir(G, &format!("x{i}"), par("7@lid"), Geste::Retrait);
        }
        assert_eq!(r.attente.len(), MAX_ATTENTE);
    }

    #[test]
    fn relu_apres_redemarrage() {
        let d = lazarus_core::medias::Medias::provisoire().dossier().to_path_buf();
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("registre");
        let mut r = Registre::ouvrir(&p);
        r.noter(G, "A\n\"", de("7@lid"));
        r.noter(G, "B", de(""));
        r.ecrire();
        r.agir(G, "B", Acteur::Sur, Geste::Retrait);
        r.ecrire();
        let r = Registre::ouvrir(&p);
        assert_eq!(r.fiche(G, "A\n\""), Some(&de("7@lid")));
        assert!(r.fiche(G, "B").unwrap().retire);
        std::fs::remove_dir_all(d).unwrap();
    }
}
