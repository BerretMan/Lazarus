//! Extension LaTeX : « tu es dans $\mathbb{R}$ » part « tu es dans ℝ ». Du texte, jamais d'image.
mod formule;
mod signes;

pub use formule::formule;
pub use signes::tous as signes;

use lazarus_extension::{Extension, Infos, exporter};

#[derive(Default)]
pub struct Latex;

impl Extension for Latex {
    const INFOS: Infos = Infos {
        nom: "LaTeX",
        description: "Remplace les formules entre dollars par leurs symboles : $\\mathbb{R}$ devient ℝ, $x^2$ devient x².",
        version: "1.0",
        auteur: "Lazarus",
    };

    fn a_l_envoi(&mut self, texte: &str) -> Option<String> {
        convertir(texte)
    }

    /// Les formules des autres aussi, s'ils les écrivent en LaTeX.
    fn a_l_affichage(&mut self, texte: &str) -> Option<String> {
        convertir(texte)
    }
}

exporter!(Latex);

/// `None` si rien n'a changé. Une formule dont une partie n'a pas d'équivalent reste entière, dollars compris :
/// mieux vaut du LaTeX lisible qu'une formule fausse.
pub fn convertir(t: &str) -> Option<String> {
    let mut s = String::with_capacity(t.len());
    let mut change = false;
    let mut i = 0;
    while let Some(d) = t[i..].find('$').map(|d| d + i) {
        s.push_str(&t[i..d]);
        match reperer(t, d).and_then(|(f, fin)| Some((formule(f)?, fin))) {
            Some((f, fin)) => {
                s.push_str(&f);
                change = true;
                i = fin;
            }
            None => {
                // Les deux dollars d'un « $$ » vont ensemble.
                let n = if t[d..].starts_with("$$") { 2 } else { 1 };
                s.push_str(&t[d..d + n]);
                i = d + n;
            }
        }
    }
    s.push_str(&t[i..]);
    change.then_some(s)
}

/// Contenu de la formule ouverte par le dollar en `d`, et position juste après sa fermeture.
/// « 5$ et 10$ », « $HOME/$USER » ou « ?a=$b$ » ne sont pas des formules.
fn reperer(t: &str, d: usize) -> Option<(&str, usize)> {
    if t[..d].chars().next_back().is_some_and(|c| c.is_alphanumeric() || "\\=/&?$".contains(c)) {
        return None;
    }
    let bord = if t[d..].starts_with("$$") { "$$" } else { "$" };
    let debut = d + bord.len();
    let mut de = debut;
    let fin = loop {
        let f = t[de..].find(bord)? + de;
        if !t[..f].ends_with('\\') {
            break f;
        }
        de = f + bord.len();
    };
    let f = &t[debut..fin];
    let apres = fin + bord.len();
    if f.trim().is_empty() || t[apres..].starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    if bord == "$" && (f.contains('\n') || f.starts_with(char::is_whitespace) || f.ends_with(char::is_whitespace)) {
        return None;
    }
    // Sans aucun signe de LaTeX, un mot entre deux dollars est sans doute une phrase qui parle d'argent.
    let mot = f.split(|c: char| !c.is_alphabetic()).any(|m| m.chars().count() > 1);
    (f.contains(['\\', '^', '_']) || !mot).then_some((f, apres))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formules_dans_un_message() {
        for (a, b) in [
            (r"tu es dans $\mathbb{R}$", "tu es dans ℝ"),
            (r"$x^2$, puis ($\alpha$) !", "x², puis (α) !"),
            (r"soit $x$ et $y$", "soit x et y"),
            (r"$$\sum_{i=1}^{n} i$$", "∑ᵢ₌₁ⁿ i"),
            (r"$\inconnue$ mais $\pi$", r"$\inconnue$ mais π"),
        ] {
            assert_eq!(convertir(a).as_deref(), Some(b), "{a}");
        }
    }

    #[test]
    fn argent_et_code_intacts() {
        for t in [
            "5$ et 10$",
            "$5 et $10",
            "coûte $5, pas 10$",
            "$HOME/$USER",
            "https://a.fr/?a=$b$",
            r"\$x$",
            "$",
            "$$",
            "$$$",
            "$ x $",
            "a$b$c",
            "$x\ny$",
            "$PATH et $HOME",
            "rien",
            "",
        ] {
            assert_eq!(convertir(t), None, "{t}");
        }
    }

    /// Le texte affiché repasse par l'extension : il ne doit plus bouger.
    #[test]
    fn stable() {
        let t = convertir(r"$\frac{a+b}{2} \leq \sqrt{x}$ pour 5$").unwrap();
        assert_eq!(t, "(a+b)/2 ≤ √x pour 5$");
        assert_eq!(convertir(&t), None);
    }

    /// Livrée dans l'application, elle n'a pas de bac à sable : aucun texte ne doit la faire paniquer.
    #[test]
    fn textes_au_hasard() {
        let m = [
            "$", "$$", "\\", "{", "}", "^", "_", "[", "]", "\\frac", "\\sqrt", "\\left", "\\right", "\\not", "\\text", "\\hat", "\\mathbb",
            "\\in", "\\sin", "é", "👍🏽", " ", "\n", "x", "2", "'", "\\,", "\\ ", "\\\\", "&", "ℝ", "\u{301}", "\\vec", "\\pmod",
        ];
        let mut g = 1u64;
        let mut suivant = |n: usize| {
            g = g.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (g >> 33) as usize % n
        };
        for _ in 0..200_000 {
            let t: String = (0..suivant(14)).map(|_| m[suivant(m.len())]).collect();
            convertir(&t);
            formule(&t);
        }
        for n in ["{", "\\sqrt{", "\\frac", "^{", "\\hat"] {
            assert_eq!(formule(&n.repeat(100_000)), None);
        }
    }
}
