//! Remet dans l'ordre les paquets de voix et absorbe leur retard : le plus petit délai qui évite les coupures.
use std::collections::BTreeMap;

const MIN: usize = 2;
const MAX: usize = 10;
/// Au-delà, le pair a recommencé à compter ou se moque de nous.
const SAUT: u32 = 500;
const GARDES: usize = 50;
/// Trames inventées de suite avant de se taire.
const COMBLER: u32 = 4;
/// Un trou plus long n'est pas comblé : on reprend au présent.
const TROU: u32 = 5;

#[derive(Debug, PartialEq, Eq)]
pub enum Pris {
    Paquet(Vec<u8>),
    /// Perdu ou en retard ; le paquet suivant, s'il est là, permet de le reconstituer en partie.
    Perdu(Option<Vec<u8>>),
    Rien,
}

pub struct Tampon {
    paquets: BTreeMap<u32, Vec<u8>>,
    /// `None` : attend d'avoir assez d'avance.
    prochain: Option<u32>,
    /// Paquets d'avance voulus.
    cible: usize,
    vides: u32,
    /// Prises depuis le dernier ajustement.
    calme: u32,
}

impl Default for Tampon {
    fn default() -> Self {
        Self { paquets: BTreeMap::new(), prochain: None, cible: 3, vides: 0, calme: 0 }
    }
}

impl Tampon {
    pub fn ajouter(&mut self, n: u32, p: Vec<u8>) {
        if let Some(x) = self.prochain {
            if n < x && x - n < SAUT {
                return; // trop tard
            }
            if n.abs_diff(x) >= SAUT {
                self.paquets.clear();
                self.prochain = None;
            }
        }
        self.paquets.insert(n, p);
        while self.paquets.len() > GARDES {
            self.paquets.pop_first();
        }
    }

    /// Vingt millisecondes de voix.
    pub fn prendre(&mut self) -> Pris {
        let premier = self.paquets.first_key_value().map(|(n, _)| *n);
        let mut n = match (self.prochain, premier) {
            (None, Some(p)) if self.paquets.len() >= self.cible => p,
            (None, _) => return Pris::Rien,
            (Some(n), Some(p)) if p > n && p - n > TROU => p,
            (Some(n), _) => n,
        };
        self.calme += 1;
        if self.paquets.is_empty() {
            self.vides += 1;
            self.calme = 0;
            self.prochain = Some(n);
            if self.vides <= COMBLER {
                return Pris::Perdu(None);
            }
            self.prochain = None;
            self.cible = (self.cible + 1).min(MAX);
            return Pris::Rien;
        }
        self.vides = 0;
        // Trop d'avance, c'est du retard pour l'oreille : une trame sautée de temps en temps.
        if self.paquets.len() > self.cible + 2 && self.calme.is_multiple_of(10) {
            self.paquets.remove(&n);
            n = n.saturating_add(1);
        }
        if self.calme >= 500 {
            (self.calme, self.cible) = (0, (self.cible - 1).max(MIN));
        }
        self.prochain = Some(n.saturating_add(1));
        match self.paquets.remove(&n) {
            Some(p) => Pris::Paquet(p),
            None => Pris::Perdu(self.paquets.get(&n.saturating_add(1)).cloned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(n: u32) -> Vec<u8> {
        n.to_be_bytes().to_vec()
    }

    #[test]
    fn ordre_perte_et_doublon() {
        let mut t = Tampon::default();
        assert_eq!(t.prendre(), Pris::Rien);
        for n in [11, 10, 13, 10] {
            t.ajouter(n, p(n));
        }
        assert_eq!(t.prendre(), Pris::Paquet(p(10)));
        assert_eq!(t.prendre(), Pris::Paquet(p(11)));
        assert_eq!(t.prendre(), Pris::Perdu(Some(p(13))));
        t.ajouter(12, p(12)); // trop tard
        assert_eq!(t.prendre(), Pris::Paquet(p(13)));
        assert_eq!(t.prendre(), Pris::Perdu(None));
        t.ajouter(14, p(14)); // un simple retard ne perd rien
        assert_eq!(t.prendre(), Pris::Paquet(p(14)));
    }

    #[test]
    fn coupure_puis_reprise_au_present() {
        let mut t = Tampon::default();
        (0..3).for_each(|n| t.ajouter(n, p(n)));
        (0..3).for_each(|n| assert_eq!(t.prendre(), Pris::Paquet(p(n))));
        (0..COMBLER).for_each(|_| assert_eq!(t.prendre(), Pris::Perdu(None)));
        assert_eq!(t.prendre(), Pris::Rien);
        (90..93).for_each(|n| t.ajouter(n, p(n)));
        assert_eq!(t.prendre(), Pris::Rien, "la coupure a demandé plus d'avance");
        t.ajouter(93, p(93));
        assert_eq!(t.prendre(), Pris::Paquet(p(90)));
        // L'autre recommence à compter.
        (5000..5004).for_each(|n| t.ajouter(n, p(n)));
        assert_eq!(t.prendre(), Pris::Paquet(p(5000)));
        t.ajouter(u32::MAX, p(1));
        t.ajouter(u32::MAX - 1, p(1));
        (0..60).for_each(|_| drop(t.prendre()));
    }

    /// Une rafale en retard ne laisse pas un délai qui dure.
    #[test]
    fn retard_resorbe() {
        let mut t = Tampon::default();
        (0..30).for_each(|n| t.ajouter(n, p(n)));
        for n in 30..700 {
            t.prendre();
            t.ajouter(n, p(n));
        }
        assert!(t.paquets.len() <= t.cible + 3, "{} paquets d'avance", t.paquets.len());
    }
}
