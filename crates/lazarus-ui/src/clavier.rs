//! Clavier virtuel fourni par l'hôte (Android).
//!
//! Le clavier d'Android ne sait bien travailler qu'avec un vrai champ de texte du système : l'hôte en garde un, invisible,
//! copie de celui qui est affiché ici. `suivre` relève le champ actif, `apres` l'envoie à l'hôte s'il a changé de notre
//! fait, `avant` reporte dans egui ce que le clavier a écrit.
use eframe::egui::text::{CCursor, CCursorRange};
use eframe::egui::{self, Event, Id, Key, Modifiers, TextEdit};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

/// Valeurs partagées avec `Champ.java`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Genre {
    Message = 0,
    Ligne = 1,
    Secret = 2,
    Numero = 3,
}

/// Texte et sélection, en rangs de caractères.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct Etat {
    pub texte: String,
    pub debut: usize,
    pub fin: usize,
}

/// Ce que l'hôte doit faire de son champ.
pub enum Ordre<'a> {
    Ecrire { epoque: i32, etat: &'a Etat, genre: Genre, montrer: bool },
    Montrer,
    Cacher,
}

type Hote = Box<dyn Fn(Ordre<'_>) + Send + Sync>;
static HOTE: OnceLock<Hote> = OnceLock::new();
static ETAT: Mutex<Clavier> = Mutex::new(Clavier::nouveau());

struct Vu {
    id: Id,
    genre: Genre,
    texte: String,
    /// L'utilisateur vient de toucher le champ : le clavier a pu être fermé entre-temps.
    touche: bool,
}

struct Clavier {
    epoque: i32,
    recus: Vec<Recu>,
    vu: Option<Vu>,
    /// Champ suivi par l'hôte, et ce que contient sa copie.
    suivi: Option<(Id, Genre, Etat)>,
    /// Sélection voulue par le clavier, à poser une fois son texte inséré.
    a_poser: Option<Etat>,
    appui_long: bool,
    /// Depuis quand aucun champ n'est actif.
    perdu: Option<f64>,
}

/// Secondes sans champ actif avant de fermer le clavier.
const GRACE: f64 = 0.2;

enum Recu {
    Texte(i32, Etat),
    Valider,
}

impl Clavier {
    const fn nouveau() -> Self {
        Self { epoque: 0, recus: vec![], vu: None, suivi: None, a_poser: None, appui_long: false, perdu: None }
    }
}

fn etat() -> MutexGuard<'static, Clavier> {
    ETAT.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn set_provider(f: impl Fn(Ordre<'_>) + Send + Sync + 'static) {
    let _ = HOTE.set(Box::new(f));
}

/// Positions en unités UTF-16 (celles de Java) vers des rangs de caractères.
pub fn rang(t: &str, utf16: usize) -> usize {
    let mut n = 0;
    t.chars().take_while(|c| (n < utf16).then(|| n += c.len_utf16()).is_some()).count()
}

pub fn utf16(t: &str, rang: usize) -> usize {
    t.chars().take(rang).map(char::len_utf16).sum()
}

/// L'hôte signale l'état de son champ après une frappe.
pub fn saisi(epoque: i32, texte: String, debut: usize, fin: usize) {
    etat().recus.push(Recu::Texte(epoque, Etat { texte, debut, fin }));
}

/// Touche « OK » du clavier.
pub fn valider() {
    etat().recus.push(Recu::Valider);
}

/// Vrai une fois après un appui long dans un champ.
pub fn appui_long() -> bool {
    std::mem::take(&mut etat().appui_long)
}

/// À appeler après chaque champ de saisie.
pub fn suivre(rep: &egui::Response, texte: &str, genre: Genre) {
    if HOTE.get().is_some() && rep.has_focus() {
        let mut c = etat();
        c.appui_long |= rep.long_touched();
        c.vu = Some(Vu { id: rep.id, genre, texte: texte.into(), touche: rep.clicked() });
    }
}

/// Plus petit remplacement qui mène de `a` à `b` : partie remplacée (en caractères) et nouveau texte.
fn difference(a: &str, b: &str) -> (usize, usize, String) {
    let (x, y): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let debut = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
    let fin = x[debut..].iter().rev().zip(y[debut..].iter().rev()).take_while(|(p, q)| p == q).count();
    (debut, x.len() - fin, y[debut..y.len() - fin].iter().collect())
}

fn poser(ctx: &egui::Context, id: Id, debut: usize, fin: usize) {
    let mut e = TextEdit::load_state(ctx, id).unwrap_or_default();
    e.cursor.set_char_range(Some(CCursorRange::two(CCursor::new(debut), CCursor::new(fin))));
    e.store(ctx, id);
}

fn selection(ctx: &egui::Context, id: Id, n: usize) -> (usize, usize) {
    TextEdit::load_state(ctx, id).and_then(|e| e.cursor.char_range()).map_or((n, n), |r| {
        let [a, b] = r.sorted_cursors();
        (a.index.0.min(n), b.index.0.min(n))
    })
}

fn touche(l: &mut Vec<Event>, key: Key) {
    for pressed in [true, false] {
        l.push(Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Modifiers::NONE });
    }
}

/// Avant que l'interface ne se dessine : ce que le clavier a écrit devient des événements egui.
pub fn avant(ctx: &egui::Context, evenements: &mut Vec<Event>) {
    let mut c = etat();
    let recus = std::mem::take(&mut c.recus);
    let mut valide = false;
    let mut dernier = None;
    for r in recus {
        match r {
            Recu::Texte(e, x) if e == c.epoque => dernier = Some(x),
            Recu::Texte(..) => {}
            Recu::Valider => valide = true,
        }
    }
    let Some((id, _, connu)) = &mut c.suivi else { return };
    let id = *id;
    if let Some(x) = dernier {
        let (a, b, t) = difference(&connu.texte, &x.texte);
        if a != b || !t.is_empty() {
            poser(ctx, id, a, b);
            if t.is_empty() {
                touche(evenements, Key::Backspace);
            } else {
                // Comme un collage : seule forme qu'egui insère telle quelle, retours à la ligne compris.
                evenements.push(Event::Paste(t));
            }
        }
        *connu = x.clone();
        c.a_poser = Some(x);
    }
    if valide {
        touche(evenements, Key::Enter);
    }
}

/// Une fois l'interface dessinée : l'hôte apprend quel champ est actif et ce qu'il contient.
pub fn apres(ctx: &egui::Context) {
    let Some(hote) = HOTE.get() else { return };
    // Sans cela, egui ferme puis rouvre le clavier à chaque déplacement du curseur.
    ctx.output_mut(|o| o.ime = None);
    let mut c = etat();
    let voulu = c.a_poser.take();
    let Some(v) = c.vu.take() else {
        if c.suivi.is_none() {
            return;
        }
        // Un bouton prend le focus un instant puis le rend (envoi, emoji) : le clavier ne doit pas clignoter.
        let t = ctx.input(|i| i.time);
        let perdu = *c.perdu.get_or_insert(t);
        if t - perdu < GRACE {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(GRACE));
            return;
        }
        (c.suivi, c.perdu) = (None, None);
        c.epoque += 1;
        hote(Ordre::Cacher);
        return;
    };
    c.perdu = None;
    if let Some(x) = voulu.filter(|x| x.texte == v.texte) {
        poser(ctx, v.id, x.debut, x.fin);
        ctx.request_repaint();
    }
    let (debut, fin) = selection(ctx, v.id, v.texte.chars().count());
    let ici = Etat { texte: v.texte, debut, fin };
    let nouveau = c.suivi.as_ref().is_none_or(|(id, g, _)| (*id, *g) != (v.id, v.genre));
    if nouveau || c.suivi.as_ref().is_some_and(|(_, _, e)| *e != ici) {
        c.epoque += 1;
        hote(Ordre::Ecrire { epoque: c.epoque, etat: &ici, genre: v.genre, montrer: nouveau || v.touche });
        c.suivi = Some((v.id, v.genre, ici));
    } else if v.touche {
        hote(Ordre::Montrer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn differences_et_positions() {
        for (a, b, attendu) in [
            ("bonj", "bonjour", (4, 4, "our")),
            ("bonjour", "bonj", (4, 7, "")),
            ("je sui la", "je suis là", (6, 9, "s là")),
            ("aa", "aaa", (2, 2, "a")),
            ("été 🔥", "été 🎉", (4, 5, "🎉")),
            ("x", "x", (1, 1, "")),
        ] {
            let (d, f, t) = difference(a, b);
            assert_eq!((d, f, t.as_str()), attendu, "{a} → {b}");
        }
        assert_eq!((rang("a🔥b", 3), rang("a🔥b", 1), rang("a🔥b", 9), utf16("a🔥b", 2)), (2, 1, 3, 3));
    }

    /// Le clavier écrit, corrige et efface ; l'appli vide le champ : les deux côtés restent d'accord.
    #[test]
    fn va_et_vient() {
        static ORDRES: Mutex<Vec<(i32, String, usize, usize)>> = Mutex::new(vec![]);
        set_provider(|o| {
            if let Ordre::Ecrire { epoque, etat, .. } = o {
                ORDRES.lock().unwrap().push((epoque, etat.texte.clone(), etat.debut, etat.fin));
            }
        });
        let (ctx, mut t) = (egui::Context::default(), String::new());
        let dessiner = |t: &mut String| {
            let mut raw = egui::RawInput { focused: true, ..Default::default() };
            avant(&ctx, &mut raw.events);
            let _ = ctx.run_ui(raw, |ui| {
                let r = TextEdit::multiline(t).id(Id::new("champ-essai")).show(ui).response.response;
                r.request_focus();
                suivre(&r, t, Genre::Message);
                apres(ui.ctx());
            });
        };
        let dernier = || ORDRES.lock().unwrap().last().cloned().unwrap();
        dessiner(&mut t);
        dessiner(&mut t);
        let (e, ..) = dernier();
        saisi(e, "bonj".into(), 4, 4);
        saisi(e, "bonjour\nà 🔥".into(), 11, 11);
        dessiner(&mut t);
        assert_eq!(t, "bonjour\nà 🔥");
        saisi(e, "bonsoir\nà 🔥".into(), 3, 7);
        dessiner(&mut t);
        assert_eq!((t.as_str(), selection(&ctx, Id::new("champ-essai"), 99)), ("bonsoir\nà 🔥", (3, 7)));
        saisi(e, "bonsoir".into(), 7, 7);
        dessiner(&mut t);
        assert_eq!(t, "bonsoir");
        let n = ORDRES.lock().unwrap().len();
        dessiner(&mut t);
        assert_eq!(ORDRES.lock().unwrap().len(), n, "rien à renvoyer au clavier");
        // Message parti : le champ se vide, et une frappe arrivée trop tard ne le remplit pas.
        t.clear();
        dessiner(&mut t);
        assert_eq!(dernier(), (e + 1, String::new(), 0, 0));
        saisi(e, "bonsoir !".into(), 9, 9);
        dessiner(&mut t);
        assert_eq!(t, "");
    }
}
