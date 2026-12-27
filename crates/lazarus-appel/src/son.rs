//! Micro et haut-parleur. Un fil par appel fait vivre le `Moteur` ; les fils du système ne font que remplir et vider deux
//! files courtes.
use crate::Reglages;
use crate::moteur::{Moteur, TAUX, TRAME};
use crate::tampon::Tampon;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// Son prêt d'avance pour le haut-parleur : quarante millisecondes, davantage si l'appareil en réclame plus d'un coup.
const AVANCE: usize = 4 * TRAME;
const AVANCE_MAX: usize = 20 * TRAME;
/// Trames du micro traitées entre deux passages au haut-parleur.
const PRISES: usize = 3;
/// Au-delà, le fil a pris du retard : mieux vaut perdre le passé (une demi-seconde).
const FILE: usize = 24_000;
/// Un casque débranché : nouvel essai avec ce qui reste.
pub(crate) const REPRISE: Duration = Duration::from_millis(700);

pub(crate) fn verrou<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) type File = Arc<Mutex<VecDeque<f32>>>;

/// Ce que l'audio échange avec la liaison.
pub struct Echange {
    pub envoi: mpsc::Sender<Vec<u8>>,
    pub tampon: Arc<Mutex<Tampon>>,
    pub reglages: Arc<Reglages>,
}

/// S'arrête quand on le lâche.
pub struct Fil(Arc<AtomicBool>);

impl Drop for Fil {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}

pub(crate) fn fil(nom: &str, f: impl FnOnce(&AtomicBool) + Send + 'static) -> Option<Fil> {
    let stop = Arc::new(AtomicBool::new(false));
    let s = stop.clone();
    match std::thread::Builder::new().name(nom.into()).spawn(move || f(&s)) {
        Ok(_) => Some(Fil(stop)),
        Err(e) => {
            log::error!("appel : fil du son : {e}");
            None
        }
    }
}

/// Change de fréquence d'échantillonnage, par interpolation.
struct Cadence {
    pas: f64,
    pos: f64,
    avant: f32,
}

impl Cadence {
    fn new(de: u32, vers: u32) -> Self {
        Self { pas: f64::from(de) / f64::from(vers), pos: 0.0, avant: 0.0 }
    }

    fn pousser(&mut self, x: f32, mut f: impl FnMut(f32)) {
        while self.pos < 1.0 {
            f(self.avant + (x - self.avant) * self.pos as f32);
            self.pos += self.pas;
        }
        self.pos -= 1.0;
        self.avant = x;
    }

    /// Un échantillon de sortie, en puisant dans `source` ce qu'il faut.
    fn tirer(&mut self, courant: &mut f32, mut source: impl FnMut() -> f32) -> f32 {
        while self.pos >= 1.0 {
            self.avant = *courant;
            *courant = source();
            self.pos -= 1.0;
        }
        let y = self.avant + (*courant - self.avant) * self.pos as f32;
        self.pos += self.pas;
        y
    }
}

/// Vide la file du haut-parleur. `manque` : échantillons réclamés trop tôt, une fois la lecture commencée.
fn puiser(file: File, manque: Arc<AtomicUsize>) -> impl FnMut() -> f32 + Send + 'static {
    let mut commence = false;
    move || match verrou(&file).pop_front() {
        Some(x) => {
            commence = true;
            x
        }
        None => {
            manque.fetch_add(usize::from(commence), Relaxed);
            0.0
        }
    }
}

/// Avance à tenir après avoir manqué de `n` échantillons : le nécessaire, par trames entières.
fn allonger(avance: usize, n: usize) -> usize {
    (avance + n.div_ceil(TRAME) * TRAME).min(AVANCE_MAX)
}

/// Une panne passagère (retard du fil) ne coupe rien ; un appareil disparu demande d'en ouvrir un autre.
fn surveiller(perdu: &Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    use cpal::ErrorKind as K;
    let perdu = perdu.clone();
    move |e| {
        if matches!(e.kind(), K::DeviceNotAvailable | K::StreamInvalidated | K::DeviceChanged | K::HostUnavailable) {
            perdu.store(true, Relaxed);
        }
        log::warn!("appel : son : {e}");
    }
}

macro_rules! selon_format {
    ($format:expr, $f:ident($($a:expr),*)) => {
        match $format {
            cpal::SampleFormat::F32 => $f::<f32>($($a),*),
            cpal::SampleFormat::I16 => $f::<i16>($($a),*),
            cpal::SampleFormat::I32 => $f::<i32>($($a),*),
            cpal::SampleFormat::U8 => $f::<u8>($($a),*),
            _ => None,
        }
    };
}

pub(crate) fn micro(file: &File, perdu: &Arc<AtomicBool>) -> Option<cpal::Stream> {
    let a = cpal::default_host().default_input_device()?;
    let c = a.default_input_config().ok()?;
    selon_format!(c.sample_format(), ecouter(&a, c.into(), file.clone(), perdu))
}

fn ecouter<T: cpal::SizedSample>(a: &cpal::Device, c: cpal::StreamConfig, file: File, perdu: &Arc<AtomicBool>) -> Option<cpal::Stream>
where
    f32: cpal::FromSample<T>,
{
    use cpal::Sample;
    let voies = usize::from(c.channels).max(1);
    let mut cadence = Cadence::new(c.sample_rate, TAUX);
    let lire = move |b: &[T], _: &cpal::InputCallbackInfo| {
        let mut f = verrou(&file);
        for v in b.chunks(voies) {
            let x = v.iter().map(|x| f32::from_sample(*x)).sum::<f32>() / voies as f32;
            cadence.pousser(x, |y| f.push_back(y));
        }
        let trop = f.len().saturating_sub(FILE);
        f.drain(..trop);
    };
    let s = a.build_input_stream(c, lire, surveiller(perdu), None).ok()?;
    s.play().ok()?;
    Some(s)
}

/// `source` : un échantillon à 48 kHz à chaque appel, depuis le fil du système.
fn haut_parleur<S: FnMut() -> f32 + Send + 'static>(source: S, perdu: &Arc<AtomicBool>) -> Option<cpal::Stream> {
    let a = cpal::default_host().default_output_device()?;
    let c = a.default_output_config().ok()?;
    selon_format!(c.sample_format(), jouer(&a, c.into(), source, perdu))
}

fn jouer<T: cpal::SizedSample + cpal::FromSample<f32>>(
    a: &cpal::Device,
    c: cpal::StreamConfig,
    mut source: impl FnMut() -> f32 + Send + 'static,
    perdu: &Arc<AtomicBool>,
) -> Option<cpal::Stream> {
    let voies = usize::from(c.channels).max(1);
    let (mut cadence, mut courant) = (Cadence::new(TAUX, c.sample_rate), 0.0);
    let rendre = move |b: &mut [T], _: &cpal::OutputCallbackInfo| {
        for v in b.chunks_mut(voies) {
            let x = T::from_sample(cadence.tirer(&mut courant, &mut source));
            v.iter_mut().enumerate().for_each(|(i, y)| *y = if i < 2 { x } else { T::EQUILIBRIUM });
        }
    };
    let s = a.build_output_stream(c, rendre, surveiller(perdu), None).ok()?;
    s.play().ok()?;
    Some(s)
}

/// Ouvre le micro et le haut-parleur, et fait passer la voix jusqu'à ce qu'on lâche le résultat.
pub fn parler(e: Echange) -> Option<Fil> {
    fil("appel", move |stop| {
        let mut moteur = match Moteur::new() {
            Ok(m) => m,
            Err(x) => return log::error!("appel : codeur : {x}"),
        };
        let (entree, sortie) = (File::default(), File::default());
        let (perdu, manque) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicUsize::new(0)));
        let mut avance = AVANCE;
        let ouvrir = || {
            let hp = haut_parleur(puiser(sortie.clone(), manque.clone()), &perdu);
            let m = micro(&entree, &perdu);
            e.reglages.sans_micro.store(m.is_none(), Relaxed);
            (m, hp)
        };
        let mut flux = ouvrir();
        let mut essai = Instant::now();
        // Sans micro, du silence part au rythme de l'horloge : l'autre voit que la liaison tient.
        let mut horloge = Instant::now();
        while !stop.load(Relaxed) {
            if (perdu.load(Relaxed) || flux.0.is_none() || flux.1.is_none()) && essai.elapsed() > REPRISE {
                perdu.store(false, Relaxed);
                // Fermer avant de rouvrir : certains systèmes ne prêtent le micro qu'une fois.
                drop(flux);
                flux = ouvrir();
                essai = Instant::now();
            }
            if verrou(&entree).len() >= TRAME {
                horloge = Instant::now();
            } else if horloge.elapsed() > Duration::from_millis(if flux.0.is_none() { 10 } else { 300 }) {
                horloge += Duration::from_millis(10);
                verrou(&entree).extend([0.0; TRAME]);
            }
            // Pas plus à la fois : sur un appareil trop lent, la voix de l'autre passe avant la mienne.
            for _ in 0..PRISES {
                let mut t = [0.0; TRAME];
                {
                    let mut f = verrou(&entree);
                    if f.len() < TRAME {
                        break;
                    }
                    t.iter_mut().zip(f.drain(..TRAME)).for_each(|(a, b)| *a = b);
                }
                let r = &e.reglages;
                if let Some(p) = moteur.capturer(&t, r.muet.load(Relaxed), r.deformer.load(Relaxed)) {
                    // Liaison bloquée : la voix en retard ne sert plus à rien.
                    let _ = e.envoi.try_send(p);
                }
            }
            if flux.1.is_some() {
                let n = manque.swap(0, Relaxed);
                if n > 0 && avance < AVANCE_MAX {
                    avance = allonger(avance, n);
                    log::info!("appel : {} ms d'avance", avance * 1000 / TAUX as usize);
                }
                while verrou(&sortie).len() < avance {
                    let t = moteur.rendre(&mut verrou(&e.tampon));
                    verrou(&sortie).extend(t);
                }
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    })
}

/// Fait sonner jusqu'à ce qu'on lâche le résultat. `entrant` : quelqu'un m'appelle ; sinon, la tonalité d'attente.
pub fn sonner(entrant: bool) -> Option<Fil> {
    fil("sonnerie", move |stop| {
        let mut i = 0u64;
        let note = move || {
            let t = i as f32 / TAUX as f32;
            i += 1;
            if entrant { carillon(t % 3.0) } else { attente(t % 5.0) }
        };
        let perdu = Arc::new(AtomicBool::new(false));
        let _flux = haut_parleur(note, &perdu);
        while !stop.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(20));
        }
    })
}

/// Quatre notes de lamellophone, puis un silence.
fn carillon(t: f32) -> f32 {
    [(0.0, 587.33), (0.18, 739.99), (0.36, 880.0), (0.72, 739.99)]
        .iter()
        .filter(|n| t >= n.0)
        .map(|(d, f)| {
            let t = t - d;
            let s = |k: f32| (std::f32::consts::TAU * f * k * t).sin();
            (s(1.0) + 0.35 * s(2.0) * (-9.0 * t).exp()) * (-5.0 * t).exp() * (t * 400.0).min(1.0) * 0.28
        })
        .sum()
}

fn attente(t: f32) -> f32 {
    let bord = (t.min(1.5 - t) * 60.0).clamp(0.0, 1.0);
    (std::f32::consts::TAU * 440.0 * t).sin() * bord * 0.06
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Un appareil qui réclame cent millisecondes d'un coup finit par les recevoir entières.
    #[test]
    fn avance_suit_l_appareil() {
        let (file, manque) = (File::default(), Arc::new(AtomicUsize::new(0)));
        let mut source = puiser(file.clone(), manque.clone());
        assert_eq!((source(), manque.load(Relaxed)), (0.0, 0), "rien n'est encore arrivé");
        let (mut avance, mut coupures) = (AVANCE, vec![]);
        for _ in 0..5 {
            let l = verrou(&file).len();
            verrou(&file).extend(vec![1.0; avance - l]);
            let _ = (0..10 * TRAME).map(|_| source()).sum::<f32>();
            let n = manque.swap(0, Relaxed);
            coupures.push(n);
            avance = allonger(avance, n);
        }
        assert_eq!(coupures, [6 * TRAME, 0, 0, 0, 0]);
        assert_eq!(allonger(AVANCE, usize::MAX / 2), AVANCE_MAX);
    }

    #[test]
    fn cadences() {
        for (de, vers) in [(44_100, 48_000), (16_000, 48_000), (96_000, 48_000), (48_000, 48_000)] {
            let onde = |i: usize, taux: u32| (i as f32 * 300.0 * std::f32::consts::TAU / taux as f32).sin();
            let (mut c, mut l) = (Cadence::new(de, vers), vec![]);
            (0..de as usize).for_each(|i| c.pousser(onde(i, de), |y| l.push(y)));
            assert!(l.len().abs_diff(vers as usize) <= 2, "{de} : {}", l.len());
            let (mut c, mut courant, mut i) = (Cadence::new(de, vers), 0.0, 0);
            let mut prises = 0u32;
            for _ in 0..vers {
                c.tirer(&mut courant, || {
                    i += 1;
                    prises += 1;
                    onde(i, de)
                });
            }
            assert!(prises.abs_diff(de) <= 2, "{de} : {prises}");
        }
        let (c, a) = ((0..144_000).map(|i| carillon(i as f32 / 48_000.0)), (0..240_000).map(|i| attente(i as f32 / 48_000.0)));
        assert!(c.chain(a).all(|x| x.abs() < 0.9));
    }
}
