use super::*;

/// Module written by hand: `send` is the body of this function.
fn module(name: &str, send: &str, more: &str) -> Vec<u8> {
    let info = format!(r#"{{"name":"{name}","description":"d","version":"1","author":"me","text":true}}"#);
    wat::parse_str(format!(
        r#"(module {more} (memory (export "memory") 1) (data (i32.const 16) "{}") (data (i32.const 512) "remplacé\ff")
        (func (export "lz_contract") (result i32) i32.const 2)
        (func (export "lz_reserve") (param i32) (result i32) i32.const 1024)
        (func (export "lz_info") (result i64) i64.const {})
        (func (export "lz_send") (result i64) {send})
        (func (export "lz_display") (result i64) i64.const 0)
        (func (export "lz_event") (result i64) i64.const 0))"#,
        info.replace('"', "\\22"),
        (16u64 << 32) + info.len() as u64
    ))
    .unwrap()
}

fn install(e: &mut Extensions, b: &Base, m: Vec<u8>) {
    let c = e.read(m).unwrap();
    e.install(b, c).unwrap();
}

/// How many come with Lazarus.
const BUNDLED: usize = 2;

#[test]
fn address_of_the_module() {
    let a = |l: &str| address(l).map(|u| u.to_string());
    let raw = "https://github.com/a/b/raw/main/blob/x.wasm";
    assert_eq!(a("github.com/a/b/blob/main/blob/x.wasm").as_deref(), Ok(raw));
    assert_eq!(a(&format!(" {raw} ")).as_deref(), Ok(raw));
    assert_eq!(a("https://example.org/blob/x.wasm").unwrap(), "https://example.org/blob/x.wasm");
    for l in ["http://example.org/x.wasm", "file:///etc/passwd", "", "https://"] {
        assert!(a(l).is_err(), "{l}");
    }
}

#[test]
fn installed_replaced_removed() {
    let b = Base::in_memory().unwrap();
    let mut e = Extensions::load(&b).unwrap();
    assert_eq!(e.on_send("a"), None);
    let good = format!("i64.const {}", (512u64 << 32) + 9);
    let c = e.read(module("Trial!", &good, "")).unwrap();
    assert_eq!((c.info.name.as_str(), c.info.author.as_str(), c.replaces.is_none()), ("Trial!", "me", true));
    assert_eq!(e.on_send("a"), None, "nothing before the person agrees");
    e.install(&b, c).unwrap();
    assert_eq!(e.on_send("a").as_deref(), Some("remplacé"));
    assert_eq!(e.on_send(" "), None);
    // Still there at the next start; the same name replaces.
    let mut e = Extensions::load(&b).unwrap();
    assert_eq!(e.on_send("a").as_deref(), Some("remplacé"));
    let c = e.read(module("trial", "i64.const 0", "")).unwrap();
    assert_eq!(c.replaces.as_deref(), Some("1"));
    e.install(&b, c).unwrap();
    assert_eq!((e.all().len(), e.on_send("a")), (BUNDLED + 1, None));
    e.remove(&b, "trial").unwrap();
    assert_eq!(Extensions::load(&b).unwrap().all().len(), BUNDLED);
}

/// One that misbehaves is switched off, the text leaves intact and Lazarus goes on.
#[test]
fn bad_behaviour() {
    for (case, body) in [
        ("loop", "(loop br 0) unreachable".to_string()),
        ("panic", "unreachable".into()),
        ("greedy", "(loop (drop (memory.grow (i32.const 64))) br 0) unreachable".into()),
        ("recursive", "call 3".into()),
        ("outside its memory", format!("i64.const {}", (0xFFFF_FFF0u64 << 32 | 100) as i64)),
        ("not UTF-8", format!("i64.const {}", (512u64 << 32) + 10)),
        ("endless", "i64.const 65537".into()),
    ] {
        let b = Base::in_memory().unwrap();
        let mut e = Extensions::load(&b).unwrap();
        install(&mut e, &b, module("Trial", &body, ""));
        let t = std::time::Instant::now();
        assert_eq!(e.on_send("hello"), None, "{case}");
        assert!(t.elapsed().as_secs() < 2, "{case}");
        assert_eq!(e.failures(&b).unwrap(), ["Trial"], "{case}");
        assert!(e.failures(&b).unwrap().is_empty());
        assert!(!Extensions::load(&b).unwrap().all()[BUNDLED].active, "{case}");
    }
}

#[test]
fn refused() {
    let e = Extensions::load(&Base::in_memory().unwrap()).unwrap();
    let why = |m: Vec<u8>| e.read(m).err().unwrap();
    assert!(why(b"MZ".to_vec()).contains("isn't a Lazarus"));
    assert!(why(wat::parse_str("(module)").unwrap()).contains("isn't a Lazarus"));
    assert!(why(vec![0; MAX_MODULE + 1]).contains("too big"));
    assert!(why(module("x", "i64.const 0", r#"(import "env" "f" (func))"#)).contains("access"));
    assert!(why(module("!", "i64.const 0", "")).contains("isn't a Lazarus"));
    assert!(why(module("x", "i64.const 0", "(start $s) (func $s (loop br 0))")).contains("start"));
    let old = wat::parse_str(r#"(module (func (export "lz_contrat") (result i32) i32.const 1))"#).unwrap();
    assert!(why(old).contains("another version"));
}

/// An extension that only adds a network never sees the texts of the others.
#[test]
fn text_only_if_declared() {
    let m = module("x", &format!("i64.const {}", (512u64 << 32) + 9), "");
    // Same length: the addresses in the module don't move.
    let quiet: Vec<u8> = {
        let (from, to) = (br#""text":true"#, br#""text":null"#);
        let i = m.windows(from.len()).position(|w| w == from).unwrap();
        [&m[..i], &to[..], &m[i + from.len()..]].concat()
    };
    let b = Base::in_memory().unwrap();
    let mut e = Extensions::load(&b).unwrap();
    assert!(e.read(quiet).is_err(), "`text` must be a boolean");
    install(&mut e, &b, m);
    e.all[BUNDLED].info.text = false;
    assert_eq!((e.on_send("a"), e.on_display("a")), (None, None));
}

/// Compiles an extension as its author would.
pub(super) fn compiled(package: &str) -> Vec<u8> {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let target = root.join("target/extensions");
    let ok = std::process::Command::new(env!("CARGO"))
        .args(["build", "--release", "--locked", "--target", "wasm32-unknown-unknown", "-p", package, "--target-dir"])
        .arg(&target)
        .current_dir(&root)
        .status()
        .unwrap();
    assert!(ok.success(), "rustup target add wasm32-unknown-unknown");
    std::fs::read(target.join(format!("wasm32-unknown-unknown/release/{}.wasm", package.replace('-', "_")))).unwrap()
}

/// The real extension, as a module: same result as the bundled code.
#[test]
fn latex_as_a_module() {
    let b = Base::in_memory().unwrap();
    let mut e = Extensions::load(&b).unwrap();
    // No confusion possible with the bundled one.
    install(&mut e, &b, compiled("extension-latex"));
    assert_eq!((e.all().len(), e.all()[0].active, e.all()[BUNDLED].active), (BUNDLED + 1, false, true));
    assert_eq!(e.all()[0].info, e.all()[BUNDLED].info);
    let long = r"soit $\frac{a+b}{2} \in \mathbb{R}$ ".repeat(500);
    for t in [r"you are in $\mathbb{R}$", "5$ and 10$", r"é $\sum_{i=1}^{n} i^2$ 👍🏽", &long] {
        assert_eq!(e.on_send(t), extension_latex::convert(t));
        assert_eq!(e.on_display(t), extension_latex::convert(t));
    }
    assert!(e.failures(&b).unwrap().is_empty());
}

#[test]
fn features_switched_off() {
    let b = Base::in_memory().unwrap();
    let mut e = Extensions::load(&b).unwrap();
    assert!(Feature::ALL.iter().all(|f| e.has(*f)));
    e.set_feature(&b, Feature::Gifs, false).unwrap();
    let mut e = Extensions::load(&b).unwrap();
    assert!(!e.has(Feature::Gifs) && e.has(Feature::Calls));
    e.set_feature(&b, Feature::Gifs, true).unwrap();
    assert!(Extensions::load(&b).unwrap().has(Feature::Gifs));
}
