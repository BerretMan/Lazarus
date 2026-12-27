//! Du micro au paquet, et du paquet au haut-parleur. 48 kHz, une voie, par trames de dix millisecondes. Sans matériel : le
//! son est lu et joué par `son`.
use crate::tampon::{Pris, Tampon};
use crate::voix::Voix;
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use sonora::config::{AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};
use std::collections::VecDeque;

pub const TAUX: u32 = 48_000;
pub const TRAME: usize = 480;
/// Vingt millisecondes par paquet.
const PAQUET: usize = 2 * TRAME;
const DEBIT: i32 = 32_000;

fn traitement(echo: bool) -> AudioProcessing {
    let config = Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: echo.then(EchoCanceller::default),
        noise_suppression: Some(NoiseSuppression::default()),
        gain_controller2: Some(GainController2 { adaptive_digital: Some(AdaptiveDigital::default()), ..Default::default() }),
        ..Default::default()
    };
    let f = StreamConfig::new(TAUX, 1);
    AudioProcessing::builder().config(config).capture_config(f).render_config(f).build()
}

/// Voix du micro sans bruit de fond, à un niveau confortable. Pour un enregistrement, où rien d'autre ne joue.
pub struct Propre(AudioProcessing);

impl Propre {
    pub fn new() -> Self {
        Self(traitement(false))
    }

    pub fn passer(&mut self, son: &[f32; TRAME]) -> [f32; TRAME] {
        let mut net = [0.0; TRAME];
        if self.0.process_capture_f32(&[son], &mut [&mut net]).is_err() {
            net = *son;
        }
        net
    }
}

pub struct Moteur {
    apm: AudioProcessing,
    voix: Voix,
    codeur: Encoder,
    decodeur: Decoder,
    n: u32,
    attente: Vec<f32>,
    pret: VecDeque<f32>,
}

impl Moteur {
    pub fn new() -> Result<Self, opus::Error> {
        let mut codeur = Encoder::new(TAUX, Channels::Mono, Application::Voip)?;
        codeur.set_bitrate(Bitrate::Bits(DEBIT))?;
        // Débit constant : la taille des paquets, visible malgré le chiffrement, ne dit rien de ce qui se dit.
        codeur.set_vbr(false)?;
        codeur.set_inband_fec(true)?;
        codeur.set_packet_loss_perc(10)?;
        let decodeur = Decoder::new(TAUX, Channels::Mono)?;
        Ok(Self {
            apm: traitement(true),
            voix: Voix::default(),
            codeur,
            decodeur,
            n: 0,
            attente: Vec::with_capacity(PAQUET),
            pret: VecDeque::new(),
        })
    }

    /// Une trame du micro ; rend un paquet une fois sur deux. Micro coupé : du silence part au même rythme.
    pub fn capturer(&mut self, son: &[f32; TRAME], muet: bool, deformer: bool) -> Option<Vec<u8>> {
        let mut net = [0.0; TRAME];
        if self.apm.process_capture_f32(&[son], &mut [&mut net]).is_err() {
            net = *son;
        }
        if deformer {
            self.voix.traiter(&mut net);
        }
        if muet {
            net.fill(0.0);
        }
        self.attente.extend(net);
        if self.attente.len() < PAQUET {
            return None;
        }
        let mut b = [0; 1000];
        let r = self.codeur.encode_float(&self.attente, &mut b);
        self.attente.clear();
        let mut p = self.n.to_be_bytes().to_vec();
        self.n = self.n.wrapping_add(1);
        p.extend_from_slice(&b[..r.ok()?]);
        Some(p)
    }

    /// Une trame à jouer. Elle sert aussi de référence à l'anti-écho.
    pub fn rendre(&mut self, t: &mut Tampon) -> [f32; TRAME] {
        while self.pret.len() < TRAME {
            let mut s = [0.0; PAQUET];
            let r = match t.prendre() {
                Pris::Paquet(p) => match self.decodeur.decode_float(&p, &mut s, false) {
                    Ok(PAQUET) => Ok(PAQUET),
                    _ => self.decodeur.decode_float(&[], &mut s, false),
                },
                Pris::Perdu(suivant) => self.decodeur.decode_float(suivant.as_deref().unwrap_or_default(), &mut s, suivant.is_some()),
                Pris::Rien => Ok(0),
            };
            if r.is_err() {
                s.fill(0.0);
            }
            self.pret.extend(s);
        }
        let mut son = [0.0; TRAME];
        son.iter_mut().zip(self.pret.drain(..TRAME)).for_each(|(a, b)| *a = b.clamp(-1.0, 1.0));
        let mut sortie = [0.0; TRAME];
        let _ = self.apm.process_render_f32(&[&son], &mut [&mut sortie]);
        son
    }
}

/// Sépare un paquet reçu : son rang et la voix.
pub fn ouvrir(p: &[u8]) -> Option<(u32, Vec<u8>)> {
    let (n, v) = p.split_first_chunk::<4>()?;
    (1..=1000).contains(&v.len()).then(|| (u32::from_be_bytes(*n), v.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn force(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
    }

    /// Son proche d'une voix : une fondamentale qui varie, modulée comme des syllabes.
    fn parole(i: usize) -> f32 {
        let t = i as f32 / TAUX as f32;
        let f = 140.0 + 20.0 * (t * 3.0).sin();
        let syllabe = (t * 4.0 * std::f32::consts::TAU).sin().max(0.0);
        (1..8).map(|h| (t * f * h as f32 * std::f32::consts::TAU).sin() / h as f32).sum::<f32>() * 0.15 * syllabe
    }

    fn trame(k: usize) -> [f32; TRAME] {
        std::array::from_fn(|i| parole(k * TRAME + i))
    }

    fn passer(perdre: impl Fn(u32) -> bool, muet: bool, deformer: bool) -> (Vec<f32>, HashSetTailles) {
        let (mut a, mut b) = (Moteur::new().unwrap(), Moteur::new().unwrap());
        let (mut t, mut s, mut tailles) = (Tampon::default(), vec![], HashSetTailles::new());
        for k in 0..300 {
            if let Some(p) = a.capturer(&trame(k), muet, deformer) {
                tailles.insert(p.len());
                let (n, v) = ouvrir(&p).unwrap();
                if !perdre(n) {
                    t.ajouter(n, v);
                }
            }
            s.extend(b.rendre(&mut t));
        }
        (s, tailles)
    }
    type HashSetTailles = std::collections::HashSet<usize>;

    #[test]
    fn voix_transmise_malgre_des_pertes() {
        for (perte, deformer) in [(0, false), (10, false), (0, true)] {
            let (s, tailles) = passer(|n| perte > 0 && n % perte == 7, false, deformer);
            assert!(force(&s[48_000..]) > 0.02, "perte {perte}, déformée {deformer} : {}", force(&s[48_000..]));
            assert_eq!(tailles.len(), 1, "la taille des paquets trahirait la voix");
        }
    }

    #[test]
    fn muet_et_paquets_absurdes() {
        let (s, tailles) = passer(|_| false, true, false);
        assert!(force(&s) < 1e-3);
        assert_eq!(tailles.len(), 1);
        let (mut m, mut t) = (Moteur::new().unwrap(), Tampon::default());
        (0..20u32).for_each(|n| t.ajouter(n, (0..n as u8 * 9 + 1).map(|x| x.wrapping_mul(37) ^ n as u8).collect()));
        (0..60).for_each(|_| assert!(m.rendre(&mut t).iter().all(|x| x.is_finite())));
        assert!(ouvrir(&[0; 4]).is_none() && ouvrir(&[0; 2000]).is_none() && ouvrir(&[]).is_none());
    }

    /// Le haut-parleur revient dans le micro : presque rien n'en repart.
    #[test]
    fn echo_retire() {
        let (mut a, mut b) = (Moteur::new().unwrap(), Moteur::new().unwrap());
        let mut t = Tampon::default();
        let mut retour = Tampon::default();
        let mut air: VecDeque<f32> = vec![0.0; TRAME * 4].into();
        let mut c = Moteur::new().unwrap();
        let (mut echo, mut brut) = (vec![], vec![]);
        for k in 0..800 {
            if let Some((n, v)) = a.capturer(&trame(k), false, false).and_then(|p| ouvrir(&p)) {
                t.ajouter(n, v);
            }
            air.extend(b.rendre(&mut t).map(|x| x * 0.5));
            let micro: [f32; TRAME] = std::array::from_fn(|_| air.pop_front().unwrap());
            brut.extend(micro);
            if let Some((n, v)) = b.capturer(&micro, false, false).and_then(|p| ouvrir(&p)) {
                retour.ajouter(n, v);
            }
            echo.extend(c.rendre(&mut retour));
        }
        let (e, m) = (force(&echo[echo.len() / 2..]), force(&brut[brut.len() / 2..]));
        assert!(e < m * 0.1, "écho {e}, micro {m}");
    }
}
