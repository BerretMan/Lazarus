//! D'une formule LaTeX à une ligne de texte.
use crate::signes::{self, Sorte};

/// Imbrication au-delà de laquelle ce n'est plus une formule qu'on lit.
const PROFONDEUR: usize = 32;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Genre {
    Simple,
    Espace,
    /// Exposant, indice, prime : collé à ce qui précède.
    Colle,
    Relation,
    Operation,
    Fonction,
    /// Fraction ou racine écrite à plat : ce qui la suit ne doit pas avoir l'air d'en faire partie.
    Compose,
}

struct Morceau(String, Genre);

struct Lecteur {
    c: Vec<char>,
    i: usize,
    niveau: usize,
}

/// `None` si un élément n'a pas d'équivalent en texte.
pub fn formule(f: &str) -> Option<String> {
    let mut l = Lecteur { c: f.trim().chars().collect(), i: 0, niveau: 0 };
    let m = l.suite(None)?;
    Some(assembler(&m, false)).filter(|t| !t.trim().is_empty())
}

/// `serre` : sans espaces, pour un exposant ou un indice.
fn assembler(l: &[Morceau], serre: bool) -> String {
    let mut s = String::new();
    // Une espace est due avant le prochain signe ; `apres` : le dernier signe, espaces mises à part.
    let (mut espace, mut apres) = (false, Genre::Relation);
    for Morceau(t, g) in l {
        if *g == Genre::Espace {
            espace = true;
            continue;
        }
        let debut = s.is_empty() || s.ends_with(['(', '[', '{', '=', '<', '>', ',', '/', '+']) || apres == Genre::Relation;
        let lettre = t.starts_with(char::is_alphanumeric);
        espace |= match g {
            Genre::Colle => false,
            Genre::Relation | Genre::Operation => true,
            Genre::Fonction if t.starts_with(char::is_alphabetic) => s.ends_with(char::is_alphanumeric),
            _ => matches!(apres, Genre::Fonction | Genre::Compose) && lettre,
        };
        if espace && !serre && !s.is_empty() {
            s.push(' ');
        }
        s.push_str(t);
        // « ± » en tête est un signe, pas une opération : rien ne le sépare de son nombre.
        espace = *g == Genre::Relation || (*g == Genre::Operation && !debut);
        if *g != Genre::Colle {
            apres = *g;
        } else if apres != Genre::Fonction {
            apres = Genre::Simple;
        }
    }
    s
}

impl Lecteur {
    fn voir(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn prendre(&mut self) -> Option<char> {
        let c = self.voir()?;
        self.i += 1;
        Some(c)
    }

    fn blancs(&mut self) {
        while self.voir().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
    }

    /// Jusqu'à `fin`, qui est consommé, ou jusqu'au bout.
    fn suite(&mut self, fin: Option<char>) -> Option<Vec<Morceau>> {
        self.niveau += 1;
        if self.niveau > PROFONDEUR {
            return None;
        }
        let mut l: Vec<Morceau> = vec![];
        loop {
            let Some(c) = self.prendre() else {
                if fin.is_some() {
                    return None;
                }
                break;
            };
            if Some(c) == fin {
                break;
            }
            match c {
                '^' | '_' => {
                    let t = self.argument(true)?;
                    // Sans parenthèses, l'exposant n'aurait l'air de porter que sur la fin.
                    if let Some(Morceau(b, Genre::Compose)) = l.last_mut() {
                        *b = format!("({b})");
                    }
                    l.push(Morceau(if c == '^' { exposant(&t) } else { indice(&t) }, Genre::Colle));
                }
                '\'' => l.push(Morceau("′".into(), Genre::Colle)),
                _ => {
                    self.i -= 1;
                    l.extend(self.element()?);
                }
            }
        }
        self.niveau -= 1;
        Some(l)
    }

    /// Un caractère, un groupe ou une commande avec ses arguments ; `Some(None)` si elle n'écrit rien.
    fn element(&mut self) -> Option<Option<Morceau>> {
        let c = self.prendre()?;
        Some(Some(match c {
            '\\' => return self.commande(),
            '{' => Morceau(assembler(&self.suite(Some('}'))?, false), Genre::Simple),
            '}' | '&' | '$' | '^' | '_' => return None,
            '~' => Morceau(String::new(), Genre::Espace),
            c if c.is_whitespace() => Morceau(String::new(), Genre::Espace),
            c => Morceau(c.into(), Genre::Simple),
        }))
    }

    /// Argument d'une commande, d'un exposant ou d'un indice : un groupe ou un seul élément.
    fn argument(&mut self, serre: bool) -> Option<String> {
        self.blancs();
        self.niveau += 1;
        if self.niveau > PROFONDEUR {
            return None;
        }
        let t = if self.voir()? == '{' {
            self.i += 1;
            assembler(&self.suite(Some('}'))?, serre)
        } else {
            self.element()??.0
        };
        self.niveau -= 1;
        Some(t).filter(|t| !t.is_empty())
    }

    /// Argument de `\text` : tel quel, espaces compris.
    fn brut(&mut self) -> Option<String> {
        self.blancs();
        if self.prendre()? != '{' {
            return None;
        }
        let mut s = String::new();
        loop {
            match self.prendre()? {
                '}' => return Some(s),
                '{' | '\\' => return None,
                c => s.push(c),
            }
        }
    }

    fn nom(&mut self) -> Option<String> {
        let d = self.i;
        while self.voir().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        if self.i == d {
            return self.prendre().map(String::from);
        }
        let n = self.c[d..self.i].iter().collect();
        // Comme en LaTeX, l'espace qui termine une commande ne s'écrit pas.
        self.blancs();
        Some(n)
    }

    fn commande(&mut self) -> Option<Option<Morceau>> {
        let n = self.nom()?;
        let simple = |t: String| Some(Some(Morceau(t, Genre::Simple)));
        if let Some((t, s)) = signes::signe(&n) {
            let g = match s {
                Sorte::Signe => Genre::Simple,
                Sorte::Relation => Genre::Relation,
                Sorte::Operation => Genre::Operation,
                Sorte::Grand => Genre::Fonction,
            };
            return Some(Some(Morceau(t.into(), g)));
        }
        if signes::FONCTIONS.contains(&n.as_str()) {
            return Some(Some(Morceau(n, Genre::Fonction)));
        }
        if let Some(a) = signes::accent(&n) {
            let t = self.argument(false)?;
            let mut c = t.chars();
            return match (c.next(), c.next()) {
                (Some(_), None) => simple(format!("{t}{a}")),
                // Une barre s'étend sur chaque lettre, une flèche se pose au bout ; un chapeau large n'existe pas.
                _ if n == "overline" || n == "underline" => simple(t.chars().flat_map(|c| [c, a]).collect()),
                _ if n == "overrightarrow" || n == "vec" => simple(format!("{t}{a}")),
                _ => None,
            };
        }
        match n.as_str() {
            "," | ";" | ":" | " " | "quad" | "qquad" | "enspace" => Some(Some(Morceau(String::new(), Genre::Espace))),
            "!" | "displaystyle" | "textstyle" | "limits" | "nolimits" => Some(None),
            "{" | "}" | "%" | "$" | "#" | "&" | "_" => simple(n),
            "frac" | "dfrac" | "tfrac" => {
                let (a, b) = (self.argument(false)?, self.argument(false)?);
                Some(Some(match signes::fraction(&a, &b) {
                    Some(f) => Morceau(f.into(), Genre::Simple),
                    None => {
                        let a = if a.contains([' ', '+', '-', '/', '=', '±', '∓', '·', '×']) { entoure(&a) } else { a };
                        Morceau(format!("{a}/{}", atome(&b)), Genre::Compose)
                    }
                }))
            }
            "sqrt" => {
                self.blancs();
                let rang = if self.voir() == Some('[') {
                    self.i += 1;
                    assembler(&self.suite(Some(']'))?, true)
                } else {
                    String::new()
                };
                let r = match rang.as_str() {
                    "" | "2" => "√".into(),
                    "3" => "∛".into(),
                    "4" => "∜".into(),
                    r => format!("{}√", signes::haut(r)?),
                };
                Some(Some(Morceau(r + &atome(&self.argument(false)?), Genre::Compose)))
            }
            "text" | "textrm" | "textit" | "textbf" | "mbox" => simple(self.brut()?),
            "operatorname" => Some(Some(Morceau(self.brut()?, Genre::Fonction))),
            "mathrm" | "mathit" | "mathsf" | "mathtt" => simple(self.argument(false)?),
            "mathbb" | "mathcal" | "mathscr" | "mathfrak" | "mathbf" | "boldsymbol" | "bm" => {
                simple(self.argument(false)?.chars().map(|c| signes::style(&n, c)).collect())
            }
            "left" | "right" | "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "middle" => {
                self.blancs();
                if self.voir()? == '.' {
                    self.i += 1;
                    return Some(None);
                }
                // « \left( » et « \left\{ », mais pas « \left{ ».
                let Morceau(t, g) = self.element()??;
                let delimiteur = t.chars().count() == 1 && !t.contains(char::is_alphanumeric) && g != Genre::Espace;
                delimiteur.then_some(Some(Morceau(t, Genre::Simple)))
            }
            "not" => {
                self.blancs();
                let Morceau(t, _) = self.element()??;
                let mut c = t.chars();
                let (Some(x), None) = (c.next(), c.next()) else { return None };
                Some(Some(Morceau(signes::nier(x)?.into(), Genre::Relation)))
            }
            "pmod" => Some(Some(Morceau(format!("(mod {})", self.argument(false)?), Genre::Operation))),
            _ => None,
        }
    }
}

fn entoure(t: &str) -> String {
    format!("({t})")
}

/// Tel quel si rien ne peut s'y tromper (« x », « 12 », « x² »), sinon entre parenthèses.
fn atome(t: &str) -> String {
    let mut c = t.chars();
    let suite_seule = c.next().is_some() && c.all(signes::accroche);
    if suite_seule || t.chars().all(|c| c.is_ascii_digit()) { t.into() } else { entoure(t) }
}

fn exposant(t: &str) -> String {
    match t {
        "∘" => return "°".into(),
        "′" | "*" | "†" => return t.into(),
        "⊤" => return "ᵀ".into(),
        _ => {}
    }
    signes::haut(t).unwrap_or_else(|| if t.chars().count() == 1 { format!("^{t}") } else { format!("^({t})") })
}

fn indice(t: &str) -> String {
    signes::bas(t).unwrap_or_else(|| if t.chars().all(char::is_alphanumeric) { format!("_{t}") } else { format!("_({t})") })
}

#[cfg(test)]
mod tests {
    use super::formule;

    #[test]
    fn equivalents() {
        for (a, b) in [
            // Espaces : ceux de l'auteur, et ceux que LaTeX met autour des relations.
            (r"x\in\mathbb{R}", "x ∈ ℝ"),
            (r"x \in \mathbb R", "x ∈ ℝ"),
            (r"\forall x \in \R, x^2 \geq 0", "∀x ∈ ℝ, x² ≥ 0"),
            (r"a + b = c", "a + b = c"),
            (r"\alpha \beta", "αβ"),
            (r"2\times3", "2 × 3"),
            (r"x = \pm 1", "x = ±1"),
            (r"\pm1", "±1"),
            (r"a \pm b", "a ± b"),
            (r"\sin x + 2\cos\theta", "sin x + 2 cos θ"),
            (r"\sin(x)", "sin(x)"),
            (r"1, \ldots, n", "1, …, n"),
            // Exposants et indices.
            (r"x^{10}", "x¹⁰"),
            (r"x_1^2 + x_{n+1}", "x₁² + xₙ₊₁"),
            (r"e^{i\pi} + 1 = 0", "e^(iπ) + 1 = 0"),
            (r"x^q", "x^q"),
            (r"v_{\text{moy}}", "v_moy"),
            (r"90^\circ", "90°"),
            (r"A^T", "Aᵀ"),
            (r"f'(x) = f''", "f′(x) = f′′"),
            (r"x^{y^2}", "x^(y²)"),
            // Grands opérateurs.
            (r"\sum_{i=1}^{n} i^2", "∑ᵢ₌₁ⁿ i²"),
            (r"\int_0^1 f(x)\,dx", "∫₀¹ f(x) dx"),
            (r"\lim_{x \to 0} f(x)", "lim_(x→0) f(x)"),
            // Fractions et racines : jamais ambiguës une fois à plat.
            (r"\frac{1}{2}", "½"),
            (r"\frac12", "½"),
            (r"\frac{a}{b}", "a/b"),
            (r"\frac{a+b}{2a}", "(a+b)/(2a)"),
            (r"\frac{a}{b}c", "a/b c"),
            (r"\frac{a}{b}^2", "(a/b)²"),
            (r"\frac{\partial f}{\partial x}", "∂f/(∂x)"),
            (r"\sqrt{2}", "√2"),
            (r"\sqrt{x+1}", "√(x+1)"),
            (r"\sqrt[3]{x}", "∛x"),
            (r"\sqrt[n]{x}y", "ⁿ√x y"),
            // Alphabets et accents.
            (r"\mathbb{N} \subset \mathbb{Z}", "ℕ ⊂ ℤ"),
            (r"\mathcal{L}(E, F)", "ℒ(E, F)"),
            (r"\mathfrak{g}", "𝔤"),
            (r"\mathbf{v}", "𝐯"),
            (r"\vec{u} \cdot \vec{v}", "u\u{20D7} · v\u{20D7}"),
            (r"\bar{z}", "z\u{304}"),
            // Le reste.
            (r"A \not\subset B", "A ⊄ B"),
            (r"a \not= b", "a ≠ b"),
            (r"\left\{ x \mid x > 0 \right\}", "{ x ∣ x > 0 }"),
            (r"\left( \frac{1}{2} \right)", "( ½ )"),
            (r"7 \equiv 1 \pmod{3}", "7 ≡ 1 (mod 3)"),
            (r"50\%", "50%"),
            (r"p \implies q", "p ⇒ q"),
        ] {
            assert_eq!(formule(a).as_deref(), Some(b), "{a}");
        }
    }

    #[test]
    fn sans_equivalent() {
        for t in [
            r"\begin{matrix} a & b \end{matrix}",
            r"\frac{1}",
            "{x",
            "x}",
            "x^",
            r"\hat{ab}",
            r"\left{x",
            r"\\",
            r"\",
            "",
            " ",
            r"\binom{n}{k}",
        ] {
            assert_eq!(formule(t), None, "{t}");
        }
    }
}
