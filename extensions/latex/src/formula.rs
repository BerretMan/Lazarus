//! From a LaTeX formula to a line of text.
use crate::signs::{self, Sort};

/// Nesting beyond which it is no longer a formula one reads.
const DEPTH: usize = 32;

#[derive(Clone, Copy, PartialEq, Debug)]
enum MediaKind {
    Simple,
    Space,
    /// Superscript, subscript, prime: stuck to what comes before.
    Pasted,
    Relation,
    Operation,
    Feature,
    /// Fraction or root written flat: what follows it must not look like part of it.
    Compose,
}

struct Chunk(String, MediaKind);

struct Player {
    c: Vec<char>,
    i: usize,
    level: usize,
}

/// `None` if an item has no text equivalent.
pub fn formula(f: &str) -> Option<String> {
    let mut l = Player { c: f.trim().chars().collect(), i: 0, level: 0 };
    let m = l.rest_part(None)?;
    Some(assemble(&m, false)).filter(|t| !t.trim().is_empty())
}

/// `tight`: without spaces, for a superscript or a subscript.
fn assemble(l: &[Chunk], tight: bool) -> String {
    let mut s = String::new();
    // A space is due before the next sign; `after`: the last sign, spaces aside.
    let (mut space, mut after) = (false, MediaKind::Relation);
    for Chunk(t, g) in l {
        if *g == MediaKind::Space {
            space = true;
            continue;
        }
        let beginning = s.is_empty() || s.ends_with(['(', '[', '{', '=', '<', '>', ',', '/', '+']) || after == MediaKind::Relation;
        let letter = t.starts_with(char::is_alphanumeric);
        space |= match g {
            MediaKind::Pasted => false,
            MediaKind::Relation | MediaKind::Operation => true,
            MediaKind::Feature if t.starts_with(char::is_alphabetic) => s.ends_with(char::is_alphanumeric),
            _ => matches!(after, MediaKind::Feature | MediaKind::Compose) && letter,
        };
        if space && !tight && !s.is_empty() {
            s.push(' ');
        }
        s.push_str(t);
        // “±” at the start is a sign, not an operation: nothing separates it from its number.
        space = *g == MediaKind::Relation || (*g == MediaKind::Operation && !beginning);
        if *g != MediaKind::Pasted {
            after = *g;
        } else if after != MediaKind::Feature {
            after = MediaKind::Simple;
        }
    }
    s
}

impl Player {
    fn see(&self) -> Option<char> {
        self.c.get(self.i).copied()
    }

    fn take(&mut self) -> Option<char> {
        let c = self.see()?;
        self.i += 1;
        Some(c)
    }

    fn whites(&mut self) {
        while self.see().is_some_and(char::is_whitespace) {
            self.i += 1;
        }
    }

    /// Up to `end`, which is consumed, or to the very end.
    fn rest_part(&mut self, end: Option<char>) -> Option<Vec<Chunk>> {
        self.level += 1;
        if self.level > DEPTH {
            return None;
        }
        let mut l: Vec<Chunk> = vec![];
        loop {
            let Some(c) = self.take() else {
                if end.is_some() {
                    return None;
                }
                break;
            };
            if Some(c) == end {
                break;
            }
            match c {
                '^' | '_' => {
                    let t = self.argument(true)?;
                    // Without parentheses, the superscript would only seem to apply to the end.
                    if let Some(Chunk(b, MediaKind::Compose)) = l.last_mut() {
                        *b = format!("({b})");
                    }
                    l.push(Chunk(if c == '^' { exponent(&t) } else { hint(&t) }, MediaKind::Pasted));
                }
                '\'' => l.push(Chunk("′".into(), MediaKind::Pasted)),
                _ => {
                    self.i -= 1;
                    l.extend(self.element()?);
                }
            }
        }
        self.level -= 1;
        Some(l)
    }

    /// A character, a group or a command with its arguments; `Some(None)` if it writes nothing.
    fn element(&mut self) -> Option<Option<Chunk>> {
        let c = self.take()?;
        Some(Some(match c {
            '\\' => return self.command(),
            '{' => Chunk(assemble(&self.rest_part(Some('}'))?, false), MediaKind::Simple),
            '}' | '&' | '$' | '^' | '_' => return None,
            '~' => Chunk(String::new(), MediaKind::Space),
            c if c.is_whitespace() => Chunk(String::new(), MediaKind::Space),
            c => Chunk(c.into(), MediaKind::Simple),
        }))
    }

    /// Argument of a command, of a superscript or of a subscript: a group or a single item.
    fn argument(&mut self, tight: bool) -> Option<String> {
        self.whites();
        self.level += 1;
        if self.level > DEPTH {
            return None;
        }
        let t = if self.see()? == '{' {
            self.i += 1;
            assemble(&self.rest_part(Some('}'))?, tight)
        } else {
            self.element()??.0
        };
        self.level -= 1;
        Some(t).filter(|t| !t.is_empty())
    }

    /// Argument of `\text`: as it is, spaces included.
    fn raw_data(&mut self) -> Option<String> {
        self.whites();
        if self.take()? != '{' {
            return None;
        }
        let mut s = String::new();
        loop {
            match self.take()? {
                '}' => return Some(s),
                '{' | '\\' => return None,
                c => s.push(c),
            }
        }
    }

    fn name(&mut self) -> Option<String> {
        let d = self.i;
        while self.see().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        if self.i == d {
            return self.take().map(String::from);
        }
        let n = self.c[d..self.i].iter().collect();
        // As in LaTeX, the space that ends a command isn't written.
        self.whites();
        Some(n)
    }

    fn command(&mut self) -> Option<Option<Chunk>> {
        let n = self.name()?;
        let simple = |t: String| Some(Some(Chunk(t, MediaKind::Simple)));
        if let Some((t, s)) = signs::sign(&n) {
            let g = match s {
                Sort::Sign => MediaKind::Simple,
                Sort::Relation => MediaKind::Relation,
                Sort::Operation => MediaKind::Operation,
                Sort::Big => MediaKind::Feature,
            };
            return Some(Some(Chunk(t.into(), g)));
        }
        if signs::FEATURES.contains(&n.as_str()) {
            return Some(Some(Chunk(n, MediaKind::Feature)));
        }
        if let Some(a) = signs::accent(&n) {
            let t = self.argument(false)?;
            let mut c = t.chars();
            return match (c.next(), c.next()) {
                (Some(_), None) => simple(format!("{t}{a}")),
                // A bar extends over each letter, an arrow is put at the end; a wide hat doesn't exist.
                _ if n == "overline" || n == "underline" => simple(t.chars().flat_map(|c| [c, a]).collect()),
                _ if n == "overrightarrow" || n == "vec" => simple(format!("{t}{a}")),
                _ => None,
            };
        }
        match n.as_str() {
            "," | ";" | ":" | " " | "quad" | "qquad" | "enspace" => Some(Some(Chunk(String::new(), MediaKind::Space))),
            "!" | "displaystyle" | "textstyle" | "limits" | "nolimits" => Some(None),
            "{" | "}" | "%" | "$" | "#" | "&" | "_" => simple(n),
            "frac" | "dfrac" | "tfrac" => {
                let (a, b) = (self.argument(false)?, self.argument(false)?);
                Some(Some(match signs::fraction(&a, &b) {
                    Some(f) => Chunk(f.into(), MediaKind::Simple),
                    None => {
                        let a = if a.contains([' ', '+', '-', '/', '=', '±', '∓', '·', '×']) { surrounded(&a) } else { a };
                        Chunk(format!("{a}/{}", atom(&b)), MediaKind::Compose)
                    }
                }))
            }
            "sqrt" => {
                self.whites();
                let rank = if self.see() == Some('[') {
                    self.i += 1;
                    assemble(&self.rest_part(Some(']'))?, true)
                } else {
                    String::new()
                };
                let r = match rank.as_str() {
                    "" | "2" => "√".into(),
                    "3" => "∛".into(),
                    "4" => "∜".into(),
                    r => format!("{}√", signs::top(r)?),
                };
                Some(Some(Chunk(r + &atom(&self.argument(false)?), MediaKind::Compose)))
            }
            "text" | "textrm" | "textit" | "textbf" | "mbox" => simple(self.raw_data()?),
            "operatorname" => Some(Some(Chunk(self.raw_data()?, MediaKind::Feature))),
            "mathrm" | "mathit" | "mathsf" | "mathtt" => simple(self.argument(false)?),
            "mathbb" | "mathcal" | "mathscr" | "mathfrak" | "mathbf" | "boldsymbol" | "bm" => {
                simple(self.argument(false)?.chars().map(|c| signs::style(&n, c)).collect())
            }
            "left" | "right" | "big" | "Big" | "bigg" | "Bigg" | "bigl" | "bigr" | "Bigl" | "Bigr" | "middle" => {
                self.whites();
                if self.see()? == '.' {
                    self.i += 1;
                    return Some(None);
                }
                // “\left(” and “\left\{”, but not “\left{”.
                let Chunk(t, g) = self.element()??;
                let delimiter = t.chars().count() == 1 && !t.contains(char::is_alphanumeric) && g != MediaKind::Space;
                delimiter.then_some(Some(Chunk(t, MediaKind::Simple)))
            }
            "not" => {
                self.whites();
                let Chunk(t, _) = self.element()??;
                let mut c = t.chars();
                let (Some(x), None) = (c.next(), c.next()) else { return None };
                Some(Some(Chunk(signs::deny(x)?.into(), MediaKind::Relation)))
            }
            "pmod" => Some(Some(Chunk(format!("(mod {})", self.argument(false)?), MediaKind::Operation))),
            _ => None,
        }
    }
}

fn surrounded(t: &str) -> String {
    format!("({t})")
}

/// As it is if nothing can be mistaken in it (“x”, “12”, “x²”), otherwise in parentheses.
fn atom(t: &str) -> String {
    let mut c = t.chars();
    let sequence_alone = c.next().is_some() && c.all(signs::hooks_on);
    if sequence_alone || t.chars().all(|c| c.is_ascii_digit()) { t.into() } else { surrounded(t) }
}

fn exponent(t: &str) -> String {
    match t {
        "∘" => return "°".into(),
        "′" | "*" | "†" => return t.into(),
        "⊤" => return "ᵀ".into(),
        _ => {}
    }
    signs::top(t).unwrap_or_else(|| if t.chars().count() == 1 { format!("^{t}") } else { format!("^({t})") })
}

fn hint(t: &str) -> String {
    signs::bottom(t).unwrap_or_else(|| if t.chars().all(char::is_alphanumeric) { format!("_{t}") } else { format!("_({t})") })
}

#[cfg(test)]
mod tests {
    use super::formula;

    #[test]
    fn equivalents() {
        for (a, b) in [
            // Spaces: the author's, and those LaTeX puts around relations.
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
            // Superscripts and subscripts.
            (r"x^{10}", "x¹⁰"),
            (r"x_1^2 + x_{n+1}", "x₁² + xₙ₊₁"),
            (r"e^{i\pi} + 1 = 0", "e^(iπ) + 1 = 0"),
            (r"x^q", "x^q"),
            (r"v_{\text{moy}}", "v_moy"),
            (r"90^\circ", "90°"),
            (r"A^T", "Aᵀ"),
            (r"f'(x) = f''", "f′(x) = f′′"),
            (r"x^{y^2}", "x^(y²)"),
            // Large operators.
            (r"\sum_{i=1}^{n} i^2", "∑ᵢ₌₁ⁿ i²"),
            (r"\int_0^1 f(x)\,dx", "∫₀¹ f(x) dx"),
            (r"\lim_{x \to 0} f(x)", "lim_(x→0) f(x)"),
            // Fractions and roots: never ambiguous once flat.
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
            // Alphabets and accents.
            (r"\mathbb{N} \subset \mathbb{Z}", "ℕ ⊂ ℤ"),
            (r"\mathcal{L}(E, F)", "ℒ(E, F)"),
            (r"\mathfrak{g}", "𝔤"),
            (r"\mathbf{v}", "𝐯"),
            (r"\vec{u} \cdot \vec{v}", "u\u{20D7} · v\u{20D7}"),
            (r"\bar{z}", "z\u{304}"),
            // The rest.
            (r"A \not\subset B", "A ⊄ B"),
            (r"a \not= b", "a ≠ b"),
            (r"\left\{ x \mid x > 0 \right\}", "{ x ∣ x > 0 }"),
            (r"\left( \frac{1}{2} \right)", "( ½ )"),
            (r"7 \equiv 1 \pmod{3}", "7 ≡ 1 (mod 3)"),
            (r"50\%", "50%"),
            (r"p \implies q", "p ⇒ q"),
        ] {
            assert_eq!(formula(a).as_deref(), Some(b), "{a}");
        }
    }

    #[test]
    fn without_equivalent() {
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
            assert_eq!(formula(t), None, "{t}");
        }
    }
}
