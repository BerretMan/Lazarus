//! Extensions : fonctions de Lazarus que l'on coupe, et modules que l'on ajoute.
//!
//! Un module est un programme Rust compilé en WebAssembly (kit : `lazarus-extension`). Il ne reçoit aucune fonction
//! de l'hôte : ni réseau, ni fichiers, ni horloge. Il transforme un texte en un autre, en temps et en mémoire comptés.
use crate::base::Base;
use lazarus_extension::{CONTRAT, Extension};
use rusqlite::Result as Res;
use std::collections::HashMap;
use wasmi::{Config, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder, TypedFunc};

/// Parties de Lazarus dont on peut se passer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fonction {
    Gifs,
    Vocaux,
    Appels,
    Liens,
}

impl Fonction {
    pub const TOUTES: [Fonction; 4] = [Fonction::Gifs, Fonction::Vocaux, Fonction::Appels, Fonction::Liens];

    fn id(self) -> &'static str {
        match self {
            Fonction::Gifs => "lazarus.gifs",
            Fonction::Vocaux => "lazarus.vocaux",
            Fonction::Appels => "lazarus.appels",
            Fonction::Liens => "lazarus.liens",
        }
    }
}

/// Ce qu'une extension dit d'elle-même.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Infos {
    pub nom: String,
    pub description: String,
    pub version: String,
    pub auteur: String,
}

#[derive(Clone, Copy)]
enum Moment {
    Envoi,
    Affichage,
}

trait Moteur {
    /// `None` : texte inchangé.
    fn passer(&mut self, m: Moment, texte: &str) -> Result<Option<String>, String>;
}

/// Extension livrée avec Lazarus : même code Rust que son module, sans l'interpréteur.
struct Livree<E>(E);

impl<E: Extension> Moteur for Livree<E> {
    fn passer(&mut self, m: Moment, texte: &str) -> Result<Option<String>, String> {
        Ok(match m {
            Moment::Envoi => self.0.a_l_envoi(texte),
            Moment::Affichage => self.0.a_l_affichage(texte),
        })
    }
}

const MAX_MODULE: usize = 4 << 20;
const MAX_MEMOIRE: usize = 32 << 20;
const MAX_TEXTE: usize = 64 << 10;
/// Instructions accordées à un appel (environ 350 par microseconde). LaTeX en prend 4 000 par octet.
const CARBURANT: u64 = 3_000_000;
const CARBURANT_PAR_OCTET: u64 = 15_000;

struct Bac {
    store: Store<StoreLimits>,
    memoire: Memory,
    reserver: TypedFunc<u32, u32>,
    envoi: TypedFunc<(), u64>,
    affichage: TypedFunc<(), u64>,
}

impl Bac {
    fn ouvrir(module: &[u8]) -> Result<(Infos, Self), String> {
        const AUTRE: &str = "Ce fichier n'est pas une extension Lazarus.";
        if module.len() > MAX_MODULE {
            return Err("Extension trop grosse : 4 Mo au plus.".into());
        }
        let mut c = Config::default();
        c.consume_fuel(true);
        let moteur = Engine::new(&c);
        // `Module::new` lirait aussi la forme texte du WebAssembly, si l'option de wasmi était active.
        let m = Module::new(&moteur, module).map_err(|_| AUTRE)?;
        if m.imports().next().is_some() {
            return Err("Cette extension demande un accès que Lazarus ne donne à aucune.".into());
        }
        let limites = StoreLimitsBuilder::new().memory_size(MAX_MEMOIRE).table_elements(10_000).instances(1).memories(1).tables(4);
        let mut store = Store::new(&moteur, limites.trap_on_grow_failure(true).build());
        store.limiter(|l| l);
        store.set_fuel(CARBURANT).map_err(|e| e.to_string())?;
        let i = Linker::new(&moteur).instantiate_and_start(&mut store, &m).map_err(|_| "Cette extension ne démarre pas.")?;
        let contrat = i.get_typed_func::<(), u32>(&store, "lz_contrat").map_err(|_| AUTRE)?;
        let infos = i.get_typed_func::<(), u64>(&store, "lz_infos").map_err(|_| AUTRE)?;
        let mut b = Self {
            memoire: i.get_memory(&store, "memory").ok_or(AUTRE)?,
            reserver: i.get_typed_func(&store, "lz_reserver").map_err(|_| AUTRE)?,
            envoi: i.get_typed_func(&store, "lz_envoi").map_err(|_| AUTRE)?,
            affichage: i.get_typed_func(&store, "lz_affichage").map_err(|_| AUTRE)?,
            store,
        };
        if contrat.call(&mut b.store, ()).map_err(|_| AUTRE)? != CONTRAT {
            return Err("Cette extension est faite pour une autre version de Lazarus.".into());
        }
        let r = infos.call(&mut b.store, ()).map_err(|_| AUTRE)?;
        let t = b.lire(r)?;
        let mut l = t.split('\n').map(|t| propre(t, 200));
        let mut suivant = || l.next().unwrap_or_default();
        let infos = Infos { nom: suivant(), description: suivant(), version: suivant(), auteur: suivant() };
        if identifiant(&infos.nom).is_empty() { Err(AUTRE.into()) } else { Ok((infos, b)) }
    }

    /// Texte à l'adresse (32 bits hauts) et de la longueur (32 bas) données par le module.
    fn lire(&self, r: u64) -> Result<String, String> {
        let (adresse, n) = ((r >> 32) as usize, r as u32 as usize);
        if n > MAX_TEXTE {
            return Err("texte trop long".into());
        }
        let o = adresse.checked_add(n).and_then(|fin| self.memoire.data(&self.store).get(adresse..fin)).ok_or("adresse hors du module")?;
        String::from_utf8(o.to_vec()).map_err(|_| "texte illisible".into())
    }
}

impl Moteur for Bac {
    fn passer(&mut self, m: Moment, texte: &str) -> Result<Option<String>, String> {
        let dire = |e: wasmi::Error| if e.as_trap_code() == Some(wasmi::TrapCode::OutOfFuel) { "trop lente".into() } else { e.to_string() };
        self.store.set_fuel(CARBURANT + CARBURANT_PAR_OCTET * texte.len() as u64).map_err(dire)?;
        let p = self.reserver.call(&mut self.store, texte.len() as u32).map_err(dire)?;
        self.memoire.write(&mut self.store, p as usize, texte.as_bytes()).map_err(|e| e.to_string())?;
        let f = match m {
            Moment::Envoi => self.envoi,
            Moment::Affichage => self.affichage,
        };
        match f.call(&mut self.store, ()).map_err(dire)? {
            0 => Ok(None),
            r => self.lire(r).map(Some),
        }
    }
}

/// Lit un fichier choisi, sans charger en mémoire ce qui serait refusé pour sa taille.
pub fn lire_module(p: &std::path::Path) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let mut o = vec![];
    let r = std::fs::File::open(p).and_then(|f| f.take(MAX_MODULE as u64 + 1).read_to_end(&mut o));
    r.map(|_| o).map_err(|_| "Fichier illisible.".into())
}

/// Une ligne sans caractère de contrôle ni marque de sens d'écriture, qui permettraient de tromper sur ce qu'on installe.
fn propre(t: &str, max: usize) -> String {
    let cache =
        |c: char| c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{FEFF}');
    t.chars().filter(|c| !cache(*c)).take(max).collect::<String>().trim().to_string()
}

/// Le nom identifie l'extension, à la casse et à la ponctuation près.
fn identifiant(nom: &str) -> String {
    nom.to_lowercase().chars().filter(|c| c.is_alphanumeric()).take(60).collect()
}

pub struct Une {
    pub id: String,
    pub infos: Infos,
    pub active: bool,
    /// Livrée avec Lazarus : se coupe, mais ne se retire pas.
    pub livree: bool,
    moteur: Box<dyn Moteur>,
}

/// Extension lue, en attente de l'accord de l'utilisateur.
pub struct Candidate {
    pub infos: Infos,
    /// Version déjà installée, qu'elle remplacera.
    pub remplace: Option<String>,
    module: Vec<u8>,
    bac: Bac,
}

#[derive(Default)]
pub struct Extensions {
    coupees: Vec<Fonction>,
    toutes: Vec<Une>,
    /// Textes déjà passés à l'affichage. Un fil se relit à chaque message reçu.
    affiches: HashMap<String, Option<String>>,
    pannes: Vec<String>,
}

fn cle(id: &str) -> String {
    format!("extension:{id}")
}

fn livree<E: Extension>() -> Une {
    let i = E::INFOS;
    let infos = Infos { nom: i.nom.into(), description: i.description.into(), version: i.version.into(), auteur: i.auteur.into() };
    Une { id: format!("lazarus.{}", identifiant(i.nom)), infos, active: false, livree: true, moteur: Box::new(Livree(E::default())) }
}

impl Extensions {
    pub fn charger(b: &Base) -> Res<Self> {
        let mut coupees = vec![];
        for f in Fonction::TOUTES {
            if b.reglage(&cle(f.id()))?.as_deref() == Some("non") {
                coupees.push(f);
            }
        }
        let mut toutes = vec![livree::<extension_latex::Latex>()];
        for (id, module) in b.extensions()? {
            match Bac::ouvrir(&module) {
                Ok((infos, bac)) => toutes.push(Une { id, infos, active: false, livree: false, moteur: Box::new(bac) }),
                // Contrat changé depuis : elle reste visible, pour pouvoir la retirer.
                Err(e) => {
                    let infos = Infos { nom: id.clone(), description: e.clone(), version: String::new(), auteur: String::new() };
                    toutes.push(Une { id, infos, active: false, livree: false, moteur: Box::new(Perdue(e)) });
                }
            }
        }
        for u in &mut toutes {
            u.active = b.reglage(&cle(&u.id))?.as_deref() == Some("oui");
        }
        Ok(Self { coupees, toutes, affiches: HashMap::new(), pannes: vec![] })
    }

    pub fn a(&self, f: Fonction) -> bool {
        !self.coupees.contains(&f)
    }

    pub fn toutes(&self) -> &[Une] {
        &self.toutes
    }

    pub fn regler_fonction(&mut self, b: &Base, f: Fonction, oui: bool) -> Res<()> {
        self.coupees.retain(|c| *c != f);
        if !oui {
            self.coupees.push(f);
        }
        b.regler(&cle(f.id()), if oui { "oui" } else { "non" })
    }

    pub fn activer(&mut self, b: &Base, id: &str, oui: bool) -> Res<()> {
        self.affiches.clear();
        if let Some(u) = self.toutes.iter_mut().find(|u| u.id == id) {
            u.active = oui;
        }
        b.regler(&cle(id), if oui { "oui" } else { "non" })
    }

    pub fn lire(&self, module: Vec<u8>) -> Result<Candidate, String> {
        let (infos, bac) = Bac::ouvrir(&module)?;
        let id = identifiant(&infos.nom);
        let remplace = self.toutes.iter().find(|u| u.id == id).map(|u| u.infos.version.clone());
        Ok(Candidate { infos, remplace, module, bac })
    }

    /// Installe, ou remplace celle du même nom, et active.
    pub fn installer(&mut self, b: &Base, c: Candidate) -> Res<()> {
        let id = identifiant(&c.infos.nom);
        b.ranger_extension(&id, &c.module)?;
        let u = Une { id: id.clone(), infos: c.infos, active: false, livree: false, moteur: Box::new(c.bac) };
        match self.toutes.iter_mut().find(|u| u.id == id) {
            Some(x) => *x = u,
            None => self.toutes.push(u),
        }
        self.activer(b, &id, true)
    }

    pub fn retirer(&mut self, b: &Base, id: &str) -> Res<()> {
        self.affiches.clear();
        self.toutes.retain(|u| u.livree || u.id != id);
        b.retirer_extension(id)?;
        b.regler(&cle(id), "")
    }

    /// Texte tel qu'il partira ; `None` s'il part comme il est écrit.
    pub fn a_l_envoi(&mut self, texte: &str) -> Option<String> {
        self.passer(Moment::Envoi, texte)
    }

    /// Texte tel qu'il s'affiche ; `None` s'il s'affiche comme il est écrit.
    pub fn a_l_affichage(&mut self, texte: &str) -> Option<String> {
        if !self.toutes.iter().any(|u| u.active) {
            return None;
        }
        if let Some(r) = self.affiches.get(texte) {
            return r.clone();
        }
        if self.affiches.len() > 4000 {
            self.affiches.clear();
        }
        let r = self.passer(Moment::Affichage, texte);
        self.affiches.insert(texte.into(), r.clone());
        r
    }

    /// L'une après l'autre. Celle qui échoue s'arrête là : elle échouerait à chaque lettre tapée.
    fn passer(&mut self, m: Moment, texte: &str) -> Option<String> {
        if texte.trim().is_empty() || texte.len() > MAX_TEXTE {
            return None;
        }
        let mut t: Option<String> = None;
        for u in self.toutes.iter_mut().filter(|u| u.active) {
            match u.moteur.passer(m, t.as_deref().unwrap_or(texte)) {
                // Un message ne disparaît pas parce qu'une extension l'a vidé.
                Ok(Some(n)) if !n.trim().is_empty() => t = Some(n),
                Ok(_) => {}
                Err(e) => {
                    log::warn!("extension {} : {e}", u.id);
                    u.active = false;
                    self.pannes.push(u.id.clone());
                }
            }
        }
        t.filter(|t| t != texte)
    }

    /// Noms de celles qui viennent d'échouer, désormais coupées.
    pub fn pannes(&mut self, b: &Base) -> Res<Vec<String>> {
        let ids = std::mem::take(&mut self.pannes);
        for id in &ids {
            self.activer(b, id, false)?;
        }
        Ok(self.toutes.iter().filter(|u| ids.contains(&u.id)).map(|u| u.infos.nom.clone()).collect())
    }
}

struct Perdue(String);

impl Moteur for Perdue {
    fn passer(&mut self, _: Moment, _: &str) -> Result<Option<String>, String> {
        Err(self.0.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Module écrit à la main : `envoi` et `affichage` sont les corps des deux fonctions.
    fn module(nom: &str, envoi: &str, ajout: &str) -> Vec<u8> {
        let infos = format!("{nom}\\0ad\\0a1\\0amoi");
        let n = nom.len() + 8;
        wat::parse_str(format!(
            r#"(module {ajout} (memory (export "memory") 1) (data (i32.const 16) "{infos}") (data (i32.const 512) "remplacé\ff")
            (func (export "lz_contrat") (result i32) i32.const 1)
            (func (export "lz_reserver") (param i32) (result i32) i32.const 1024)
            (func (export "lz_infos") (result i64) i64.const {})
            (func (export "lz_envoi") (result i64) {envoi})
            (func (export "lz_affichage") (result i64) i64.const 0))"#,
            (16u64 << 32) + n as u64
        ))
        .unwrap()
    }

    fn installer(e: &mut Extensions, b: &Base, m: Vec<u8>) {
        let c = e.lire(m).unwrap();
        e.installer(b, c).unwrap();
    }

    #[test]
    fn installee_remplacee_retiree() {
        let b = Base::memoire().unwrap();
        let mut e = Extensions::charger(&b).unwrap();
        assert_eq!(e.a_l_envoi("a"), None);
        let bon = format!("i64.const {}", (512u64 << 32) + 9);
        let c = e.lire(module("Essai !", &bon, "")).unwrap();
        assert_eq!((c.infos.nom.as_str(), c.infos.auteur.as_str(), c.remplace.is_none()), ("Essai !", "moi", true));
        assert_eq!(e.a_l_envoi("a"), None, "rien avant l'accord");
        e.installer(&b, c).unwrap();
        assert_eq!(e.a_l_envoi("a").as_deref(), Some("remplacé"));
        assert_eq!(e.a_l_envoi(" "), None);
        // Toujours là au lancement suivant ; le même nom remplace.
        let mut e = Extensions::charger(&b).unwrap();
        assert_eq!(e.a_l_envoi("a").as_deref(), Some("remplacé"));
        let c = e.lire(module("essai", "i64.const 0", "")).unwrap();
        assert_eq!(c.remplace.as_deref(), Some("1"));
        e.installer(&b, c).unwrap();
        assert_eq!((e.toutes().len(), e.a_l_envoi("a")), (2, None));
        e.retirer(&b, "essai").unwrap();
        assert_eq!(Extensions::charger(&b).unwrap().toutes().len(), 1);
    }

    /// Celle qui se tient mal est coupée, le texte part intact et Lazarus continue.
    #[test]
    fn mauvaise_conduite() {
        for (cas, corps) in [
            ("boucle", "(loop br 0) unreachable".to_string()),
            ("panique", "unreachable".into()),
            ("gourmande", "(loop (drop (memory.grow (i32.const 64))) br 0) unreachable".into()),
            ("recursive", "call 3".into()),
            ("hors de sa mémoire", format!("i64.const {}", (0xFFFF_FFF0u64 << 32 | 100) as i64)),
            ("pas de l'UTF-8", format!("i64.const {}", (512u64 << 32) + 10)),
            ("interminable", "i64.const 65537".into()),
        ] {
            let b = Base::memoire().unwrap();
            let mut e = Extensions::charger(&b).unwrap();
            installer(&mut e, &b, module("Essai", &corps, ""));
            let t = std::time::Instant::now();
            assert_eq!(e.a_l_envoi("bonjour"), None, "{cas}");
            assert!(t.elapsed().as_secs() < 2, "{cas}");
            assert_eq!(e.pannes(&b).unwrap(), ["Essai"], "{cas}");
            assert!(e.pannes(&b).unwrap().is_empty());
            assert!(!Extensions::charger(&b).unwrap().toutes()[1].active, "{cas}");
        }
    }

    #[test]
    fn refusees() {
        let e = Extensions::charger(&Base::memoire().unwrap()).unwrap();
        let refus = |m: Vec<u8>| e.lire(m).err().unwrap();
        assert!(refus(b"MZ".to_vec()).contains("n'est pas une extension"));
        assert!(refus(wat::parse_str("(module)").unwrap()).contains("n'est pas une extension"));
        assert!(refus(vec![0; MAX_MODULE + 1]).contains("trop grosse"));
        assert!(refus(module("x", "i64.const 0", r#"(import "env" "f" (func))"#)).contains("accès"));
        assert!(refus(module("!", "i64.const 0", "")).contains("n'est pas une extension"));
        assert!(refus(module("x", "i64.const 0", "(start $s) (func $s (loop br 0))")).contains("démarre"));
        assert_eq!(propre("a\u{202E}b\tc ", 9), "abc");
    }

    /// La vraie extension, compilée en module comme le ferait son auteur : même résultat que le code livré.
    #[test]
    fn latex_en_module() {
        let racine = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let cible = racine.join("target/extensions");
        let ok = std::process::Command::new(env!("CARGO"))
            .args(["build", "--release", "--locked", "--target", "wasm32-unknown-unknown", "-p", "extension-latex", "--target-dir"])
            .arg(&cible)
            .current_dir(&racine)
            .status()
            .unwrap();
        assert!(ok.success(), "rustup target add wasm32-unknown-unknown");
        let m = std::fs::read(cible.join("wasm32-unknown-unknown/release/extension_latex.wasm")).unwrap();
        let b = Base::memoire().unwrap();
        let mut e = Extensions::charger(&b).unwrap();
        // Sans confusion possible avec celle qui est livrée.
        installer(&mut e, &b, m);
        assert_eq!((e.toutes().len(), e.toutes()[0].active, e.toutes()[1].active), (2, false, true));
        assert_eq!(e.toutes()[0].infos, e.toutes()[1].infos);
        let long = r"soit $\frac{a+b}{2} \in \mathbb{R}$ ".repeat(500);
        for t in [r"tu es dans $\mathbb{R}$", "5$ et 10$", r"é $\sum_{i=1}^{n} i^2$ 👍🏽", &long] {
            assert_eq!(e.a_l_envoi(t), extension_latex::convertir(t));
            assert_eq!(e.a_l_affichage(t), extension_latex::convertir(t));
        }
        assert!(e.pannes(&b).unwrap().is_empty());
    }

    #[test]
    fn fonctions_coupees() {
        let b = Base::memoire().unwrap();
        let mut e = Extensions::charger(&b).unwrap();
        assert!(Fonction::TOUTES.iter().all(|f| e.a(*f)));
        e.regler_fonction(&b, Fonction::Gifs, false).unwrap();
        let mut e = Extensions::charger(&b).unwrap();
        assert!(!e.a(Fonction::Gifs) && e.a(Fonction::Appels));
        e.regler_fonction(&b, Fonction::Gifs, true).unwrap();
        assert!(Extensions::charger(&b).unwrap().a(Fonction::Gifs));
    }
}
