//! Appels entre contacts Lazarus : ce qui voyage dans les messages chiffrés pour ouvrir ou fermer un appel. La voix, elle,
//! passe par une liaison directe (`lazarus-appel`).
use serde::{Deserialize, Serialize};

/// Un appel resté sans réponse s'arrête de lui-même (millisecondes). Une offre plus ancienne ne sonne pas.
pub const SONNERIE: i64 = 45_000;
/// Préfixe des lignes d'appel dans une conversation : elles n'existent que sur mes appareils.
pub const LIGNE: &str = "appel:";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Signal {
    /// Numéro de l'appel, choisi au hasard par celui qui appelle.
    pub id: String,
    /// Présente : ça sonne. Absente : cet appel est fini.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offre: Option<Offre>,
    /// Fini parce que la personne est déjà en ligne.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub occupe: bool,
}

/// De quoi joindre l'appelant, une seule fois : la clé et le secret ne servent qu'à cet appel.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Offre {
    /// Clé publique et adresses de la liaison (`EndpointAddr` d'iroh, en JSON).
    pub adresse: String,
    pub secret: String,
}

impl Signal {
    pub fn fin(id: &str) -> Self {
        Self { id: id.into(), offre: None, occupe: false }
    }

    /// Un numéro ou une adresse démesurés viennent d'un pair défaillant.
    pub fn valide(&self) -> bool {
        let hexa = |s: &str| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit());
        hexa(&self.id) && self.offre.as_ref().is_none_or(|o| hexa(&o.secret) && (1..=8192).contains(&o.adresse.len()))
    }
}

/// Pas de `derive(Debug)` : l'adresse et le secret ne vont pas dans un journal.
impl std::fmt::Debug for Signal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(if self.offre.is_some() { "Signal(offre)" } else { "Signal(fin)" })
    }
}

/// Ce que le connecteur dit des appels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Nouvelle {
    /// `age` : millisecondes depuis l'envoi, d'après l'horloge de l'autre.
    Recu { conv: String, signal: Signal, age: i64 },
    /// L'offre de cet appel n'a pas pu partir. La raison est donnée à part (`Evenement::Avis`).
    NonParti { id: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signaux() {
        let h = "0123456789abcdef0123456789abcdef".to_string();
        let mut s = Signal { id: h.clone(), offre: Some(Offre { adresse: "{}".into(), secret: h.clone() }), occupe: false };
        assert!(s.valide());
        assert!(!format!("{s:?}").contains(&h));
        assert!(Signal::fin(&h).valide());
        assert!(!Signal::fin("../../x").valide());
        s.offre.as_mut().unwrap().adresse = "a".repeat(9000);
        assert!(!s.valide());
        // Un champ ajouté plus tard ne doit pas faire perdre la fin d'un appel.
        let f: Signal = serde_json::from_str(&format!(r#"{{"id":"{h}","video":true}}"#)).unwrap();
        assert_eq!(f, Signal::fin(&h));
    }
}
