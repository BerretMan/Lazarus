//! Voix déformée : un vocodeur. On ne garde de la voix que son énergie dans des bandes de fréquences, au fil du temps, et
//! on s'en sert pour façonner un son artificiel de hauteur fixe. La mélodie de la voix, sa hauteur et le détail de son
//! timbre ne sont jamais envoyés : contrairement à une voix simplement rendue plus grave, on ne peut pas revenir en arrière
//! en la rejouant plus aiguë. Le débit, les mots et l'accent, eux, restent.
use std::f32::consts::{PI, TAU};

const TAUX: f32 = 48_000.0;
const BANDES: usize = 26;
const BASSE: f32 = 110.0;
const HAUTE: f32 = 7_600.0;
/// Résonances déplacées vers le grave : la taille apparente de la personne change.
const GLISSER: f32 = 0.87;
/// Hauteur de la voix artificielle, en hertz.
const HAUTEUR: f32 = 92.0;
/// Suivi des enveloppes : assez lent pour ne pas laisser passer les vibrations de la vraie voix.
const SUIVI: f32 = 28.0;

#[derive(Clone, Copy, Default)]
struct Filtre {
    b0: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Filtre {
    /// Passe-bande, gain 1 au centre.
    fn bande(f: f32, q: f32) -> Self {
        let w = TAU * f / TAUX;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self { b0: alpha / a0, b2: -alpha / a0, a1: -2.0 * w.cos() / a0, a2: (1.0 - alpha) / a0, z1: 0.0, z2: 0.0 }
    }

    fn passer(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.z2 - self.a1 * y;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

struct Bande {
    analyse: [Filtre; 2],
    synthese: [Filtre; 2],
    enveloppe: [f32; 2],
    /// Puissance du son artificiel dans cette bande, pour l'égaliser.
    puissance: f32,
    centre: f32,
}

pub struct Voix {
    bandes: Vec<Bande>,
    suivi: f32,
    phase: f32,
    graine: u32,
    /// Part de souffle : consonnes, chuchotement.
    souffle: f32,
}

impl Default for Voix {
    fn default() -> Self {
        let mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
        let hertz = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
        let pas = (mel(HAUTE) - mel(BASSE)) / (BANDES - 1) as f32;
        let bandes = (0..BANDES)
            .map(|i| {
                let m = mel(BASSE) + pas * i as f32;
                let (f, large) = (hertz(m), hertz(m + pas / 2.0) - hertz(m - pas / 2.0));
                // Deux filtres à la suite resserrent la bande : on part plus large.
                let q = (f / large * 0.64).max(0.5);
                Bande {
                    analyse: [Filtre::bande(f, q); 2],
                    synthese: [Filtre::bande(f * GLISSER, q); 2],
                    enveloppe: [0.0; 2],
                    puissance: 1e-4,
                    centre: f,
                }
            })
            .collect();
        Self { bandes, suivi: 1.0 - (-TAU * SUIVI / TAUX).exp(), phase: 0.0, graine: 0x9E37_79B9, souffle: 0.0 }
    }
}

impl Voix {
    /// Sur place, sans délai. 48 kHz, une voie.
    pub fn traiter(&mut self, son: &mut [f32]) {
        // Aucun détail de timbre n'est déduit : seul le partage entre graves et aigus décide du souffle.
        let (mut graves, mut aigus) = (0.0, 0.0);
        for b in &self.bandes {
            if b.centre < 1000.0 {
                graves += b.enveloppe[1];
            } else if b.centre > 3000.0 {
                aigus += b.enveloppe[1];
            }
        }
        let voulu = (aigus / (graves + aigus + 1e-6) * 2.2 - 0.6).clamp(0.0, 1.0);
        self.souffle += (voulu - self.souffle) * 0.5;
        for x in son {
            self.phase = (self.phase + HAUTEUR / TAUX).fract();
            // Dents de scie adoucies : riches en harmoniques, sans clic.
            let scie = 1.0 - 2.0 * self.phase + (PI * self.phase).cos().powi(15);
            self.graine ^= self.graine << 13;
            self.graine ^= self.graine >> 17;
            self.graine ^= self.graine << 5;
            let bruit = self.graine as f32 / u32::MAX as f32 * 2.0 - 1.0;
            let mut y = 0.0;
            for b in &mut self.bandes {
                let [f, g] = &mut b.analyse;
                let v = g.passer(f.passer(*x)).abs();
                b.enveloppe[0] += (v - b.enveloppe[0]) * self.suivi;
                b.enveloppe[1] += (b.enveloppe[0] - b.enveloppe[1]) * self.suivi;
                let s = (self.souffle + ((b.centre - 3500.0) / 4000.0).clamp(0.0, 0.5)).min(1.0);
                let porteuse = scie * (1.0 - s) + bruit * s;
                let [f, g] = &mut b.synthese;
                let c = g.passer(f.passer(porteuse));
                b.puissance += (c * c - b.puissance) * 0.0005;
                y += b.enveloppe[1] * c / (b.puissance + 1e-7).sqrt();
            }
            *x = (y * 1.8).tanh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Voyelle synthétique : des impulsions à `f0` dans deux résonances.
    fn voyelle(f0: f32, n: usize) -> Vec<f32> {
        let mut r = [Filtre::bande(600.0, 6.0), Filtre::bande(1400.0, 8.0)];
        let mut phase = 0.0;
        (0..n)
            .map(|_| {
                phase += f0 / TAUX;
                let x = if phase >= 1.0 { 6.0 } else { 0.0 };
                phase = f32::fract(phase);
                r[0].passer(x) + 0.7 * r[1].passer(x)
            })
            .collect()
    }

    /// Hauteur dominante, par autocorrélation.
    fn hauteur(s: &[f32]) -> f32 {
        let s = &s[s.len() / 2..];
        let n = s.len() - 700;
        let c = |d: usize| (0..n).map(|i| s[i] * s[i + d]).sum::<f32>();
        let l: Vec<f32> = (160..700).map(c).collect();
        // Le premier sommet : les suivants sont ses multiples.
        let seuil = l.iter().copied().fold(f32::MIN, f32::max) * 0.9;
        let d = 160 + (1..l.len() - 1).find(|&i| l[i] >= seuil && l[i] >= l[i - 1] && l[i] >= l[i + 1]).unwrap();
        TAUX / d as f32
    }

    fn force(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
    }

    #[test]
    fn hauteur_de_la_voix_effacee() {
        for f0 in [110.0, 165.0, 240.0] {
            let avant = voyelle(f0, 24_000);
            assert!((hauteur(&avant) - f0).abs() < 4.0);
            let mut apres = avant.clone();
            let mut v = Voix::default();
            apres.chunks_mut(480).for_each(|t| v.traiter(t));
            let h = hauteur(&apres);
            assert!((h - HAUTEUR).abs() < 2.0, "{f0} Hz donne {h} Hz");
            let r = force(&apres[12_000..]) / force(&avant[12_000..]);
            assert!((0.4..2.5).contains(&r), "niveau changé : {r}");
        }
    }

    #[test]
    fn silence_et_son_extreme() {
        let mut v = Voix::default();
        let mut s = vec![0.0; 9600];
        v.traiter(&mut s);
        assert!(force(&s) < 1e-3);
        let mut s: Vec<f32> = (0..9600).map(|i| if i % 50 < 25 { 1.0 } else { -1.0 }).collect();
        v.traiter(&mut s);
        assert!(s.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        s.fill(0.0);
        v.traiter(&mut s);
        assert!(force(&s[4800..]) < 0.01, "le son ne s'éteint pas");
    }
}
