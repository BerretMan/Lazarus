# Écrire une extension Lazarus

Une extension est un programme Rust compilé en WebAssembly. Le même fichier `.wasm` marche sur PC et sur Android.

Elle peut changer :

- le texte que vous écrivez, avant l'envoi (`a_l_envoi`) : le résultat s'affiche au-dessus de la saisie pendant que vous tapez ;
- le texte des messages affichés (`a_l_affichage`) : le message enregistré, lui, ne change pas.

Elle ne peut rien faire d'autre : ni réseau, ni fichiers, ni horloge, ni boutons dans l'interface.

## Démarrer

```sh
rustup target add wasm32-unknown-unknown
cargo new --lib mon-extension
```

`Cargo.toml` :

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
lazarus-extension = { git = "https://github.com/BerretMan/Lazarus" }
```

`src/lib.rs` :

```rust
use lazarus_extension::{Extension, Infos, exporter};

#[derive(Default)]
struct Cri;

impl Extension for Cri {
    const INFOS: Infos = Infos {
        nom: "Cri",
        description: "Un message qui commence par « ! » part en majuscules.",
        version: "1.0",
        auteur: "Moi",
    };

    fn a_l_envoi(&mut self, texte: &str) -> Option<String> {
        texte.strip_prefix('!').map(str::to_uppercase)
    }
}

exporter!(Cri);
```

Rendre `None` laisse le texte tel quel.

```sh
cargo build --release --target wasm32-unknown-unknown
```

Puis, dans Lazarus : **Paramètres**, **Extensions**, **Installer une extension…**, et choisir
`target/wasm32-unknown-unknown/release/mon_extension.wasm`. Réinstaller une extension du même nom la remplace.

## Règles

- Le résultat ne dépend que du texte : les deux fonctions sont appelées souvent, et l'affichage garde ses résultats en mémoire.
- `a_l_affichage` peut recevoir un texte déjà passé par `a_l_envoi` : il ne doit pas le transformer une seconde fois.
- Un résultat vide est ignoré.
- Une extension qui panique, dépasse 32 Mo de mémoire ou calcule trop longtemps est désactivée, et le texte part comme il a été écrit.
- Module : 4 Mo au plus. Texte : 64 Ko au plus.
- Une bibliothèque qui demande des fonctions au système (`wasm-bindgen`, WASI, l'heure, le hasard) fait refuser le module.
- Plusieurs extensions actives se suivent : chacune reçoit le texte rendu par la précédente.

## Exemple complet

[`latex/`](latex) est livrée avec Lazarus : « tu es dans `$\mathbb{R}$` » part « tu es dans ℝ ». Elle se teste comme n'importe
quel programme Rust (`cargo test -p extension-latex`). Une formule sans équivalent en texte (matrices, `\hat{ab}`) reste en LaTeX.
