//! Kit pour écrire une extension Lazarus en Rust. Guide : `extensions/README.md`.
//!
//! ```
//! use lazarus_extension::{Extension, Infos, exporter};
//!
//! #[derive(Default)]
//! struct Cri;
//!
//! impl Extension for Cri {
//!     const INFOS: Infos = Infos { nom: "Cri", description: "« !texte » part en majuscules.", version: "1.0", auteur: "Moi" };
//!
//!     fn a_l_envoi(&mut self, texte: &str) -> Option<String> {
//!         texte.strip_prefix('!').map(str::to_uppercase)
//!     }
//! }
//!
//! exporter!(Cri);
//! ```

/// Version du contrat entre Lazarus et ses extensions.
pub const CONTRAT: u32 = 1;

/// Ce que Lazarus montre avant l'installation. Le nom identifie l'extension : le réinstaller la remplace.
pub struct Infos {
    pub nom: &'static str,
    pub description: &'static str,
    pub version: &'static str,
    pub auteur: &'static str,
}

/// Rendre `None` laisse le texte tel quel. Les deux fonctions sont appelées souvent : elles doivent être rapides,
/// et donner toujours le même résultat pour le même texte.
pub trait Extension: Default + 'static {
    const INFOS: Infos;

    /// Texte de la saisie, tel qu'il partira. Appelée pendant la frappe : la personne voit le résultat avant d'envoyer.
    fn a_l_envoi(&mut self, _texte: &str) -> Option<String> {
        None
    }

    /// Texte d'un message, tel qu'il s'affiche ici. Le message enregistré ne change pas.
    fn a_l_affichage(&mut self, _texte: &str) -> Option<String> {
        None
    }
}

/// Fait du type donné l'extension de ce module WebAssembly. Sans effet hors de WebAssembly (tests, compilation directe).
#[macro_export]
macro_rules! exporter {
    ($t:ty) => {
        #[cfg(target_arch = "wasm32")]
        const _: () = {
            ::std::thread_local! {
                static EXTENSION: ::std::cell::RefCell<$t> = ::std::default::Default::default();
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_contrat() -> u32 {
                $crate::CONTRAT
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_reserver(taille: u32) -> u32 {
                $crate::liaison::reserver(taille)
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_infos() -> u64 {
                $crate::liaison::infos(&<$t as $crate::Extension>::INFOS)
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_envoi() -> u64 {
                $crate::liaison::appeler(|t| EXTENSION.with_borrow_mut(|e| $crate::Extension::a_l_envoi(e, t)))
            }

            #[unsafe(no_mangle)]
            extern "C" fn lz_affichage() -> u64 {
                $crate::liaison::appeler(|t| EXTENSION.with_borrow_mut(|e| $crate::Extension::a_l_affichage(e, t)))
            }
        };
    };
}

/// Passage des textes par la mémoire du module : l'hôte écrit là où `reserver` le dit, et lit là où `appeler` répond.
#[doc(hidden)]
#[cfg(target_arch = "wasm32")]
pub mod liaison {
    use super::Infos;
    use std::cell::RefCell;

    thread_local! {
        static ENTREE: RefCell<Vec<u8>> = const { RefCell::new(vec![]) };
        static SORTIE: RefCell<String> = const { RefCell::new(String::new()) };
    }

    pub fn reserver(taille: u32) -> u32 {
        ENTREE.with_borrow_mut(|e| {
            *e = vec![0; taille as usize];
            e.as_ptr() as u32
        })
    }

    /// Adresse dans les 32 bits hauts, longueur dans les 32 bas.
    fn rendre(t: String) -> u64 {
        SORTIE.with_borrow_mut(|s| {
            *s = t;
            (s.as_ptr() as u64) << 32 | s.len() as u64
        })
    }

    pub fn infos(i: &Infos) -> u64 {
        rendre([i.nom, i.description, i.version, i.auteur].map(|t| t.replace('\n', " ")).join("\n"))
    }

    /// Zéro : texte inchangé.
    pub fn appeler(f: impl FnOnce(&str) -> Option<String>) -> u64 {
        let t = String::from_utf8(ENTREE.take()).unwrap_or_default();
        f(&t).map_or(0, rendre)
    }
}
