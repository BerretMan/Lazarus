//! Liens dans les messages, et leur aperçu (titre, image, vidéo). Aller chercher un aperçu dit au site quelle adresse IP
//! s'y intéresse : c'est automatique pour les grands sites connus, et sur demande pour tous les autres.
use crate::base::{Base, Res};
use crate::connecteur::Emetteur;
use crate::modele::IdConv;
use reqwest::Url;
use rusqlite::params;
use std::collections::HashMap;

/// Va chercher sur le web, sans aucun compte. Réponses : `Evenement::Apercu` et `Evenement::Film`.
pub trait Web: Send {
    fn apercu(&self, e: Emetteur, conv: String, id: String, url: String);
    fn film(&self, e: Emetteur, conv: String, id: String, url: String);
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Apercu {
    pub url: String,
    pub site: String,
    pub titre: String,
    pub description: String,
    /// Noms donnés par `Medias::ranger`.
    pub image: Option<String>,
    pub film: Option<String>,
    /// Taille de l'image, 0 si inconnue.
    pub largeur: u32,
    pub hauteur: u32,
    /// La page montre une vidéo que `Web::film` sait aller chercher.
    pub lisible: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lien {
    pub url: String,
    pub hote: String,
    /// Site à l'aperçu automatique.
    pub connu: bool,
    pub lisible: bool,
}

const CONNUS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "instagram.com",
    "tiktok.com",
    "x.com",
    "twitter.com",
    "facebook.com",
    "fb.watch",
    "threads.net",
    "threads.com",
    "reddit.com",
    "redd.it",
    "bsky.app",
    "twitch.tv",
    "spotify.com",
    "deezer.com",
    "soundcloud.com",
    "music.apple.com",
    "vimeo.com",
    "dailymotion.com",
    "pinterest.com",
    "pinterest.fr",
    "pin.it",
    "linkedin.com",
    "wikipedia.org",
    "github.com",
    "steampowered.com",
    "netflix.com",
    "imdb.com",
    "allocine.fr",
    "leboncoin.fr",
    "amazon.fr",
    "amazon.com",
    "vinted.fr",
    "lemonde.fr",
    "lefigaro.fr",
    "liberation.fr",
    "francetvinfo.fr",
    "20minutes.fr",
    "bfmtv.com",
    "lequipe.fr",
    "leparisien.fr",
    "ouest-france.fr",
    "bbc.com",
    "bbc.co.uk",
    "theguardian.com",
    "nytimes.com",
];

fn du_domaine(h: &str, d: &str) -> bool {
    h.strip_suffix(d).is_some_and(|p| p.is_empty() || p.ends_with('.'))
}

/// Adresse sans piège : https, un vrai nom de serveur, aucun identifiant ni port.
pub fn sure(u: &Url) -> bool {
    // Une adresse IP n'a pas de lettre à la fin ; une IPv6 est entre crochets.
    let nom = u.host_str().is_some_and(|h| h.contains('.') && h.ends_with(|c: char| c.is_ascii_alphabetic()));
    nom && u.scheme() == "https" && u.port().is_none() && u.username().is_empty() && u.password().is_none()
}

pub fn connu(u: &Url) -> bool {
    sure(u) && u.host_str().is_some_and(|h| CONNUS.iter().any(|d| du_domaine(h, d)))
}

/// Code d'une publication Instagram, et si c'est à coup sûr une vidéo.
pub fn instagram(u: &Url) -> Option<(String, bool)> {
    if !u.host_str().is_some_and(|h| du_domaine(h, "instagram.com")) {
        return None;
    }
    let mut s = u.path_segments()?.skip_while(|s| !["p", "reel", "reels", "tv"].contains(s));
    let genre = s.next()?;
    let code = s.next()?;
    let sain = (5..=64).contains(&code.len()) && code.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b));
    sain.then(|| (code.to_string(), genre != "p"))
}

/// Premier lien d'un message.
pub fn premier(texte: &str) -> Option<Lien> {
    let mut reste = texte;
    loop {
        let i = [reste.find("https://"), reste.find("http://")].into_iter().flatten().min()?;
        let suite = &reste[i..];
        let fin = suite.find(|c: char| c.is_whitespace() || c.is_control() || "<>\"«»“”".contains(c)).unwrap_or(suite.len());
        let mut mot = suite[..fin].trim_end_matches(['.', ',', ';', ':', '!', '?', '\'', '’', '*', '…']);
        // Une parenthèse fermante n'appartient au lien que s'il l'a ouverte.
        while mot.ends_with(')') && mot.matches(')').count() > mot.matches('(').count() {
            mot = mot[..mot.len() - 1].trim_end_matches(['.', ',', ';', ':', '!', '?']);
        }
        if let Some(u) = Url::parse(mot).ok().filter(|_| mot.len() <= 2000)
            && let Some(h) = u.host_str().filter(|h| h.contains('.'))
        {
            let hote = h.strip_prefix("www.").unwrap_or(h).to_string();
            return Some(Lien { hote, connu: connu(&u), lisible: sure(&u) && instagram(&u).is_some_and(|x| x.1), url: u.to_string() });
        }
        reste = &suite[suite.find("//")? + 2..];
    }
}

impl Base {
    /// Aperçus d'une conversation, par message.
    pub fn apercus(&self, c: &IdConv) -> Res<HashMap<String, Apercu>> {
        let sql = "SELECT message,url,site,titre,description,image,film,large,haut,lisible FROM apercus WHERE reseau=?1 AND conv=?2";
        let fichier = |f: String| Some(f).filter(|f| !f.is_empty());
        let mut s = self.cx.prepare_cached(sql)?;
        s.query_map(params![c.reseau.cle(), c.id], |r| {
            let a = Apercu {
                url: r.get(1)?,
                site: r.get(2)?,
                titre: r.get(3)?,
                description: r.get(4)?,
                image: fichier(r.get(5)?),
                film: fichier(r.get(6)?),
                largeur: r.get(7)?,
                hauteur: r.get(8)?,
                lisible: r.get(9)?,
            };
            Ok((r.get(0)?, a))
        })?
        .collect()
    }

    /// Range l'aperçu d'un message, à la place du précédent. Le message a pu disparaître entre-temps.
    pub fn garder_apercu(&self, c: &IdConv, id: &str, a: &Apercu) -> Res<()> {
        self.oublier_apercu(c, id)?;
        let n = self.cx.execute(
            "INSERT INTO apercus SELECT reseau,conv,id,?4,?5,?6,?7,?8,?9,?10,?11,?12 FROM messages WHERE reseau=?1 AND conv=?2 AND id=?3",
            params![
                c.reseau.cle(),
                c.id,
                id,
                a.url,
                a.site,
                a.titre,
                a.description,
                a.image.as_deref().unwrap_or_default(),
                a.film.as_deref().unwrap_or_default(),
                a.largeur,
                a.hauteur,
                a.lisible
            ],
        )?;
        if n == 0 {
            [&a.image, &a.film].into_iter().flatten().for_each(|f| self.medias.supprimer(f));
        }
        Ok(())
    }

    pub fn garder_film(&self, c: &IdConv, id: &str, fichier: &str) -> Res<()> {
        let n = self.cx.execute(
            "UPDATE apercus SET film=?4 WHERE reseau=?1 AND conv=?2 AND message=?3 AND film=''",
            params![c.reseau.cle(), c.id, id, fichier],
        )?;
        if n == 0 {
            self.medias.supprimer(fichier);
        }
        Ok(())
    }

    /// Efface l'aperçu d'un message et ses fichiers.
    pub fn oublier_apercu(&self, c: &IdConv, id: &str) -> Res<()> {
        let sql = "DELETE FROM apercus WHERE reseau=?1 AND conv=?2 AND message=?3 RETURNING image,film";
        let l: Vec<[String; 2]> = self
            .cx
            .prepare_cached(sql)?
            .query_map(params![c.reseau.cle(), c.id, id], |r| Ok([r.get(0)?, r.get(1)?]))?
            .collect::<Res<_>>()?;
        l.iter().flatten().filter(|f| !f.is_empty()).for_each(|f| self.medias.supprimer(f));
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn liens_reperes() {
        for (t, url) in [
            ("regarde https://www.youtube.com/watch?v=abc.", "https://www.youtube.com/watch?v=abc"),
            ("(https://fr.wikipedia.org/wiki/Lyon_(homonymie))", "https://fr.wikipedia.org/wiki/Lyon_(homonymie)"),
            ("« https://exemple.fr/a », tu vois ?", "https://exemple.fr/a"),
            ("https:// puis https://b.fr", "https://b.fr/"),
            ("http://vieux.fr/x!", "http://vieux.fr/x"),
        ] {
            assert_eq!(premier(t).unwrap().url, url, "{t}");
        }
        for t in ["rien", "https://", "https://localhost/x", "exemple.fr", "ftp://a.fr"] {
            assert_eq!(premier(t), None, "{t}");
        }
    }

    #[test]
    fn automatique_seulement_pour_les_sites_connus() {
        let l = |t: &str| premier(t).unwrap();
        assert!(l("https://youtu.be/x").connu && l("https://vm.tiktok.com/x").connu);
        for t in [
            "https://exemple.fr/",
            "https://fauxyoutube.com/",
            "https://youtube.com.pirate.fr/",
            "http://youtube.com/",
            "https://youtube.com:8443/",
            "https://youtube.com@pirate.fr/",
            "https://192.168.1.1/",
        ] {
            assert!(!l(t).connu, "{t}");
        }
    }

    #[test]
    fn codes_instagram() {
        let c = |u: &str| instagram(&Url::parse(u).unwrap());
        assert_eq!(c("https://www.instagram.com/reel/CDUMkliABpa/?igsh=1"), Some(("CDUMkliABpa".into(), true)));
        assert_eq!(c("https://www.instagram.com/zoe/reel/CDUMkliABpa/"), Some(("CDUMkliABpa".into(), true)));
        assert_eq!(c("https://instagram.com/p/CDUMkliABpa"), Some(("CDUMkliABpa".into(), false)));
        for u in ["https://www.instagram.com/zoe/", "https://www.instagram.com/reel/a%22b%22c%22/", "https://pirate.fr/reel/CDUMkliABpa/"] {
            assert_eq!(c(u), None, "{u}");
        }
    }
}
