//! Deux téléphones, une vraie liaison QUIC sur cette machine, et un faux micro. Les messages chiffrés sont remplacés par un
//! passage de main en main.
use super::*;
use crate::moteur::{Moteur, TRAME};
use std::sync::Mutex;

const ALICE: &str = "alice";
const BOB: &str = "bob";

type Oreille = Arc<Mutex<Vec<f32>>>;

/// Micro qui émet une note, haut-parleur qui retient ce qu'il joue.
fn faux_son(note: f32, oreille: Oreille) -> impl Fn(Echange) -> Option<Fil> + Send + Sync {
    move |e: Echange| {
        let oreille = oreille.clone();
        std::thread::spawn(move || {
            let mut m = Moteur::new().unwrap();
            let mut i = 0;
            while !e.envoi.is_closed() {
                let t: [f32; TRAME] = std::array::from_fn(|_| {
                    i += 1;
                    (i as f32 * note * std::f32::consts::TAU / 48_000.0).sin() * 0.3
                });
                if let Some(p) = m.capturer(&t, e.reglages.muet.load(Relaxed), e.reglages.deformer.load(Relaxed)) {
                    let _ = e.envoi.try_send(p);
                }
                let s = m.rendre(&mut son::verrou(&e.tampon));
                oreille.lock().unwrap().extend(s);
                std::thread::sleep(Duration::from_millis(9));
            }
        });
        None
    }
}

struct Duo {
    a: Telephone,
    b: Telephone,
    sorties: [Arc<Mutex<Vec<Sortie>>>; 2],
    oreille_b: Oreille,
    /// Tout ce qui a été demandé à l'appli, avec qui l'a demandé.
    vu: Vec<(&'static str, Sortie)>,
    /// Signaux retenus en route.
    retenir: bool,
    en_route: Vec<(&'static str, Signal)>,
    _rt: tokio::runtime::Runtime,
}

fn duo() -> Duo {
    let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
    let oreille_b = Oreille::default();
    let sorties = [(); 2].map(|_| Arc::<Mutex<Vec<Sortie>>>::default());
    let tel = |note, o: Oreille, i: usize| {
        let outils = Outils { local: true, micro: || true, parler: Box::new(faux_son(note, o)), sonner: |_| None };
        let s = sorties[i].clone();
        Telephone::avec(rt.handle().clone(), Arc::new(|| {}), false, outils, Box::new(move |x| s.lock().unwrap().push(x)))
    };
    let (a, b) = (tel(440.0, Oreille::default(), 0), tel(700.0, oreille_b.clone(), 1));
    Duo { a, b, sorties, oreille_b, vu: vec![], retenir: false, en_route: vec![], _rt: rt }
}

impl Duo {
    fn tour(&mut self) {
        for (i, (moi, autre)) in [(ALICE, BOB), (BOB, ALICE)].into_iter().enumerate() {
            for s in std::mem::take(&mut *self.sorties[i].lock().unwrap()) {
                if let Sortie::Signal { conv, signal } = &s {
                    assert_eq!(conv, autre);
                    assert!(signal.valide());
                    // Comme sur le réseau : seulement du texte.
                    let t = serde_json::to_string(signal).unwrap();
                    self.en_route.push((autre, serde_json::from_str(&t).unwrap()));
                }
                self.vu.push((moi, s));
            }
        }
        if !self.retenir {
            for (a, signal) in std::mem::take(&mut self.en_route) {
                let conv = if a == ALICE { BOB } else { ALICE }.to_string();
                let n = appel::Nouvelle::Recu { conv, signal, age: 40 };
                if a == ALICE { self.a.recevoir(n) } else { self.b.recevoir(n) }
            }
        }
    }

    fn jusque(&mut self, quoi: &str, f: impl Fn(&Self) -> bool) {
        let fin = Instant::now() + Duration::from_secs(15);
        while !f(self) {
            assert!(Instant::now() < fin, "trop long : {quoi} ; {:?}", self.vu);
            self.tour();
            std::thread::sleep(Duration::from_millis(5));
        }
        // Ce que le dernier changement a fait demander.
        self.tour();
    }

    fn etapes(&self) -> [Option<Etape>; 2] {
        [&self.a, &self.b].map(|t| t.vue().map(|v| v.etape))
    }

    fn en_ligne(&self) -> bool {
        self.etapes().iter().all(|e| matches!(e, Some(Etape::Parle { .. })))
    }

    fn fini(&self) -> bool {
        self.etapes() == [None, None]
    }

    fn traces(&self, de: &str) -> Vec<(&str, bool, bool)> {
        self.vu
            .iter()
            .filter(|(q, _)| *q == de)
            .filter_map(
                |(_, s)| if let Sortie::Trace { texte, moi, manque, .. } = s { Some((texte.as_str(), *moi, *manque)) } else { None },
            )
            .collect()
    }

    /// Force de cette note dans le dernier quart de seconde entendu par Bob.
    fn note(&self, f: f32) -> f32 {
        let o = self.oreille_b.lock().unwrap();
        let s = &o[o.len().saturating_sub(12_000)..];
        let (mut x, mut y) = (0.0, 0.0);
        for (i, v) in s.iter().enumerate() {
            let w = i as f32 * f * std::f32::consts::TAU / 48_000.0;
            (x, y) = (x + v * w.cos(), y + v * w.sin());
        }
        (x * x + y * y).sqrt() * 2.0 / 12_000.0
    }
}

fn id(t: &Telephone) -> String {
    verrou(&t.0.etat).appel.as_ref().unwrap().id.clone()
}

#[test]
fn appel_entier() {
    let mut d = duo();
    d.a.appeler(BOB);
    d.jusque("sonnerie", |d| d.b.vue().is_some());
    assert_eq!(d.etapes(), [Some(Etape::Appelle), Some(Etape::Sonne)]);
    assert!(d.vu.contains(&(BOB, Sortie::Sonne { conv: ALICE.into() })));
    d.b.repondre();
    d.jusque("liaison", Duo::en_ligne);
    d.jusque("voix claire", |d| d.note(440.0) > 0.05);
    d.a.deformer(true);
    d.jusque("voix déformée", |d| d.note(440.0) < 0.02 && d.note(92.0) + d.note(184.0) + d.note(368.0) + d.note(460.0) > 0.01);
    d.a.couper_micro(true);
    d.jusque("silence", |d| [92.0, 184.0, 276.0, 368.0, 440.0].iter().all(|f| d.note(*f) < 0.001));
    assert!(d.a.vue().unwrap().muet && d.a.deformee());
    d.b.raccrocher();
    d.jusque("fin", Duo::fini);
    d.tour();
    assert!(matches!(d.traces(ALICE)[..], [(t, true, false)] if t.starts_with("Appel vocal, ")), "{:?}", d.vu);
    assert!(matches!(d.traces(BOB)[..], [(t, false, false)] if t.starts_with("Appel vocal, ")));
    let micro =
        |q| d.vu.iter().filter_map(|(x, s)| if let Sortie::Micro(m) = s { (*x == q).then_some(*m) } else { None }).collect::<Vec<_>>();
    assert_eq!((micro(ALICE), micro(BOB)), (vec![true, false], vec![true, false]));
}

/// Raccrocher se voit même si les messages chiffrés n'arrivent plus.
#[test]
fn raccrocher_sans_le_relais() {
    let mut d = duo();
    d.b.appeler(ALICE);
    d.jusque("sonnerie", |d| d.a.vue().is_some());
    d.a.repondre();
    d.jusque("liaison", Duo::en_ligne);
    d.retenir = true;
    d.b.raccrocher();
    d.jusque("fin", Duo::fini);
}

#[test]
fn refus_renoncement_et_occupe() {
    let mut d = duo();
    d.a.appeler(BOB);
    d.jusque("sonnerie", |d| d.b.vue().is_some());
    d.b.raccrocher();
    d.jusque("refus", Duo::fini);
    assert_eq!((d.traces(ALICE), d.traces(BOB)), (vec![("Appel refusé", true, false)], vec![("Appel refusé", false, false)]));

    d.vu.clear();
    d.a.appeler(BOB);
    d.jusque("sonnerie", |d| d.b.vue().is_some());
    d.a.raccrocher();
    d.jusque("renoncement", Duo::fini);
    d.tour();
    assert_eq!((d.traces(ALICE), d.traces(BOB)), (vec![("Appel annulé", true, false)], vec![("Appel manqué", false, true)]));
    assert!(d.vu.contains(&(BOB, Sortie::Manque { conv: ALICE.into() })));

    // Un tiers appelle Bob pendant que son téléphone sonne déjà.
    d.vu.clear();
    d.a.appeler(BOB);
    d.jusque("sonnerie", |d| d.b.vue().is_some());
    let o = Offre { adresse: "{}".into(), secret: hasard() };
    let signal = Signal { id: hasard(), offre: Some(o), occupe: false };
    d.b.recevoir(appel::Nouvelle::Recu { conv: "carole".into(), signal: signal.clone(), age: 0 });
    let pour_carole = |s: &Sortie| matches!(s, Sortie::Signal { conv, signal: x } if conv == "carole" && x.occupe && x.id == signal.id);
    let fin = Instant::now() + Duration::from_secs(5);
    while !d.sorties[1].lock().unwrap().iter().any(pour_carole) {
        assert!(Instant::now() < fin, "Carole n'a pas de réponse");
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(d.b.vue().unwrap().conv, ALICE);
    d.a.recevoir(appel::Nouvelle::Recu { conv: "carole".into(), signal: Signal::fin(&id(&d.a)), age: 0 });
    std::thread::sleep(Duration::from_millis(50));
    assert!(d.a.vue().is_some(), "un autre contact ne ferme pas mon appel");
}

#[test]
fn appels_croises() {
    for _ in 0..4 {
        let mut d = duo();
        d.retenir = true;
        d.a.appeler(BOB);
        d.b.appeler(ALICE);
        d.jusque("deux offres", |d| d.en_route.len() == 2);
        d.retenir = false;
        d.jusque("liaison", Duo::en_ligne);
        assert_eq!(id(&d.a), id(&d.b));
        d.jusque("voix", |d| d.note(440.0) > 0.05);
    }
}

#[test]
fn offre_perimee_ou_piegee() {
    let mut d = duo();
    let o = Offre { adresse: "{}".into(), secret: hasard() };
    let signal = Signal { id: hasard(), offre: Some(o), occupe: false };
    d.a.recevoir(appel::Nouvelle::Recu { conv: BOB.into(), signal, age: 600_000 });
    d.jusque("appel manqué", |d| !d.traces(ALICE).is_empty());
    assert!(d.a.vue().is_none());
    assert_eq!(d.traces(ALICE), [("Appel manqué", false, true)]);

    // Quelqu'un qui aurait l'adresse sans le secret n'entre pas.
    d.retenir = true;
    d.a.appeler(BOB);
    d.jusque("offre", |d| !d.en_route.is_empty());
    d.en_route[0].1.offre.as_mut().unwrap().secret = hasard();
    d.retenir = false;
    d.jusque("sonnerie", |d| d.b.vue().is_some());
    d.b.repondre();
    d.jusque("refus", |d| d.b.vue().is_none());
    assert_eq!(d.oreille_b.lock().unwrap().len(), 0);
    assert_eq!(d.traces(BOB), [("Appel non abouti", false, false)]);
}

#[test]
fn durees() {
    let d = |s| duree(Duration::from_secs(s));
    assert_eq!([d(8), d(192), d(3900)], ["8 s", "3 min 12 s", "1 h 05 min"]);
}
