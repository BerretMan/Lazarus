//! Tables: LaTeX commands and Unicode characters.

#[derive(Clone, Copy, PartialEq)]
pub enum Sort {
    Sign,
    /// Spaced on both sides.
    Relation,
    /// Spaced too, except at the start, where it is a sign.
    Operation,
    /// Sum, integral…: spaced from what follows it.
    Big,
}

#[rustfmt::skip]
const SIGNS: &[(&str, &str)] = &[
    ("alpha", "α"), ("beta", "β"), ("gamma", "γ"), ("delta", "δ"), ("epsilon", "ε"), ("varepsilon", "ε"), ("zeta", "ζ"), ("eta", "η"),
    ("theta", "θ"), ("vartheta", "ϑ"), ("iota", "ι"), ("kappa", "κ"), ("lambda", "λ"), ("mu", "μ"), ("nu", "ν"), ("xi", "ξ"), ("pi", "π"),
    ("varpi", "ϖ"), ("rho", "ρ"), ("varrho", "ϱ"), ("sigma", "σ"), ("varsigma", "ς"), ("tau", "τ"), ("upsilon", "υ"), ("phi", "φ"),
    ("varphi", "φ"), ("chi", "χ"), ("psi", "ψ"), ("omega", "ω"), ("Gamma", "Γ"), ("Delta", "Δ"), ("Theta", "Θ"), ("Lambda", "Λ"),
    ("Xi", "Ξ"), ("Pi", "Π"), ("Sigma", "Σ"), ("Upsilon", "Υ"), ("Phi", "Φ"), ("Psi", "Ψ"), ("Omega", "Ω"),
    // Shortcuts almost everyone defines.
    ("R", "ℝ"), ("N", "ℕ"), ("Z", "ℤ"), ("Q", "ℚ"), ("C", "ℂ"),
    ("infty", "∞"), ("partial", "∂"), ("nabla", "∇"), ("forall", "∀"), ("exists", "∃"), ("nexists", "∄"), ("emptyset", "∅"),
    ("varnothing", "∅"), ("neg", "¬"), ("lnot", "¬"), ("aleph", "ℵ"), ("hbar", "ℏ"), ("ell", "ℓ"), ("Re", "ℜ"), ("Im", "ℑ"), ("wp", "℘"),
    ("prime", "′"), ("angle", "∠"), ("triangle", "△"), ("square", "□"), ("Box", "□"), ("blacksquare", "■"), ("qed", "∎"), ("degree", "°"),
    ("ldots", "…"), ("dots", "…"), ("cdots", "⋯"), ("vdots", "⋮"), ("ddots", "⋱"), ("top", "⊤"), ("bot", "⊥"), ("dagger", "†"),
    ("ddagger", "‡"), ("star", "⋆"), ("bullet", "•"), ("langle", "⟨"), ("rangle", "⟩"), ("lfloor", "⌊"), ("rfloor", "⌋"), ("lceil", "⌈"),
    ("rceil", "⌉"), ("lvert", "|"), ("rvert", "|"), ("vert", "|"), ("lVert", "‖"), ("rVert", "‖"), ("Vert", "‖"), ("|", "‖"),
    ("therefore", "∴"), ("because", "∵"), ("checkmark", "✓"), ("clubsuit", "♣"), ("diamondsuit", "♢"), ("heartsuit", "♡"), ("spadesuit", "♠"),
    ("imath", "ı"), ("euro", "€"), ("pounds", "£"), ("S", "§"), ("complement", "∁"), ("backslash", "\\"),
];

#[rustfmt::skip]
const RELATIONS: &[(&str, &str)] = &[
    ("in", "∈"), ("notin", "∉"), ("ni", "∋"), ("subset", "⊂"), ("supset", "⊃"), ("subseteq", "⊆"), ("supseteq", "⊇"), ("subsetneq", "⊊"),
    ("supsetneq", "⊋"), ("leq", "≤"), ("le", "≤"), ("leqslant", "⩽"), ("geq", "≥"), ("ge", "≥"), ("geqslant", "⩾"), ("neq", "≠"), ("ne", "≠"),
    ("ll", "≪"), ("gg", "≫"), ("lt", "<"), ("gt", ">"), ("equiv", "≡"), ("approx", "≈"), ("sim", "∼"), ("simeq", "≃"), ("cong", "≅"),
    ("propto", "∝"), ("prec", "≺"), ("succ", "≻"), ("preceq", "⪯"), ("succeq", "⪰"), ("mid", "∣"), ("nmid", "∤"), ("parallel", "∥"),
    ("perp", "⊥"), ("vdash", "⊢"), ("models", "⊨"), ("vDash", "⊨"), ("coloneqq", "≔"), ("triangleq", "≜"), ("asymp", "≍"),
    ("to", "→"), ("rightarrow", "→"), ("longrightarrow", "⟶"), ("gets", "←"), ("leftarrow", "←"), ("leftrightarrow", "↔"),
    ("Rightarrow", "⇒"), ("implies", "⇒"), ("Longrightarrow", "⟹"), ("Leftarrow", "⇐"), ("impliedby", "⇐"), ("Leftrightarrow", "⇔"),
    ("iff", "⇔"), ("mapsto", "↦"), ("longmapsto", "⟼"), ("hookrightarrow", "↪"), ("twoheadrightarrow", "↠"), ("uparrow", "↑"),
    ("downarrow", "↓"), ("nearrow", "↗"), ("searrow", "↘"), ("rightharpoonup", "⇀"), ("rightleftharpoons", "⇌"),
];

#[rustfmt::skip]
const OPERATIONS: &[(&str, &str)] = &[
    ("pm", "±"), ("mp", "∓"), ("times", "×"), ("div", "÷"), ("cdot", "·"), ("ast", "∗"), ("circ", "∘"), ("cup", "∪"), ("cap", "∩"),
    ("setminus", "∖"), ("sqcup", "⊔"), ("sqcap", "⊓"), ("oplus", "⊕"), ("ominus", "⊖"), ("otimes", "⊗"), ("odot", "⊙"), ("wedge", "∧"),
    ("land", "∧"), ("vee", "∨"), ("lor", "∨"), ("rtimes", "⋊"), ("ltimes", "⋉"),
];

#[rustfmt::skip]
const BIG_ONES: &[(&str, &str)] = &[
    ("sum", "∑"), ("prod", "∏"), ("coprod", "∐"), ("int", "∫"), ("iint", "∬"), ("iiint", "∭"), ("oint", "∮"), ("bigcup", "⋃"),
    ("bigcap", "⋂"), ("bigoplus", "⨁"), ("bigotimes", "⨂"), ("bigwedge", "⋀"), ("bigvee", "⋁"),
];

#[rustfmt::skip]
pub const FEATURES: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh", "ln", "log", "lg", "exp", "lim", "limsup",
    "liminf", "sup", "inf", "max", "min", "det", "dim", "ker", "deg", "gcd", "arg", "hom", "Pr", "mod", "bmod",
];

#[rustfmt::skip]
const ACCENTS: &[(&str, char)] = &[
    ("hat", '\u{302}'), ("widehat", '\u{302}'), ("tilde", '\u{303}'), ("widetilde", '\u{303}'), ("bar", '\u{304}'), ("overline", '\u{305}'),
    ("dot", '\u{307}'), ("ddot", '\u{308}'), ("check", '\u{30C}'), ("vec", '\u{20D7}'), ("overrightarrow", '\u{20D7}'), ("underline", '\u{332}'),
];

#[rustfmt::skip]
const DENIED: &[(char, char)] = &[
    ('=', '≠'), ('∈', '∉'), ('∋', '∌'), ('⊂', '⊄'), ('⊃', '⊅'), ('⊆', '⊈'), ('⊇', '⊉'), ('≡', '≢'), ('≈', '≉'), ('∼', '≁'), ('≅', '≇'),
    ('<', '≮'), ('>', '≯'), ('≤', '≰'), ('≥', '≱'), ('∣', '∤'), ('∥', '∦'), ('∃', '∄'), ('⇒', '⇏'), ('→', '↛'),
];

#[rustfmt::skip]
const FRACTIONS: &[(&str, &str, &str)] = &[
    ("1", "2", "½"), ("1", "3", "⅓"), ("2", "3", "⅔"), ("1", "4", "¼"), ("3", "4", "¾"), ("1", "5", "⅕"), ("2", "5", "⅖"), ("3", "5", "⅗"),
    ("4", "5", "⅘"), ("1", "6", "⅙"), ("5", "6", "⅚"), ("1", "8", "⅛"), ("3", "8", "⅜"), ("5", "8", "⅝"), ("7", "8", "⅞"),
];

const TOP: (&str, &str) = (
    "0123456789+-=()abcdefghijklmnoprstuvwxyzABDEGHIJKLMNOPRTUVWβγδθφχ",
    "⁰¹²³⁴⁵⁶⁷⁸⁹⁺⁻⁼⁽⁾ᵃᵇᶜᵈᵉᶠᵍʰⁱʲᵏˡᵐⁿᵒᵖʳˢᵗᵘᵛʷˣʸᶻᴬᴮᴰᴱᴳᴴᴵᴶᴷᴸᴹᴺᴼᴾᴿᵀᵁⱽᵂᵝᵞᵟᶿᵠᵡ",
);
const BOTTOM: (&str, &str) = ("0123456789+-=()aehijklmnoprstuvxβγρφχ", "₀₁₂₃₄₅₆₇₈₉₊₋₌₍₎ₐₑₕᵢⱼₖₗₘₙₒₚᵣₛₜᵤᵥₓᵦᵧᵨᵩᵪ");

/// Letters of mathematical alphabets stored elsewhere in Unicode than their neighbours.
const DOUBLES: (&str, &str) = ("CHNPQRZ", "ℂℍℕℙℚℝℤ");
const ROUND_ONES: (&str, &str) = ("BEFHILMRego", "ℬℰℱℋℐℒℳℛℯℊℴ");
const GOTHIC: (&str, &str) = ("CHIRZ", "ℭℌℑℜℨ");

fn search(l: &[(&str, &'static str)], n: &str) -> Option<&'static str> {
    l.iter().find(|x| x.0 == n).map(|x| x.1)
}

pub fn sign(n: &str) -> Option<(&'static str, Sort)> {
    [(SIGNS, Sort::Sign), (RELATIONS, Sort::Relation), (OPERATIONS, Sort::Operation), (BIG_ONES, Sort::Big)]
        .into_iter()
        .find_map(|(l, s)| Some((search(l, n)?, s)))
}

pub fn accent(n: &str) -> Option<char> {
    ACCENTS.iter().find(|a| a.0 == n).map(|a| a.1)
}

pub fn deny(c: char) -> Option<char> {
    DENIED.iter().find(|n| n.0 == c).map(|n| n.1)
}

pub fn fraction(a: &str, b: &str) -> Option<&'static str> {
    FRACTIONS.iter().find(|f| (f.0, f.1) == (a, b)).map(|f| f.2)
}

fn rank(t: (&'static str, &'static str), c: char) -> Option<char> {
    t.0.chars().zip(t.1.chars()).find(|x| x.0 == c).map(|x| x.1)
}

/// As a superscript, if each character has one.
pub fn top(t: &str) -> Option<String> {
    t.chars().map(|c| rank(TOP, c)).collect()
}

pub fn bottom(t: &str) -> Option<String> {
    t.chars().map(|c| rank(BOTTOM, c)).collect()
}

/// Superscript, subscript, prime or accent: extends the previous sign.
pub fn hooks_on(c: char) -> bool {
    TOP.1.contains(c) || BOTTOM.1.contains(c) || c == '′' || ACCENTS.iter().any(|a| a.1 == c)
}

pub fn style(n: &str, c: char) -> char {
    let (exceptions, upgrade, min, digits) = match n {
        "mathbb" => (DOUBLES, 0x1D538, 0x1D552, Some(0x1D7D8)),
        "mathcal" | "mathscr" => (ROUND_ONES, 0x1D49C, 0x1D4B6, None),
        "mathfrak" => (GOTHIC, 0x1D504, 0x1D51E, None),
        _ => (("", ""), 0x1D400, 0x1D41A, Some(0x1D7CE)),
    };
    let to_leave = |base: u32, de: char| char::from_u32(base + c as u32 - de as u32).unwrap_or(c);
    match (rank(exceptions, c), c, digits) {
        (Some(x), ..) => x,
        (_, 'A'..='Z', _) => to_leave(upgrade, 'A'),
        (_, 'a'..='z', _) => to_leave(min, 'a'),
        (_, '0'..='9', Some(b)) => to_leave(b, '0'),
        _ => c,
    }
}

/// Everything the extension can write: the application checks that it can display it.
pub fn all() -> String {
    let mut s: String = [SIGNS, RELATIONS, OPERATIONS, BIG_ONES].concat().iter().map(|x| x.1).collect();
    s.extend(ACCENTS.iter().map(|a| a.1).chain(DENIED.iter().map(|n| n.1)));
    s.extend(FRACTIONS.iter().map(|f| f.2).chain([TOP.1, BOTTOM.1, "√∛∜"]));
    for n in ["mathbb", "mathcal", "mathfrak", "mathbf"] {
        s.extend(('A'..='Z').chain('a'..='z').chain('0'..='9').map(|c| style(n, c)));
    }
    s
}
