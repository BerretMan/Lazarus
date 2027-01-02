//! LaTeX extension: “you are in $\mathbb{R}$” leaves as “you are in ℝ”. Text, never an image.
mod formula;
mod signs;

pub use formula::formula;
pub use signs::all as signs;

use lazarus_extension::{Extension, Info, export};

#[derive(Default)]
pub struct Latex;

impl Extension for Latex {
    const INFO: Info = Info {
        name: "LaTeX",
        description: "Turns formulas between dollar signs into symbols: $\\mathbb{R}$ becomes ℝ, $x^2$ becomes x².",
        version: "1.0",
        author: "Lazarus",
        text: true,
        ..Info::EMPTY
    };

    fn on_send(&mut self, text: &str) -> Option<String> {
        convert(text)
    }

    /// Other people's formulas too, if they write them in LaTeX.
    fn on_display(&mut self, text: &str) -> Option<String> {
        convert(text)
    }
}

export!(Latex);

/// `None` if nothing has changed. A formula with a part that has no equivalent stays whole, dollars included: readable
/// LaTeX is better than a wrong formula.
pub fn convert(t: &str) -> Option<String> {
    let mut s = String::with_capacity(t.len());
    let mut change = false;
    let mut i = 0;
    while let Some(d) = t[i..].find('$').map(|d| d + i) {
        s.push_str(&t[i..d]);
        match locate(t, d).and_then(|(f, end)| Some((formula(f)?, end))) {
            Some((f, end)) => {
                s.push_str(&f);
                change = true;
                i = end;
            }
            None => {
                // The two dollars of a “$$” go together.
                let n = if t[d..].starts_with("$$") { 2 } else { 1 };
                s.push_str(&t[d..d + n]);
                i = d + n;
            }
        }
    }
    s.push_str(&t[i..]);
    change.then_some(s)
}

/// Content of the formula opened by the dollar at `d`, and position right after its closing. “5$ and 10$”,
/// “$HOME/$USER” or “?a=$b$” aren't formulas.
fn locate(t: &str, d: usize) -> Option<(&str, usize)> {
    if t[..d].chars().next_back().is_some_and(|c| c.is_alphanumeric() || "\\=/&?$".contains(c)) {
        return None;
    }
    let edge_line = if t[d..].starts_with("$$") { "$$" } else { "$" };
    let beginning = d + edge_line.len();
    let mut de = beginning;
    let end = loop {
        let f = t[de..].find(edge_line)? + de;
        if !t[..f].ends_with('\\') {
            break f;
        }
        de = f + edge_line.len();
    };
    let f = &t[beginning..end];
    let after = end + edge_line.len();
    if f.trim().is_empty() || t[after..].starts_with(|c: char| c.is_alphanumeric()) {
        return None;
    }
    if edge_line == "$" && (f.contains('\n') || f.starts_with(char::is_whitespace) || f.ends_with(char::is_whitespace)) {
        return None;
    }
    // Without any LaTeX sign, a word between two dollars is probably a sentence about money.
    let word = f.split(|c: char| !c.is_alphabetic()).any(|m| m.chars().count() > 1);
    (f.contains(['\\', '^', '_']) || !word).then_some((f, after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formulas_in_a_message() {
        for (a, b) in [
            (r"you are in $\mathbb{R}$", "you are in ℝ"),
            (r"$x^2$, puis ($\alpha$) !", "x², puis (α) !"),
            (r"let $x$ and $y$", "let x and y"),
            (r"$$\sum_{i=1}^{n} i$$", "∑ᵢ₌₁ⁿ i"),
            (r"$\inconnue$ but $\pi$", r"$\inconnue$ but π"),
        ] {
            assert_eq!(convert(a).as_deref(), Some(b), "{a}");
        }
    }

    #[test]
    fn money_and_code_untouched() {
        for t in [
            "5$ and 10$",
            "$5 and $10",
            "costs $5, not 10$",
            "$HOME/$USER",
            "https://a.fr/?a=$b$",
            r"\$x$",
            "$",
            "$$",
            "$$$",
            "$ x $",
            "a$b$c",
            "$x\ny$",
            "$PATH and $HOME",
            "rien",
            "",
        ] {
            assert_eq!(convert(t), None, "{t}");
        }
    }

    /// The displayed text goes through the extension again: it must no longer move.
    #[test]
    fn stable() {
        let t = convert(r"$\frac{a+b}{2} \leq \sqrt{x}$ pour 5$").unwrap();
        assert_eq!(t, "(a+b)/2 ≤ √x pour 5$");
        assert_eq!(convert(&t), None);
    }

    /// Shipped in the application, it has no sandbox: no text must make it panic.
    #[test]
    fn random_texts() {
        let m = [
            "$", "$$", "\\", "{", "}", "^", "_", "[", "]", "\\frac", "\\sqrt", "\\left", "\\right", "\\not", "\\text", "\\hat", "\\mathbb",
            "\\in", "\\sin", "é", "👍🏽", " ", "\n", "x", "2", "'", "\\,", "\\ ", "\\\\", "&", "ℝ", "\u{301}", "\\vec", "\\pmod",
        ];
        let mut g = 1u64;
        let mut next_up = |n: usize| {
            g = g.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (g >> 33) as usize % n
        };
        for _ in 0..200_000 {
            let t: String = (0..next_up(14)).map(|_| m[next_up(m.len())]).collect();
            convert(&t);
            formula(&t);
        }
        for n in ["{", "\\sqrt{", "\\frac", "^{", "\\hat"] {
            assert_eq!(formula(&n.repeat(100_000)), None);
        }
    }
}
