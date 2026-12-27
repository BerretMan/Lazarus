# Lazarus

Centraliseur de messageries (WhatsApp, Telegram, Instagram, SMS et RCS par Google Messages) et messagerie chiffrée maison basée sur libsignal.
Rust 2024, egui/eframe, tokio ; PC (Linux) et Android (`NativeActivity`). Code, commentaires et interface en français. Licence AGPL-3.0-only.

## Carte
- `crates/lazarus-core` : modèle, base SQLite, `Hub`, contrat `Commande` / `Evenement`, `pilote` (reprise, saisie, déconnexion).
- `crates/lazarus-reseaux` : `telegram.rs` (grammers), `whatsapp.rs` (whatsapp-rust), `instagram.rs` (site web, cookie `sessionid`, faux site dans les tests), `google.rs` (gmessages-proto, SMS et RCS ; cookies du compte dans `trousseau.rs`, jamais en clair dans un fichier : trousseau du bureau, Keystore sur Android), `navigateur.rs` (fenêtre de connexion, Instagram et Google ; sur Android `navigateur_android.rs` et `PageWeb.java`, Google seulement), `web.rs` (aperçus de liens et reels publics, sans compte) ; `brancher()` les ajoute au hub.
- `crates/lazarus-chiffre` : `coffre.rs` (libsignal, une transaction par opération), `magasin.rs` (stockage des clés), `relais.rs` (HTTP), `service.rs` (connecteur), `ticket.rs`.
- `crates/lazarus-appel` : appels vocaux. `lib.rs` (`Telephone`, son propre fil, indépendant de la fenêtre), `ligne.rs` (iroh, une clé par appel), `moteur.rs` (Opus, anti-écho), `voix.rs` (déformation), `son.rs` (cpal), `dictee.rs` (enregistrement d'un message vocal). Les invitations passent par le coffre (`lazarus-core/src/appel.rs`).
- `crates/lazarus-vocal` : fichiers des messages vocaux, sans matériel ni réseau (écrit de l'Ogg Opus, lit aussi AAC, MP3, WAV ; courbe).
- `crates/lazarus-extension` : kit des extensions (trait `Extension`, `exporter!`) ; `extensions/latex` : la première, livrée d'office ; guide dans `extensions/README.md`. Hôte : `lazarus-core/src/extensions.rs` (wasmi, modules dans la base), page `lazarus-ui/src/ui/extensions.rs`. Une fonction que l'on peut couper s'ajoute à `Fonction`.
- `crates/lazarus-synchro` : liaison directe entre les appareils d'une personne (iroh) et mise en relation ; ce qui circule est décidé par `lazarus-core/src/synchro.rs` (journal par déclencheurs SQL, testé avec deux hubs).
- `crates/lazarus-ui` : interface partagée ; `lecteur.rs` lit les vidéos et les vocaux, `ui/vocal.rs` leur bulle et la barre d'enregistrement, `ui/gifs.rs` cherche des GIF (KLIPY, `lazarus-core/src/gifs.rs`), `ui/theme.rs` porte les thèmes. `ui/fiche.rs` : profil d'une personne ou membres d'un groupe. `ui/polices.rs` : lettres décorées et écritures non latines. `apps/desktop`, `apps/android` : points d'entrée.
- `.github/workflows/ci.yml` : un envoi sur `main` publie une version que les applications installent (`lazarus-core/src/maj.rs`, `lazarus-ui/src/maj.rs`).
- `vendor/gmessages-proto` : copie de la bibliothèque avec un ajout, voir son `LAZARUS.md`. Ne pas la reformater.
- `server/` : relais Cloudflare Worker + D1.

## Commandes
- `protoc` est requis (libsignal) : `sudo apt install protobuf-compiler`, ou `PROTOC=/chemin/protoc`. Le son des vidéos demande `libasound2-dev`.
- `rustup target add wasm32-unknown-unknown` : un test compile l'extension LaTeX en module.
- `cargo test --workspace --exclude lazarus-android` ; `cargo clippy --workspace --exclude lazarus-android --all-targets -- -D warnings` ; `cargo fmt --all`.
- `cd server && npm test` ; `npm run dev -- 8788` lance un relais local.
- `cargo run -- --demo` : interface avec conversations factices. `--dump` : liste sans interface.
- Deux instances : `LAZARUS_DOSSIER=/tmp/a LAZARUS_RELAIS=http://127.0.0.1:8788 cargo run`.
- `apps/android/build-apk.sh debug` (`LAZARUS_ABIS=x86_64` pour l'émulateur).

## Règles
- Aucune cryptographie écrite à la main : tout passe par libsignal, à l'étiquette git figée.
- L'état d'une session et son message s'écrivent dans la même transaction, avant l'envoi et avant l'accusé au relais.
- L'adresse d'un contact est l'empreinte de sa clé d'identité. Ne jamais accepter une clé qui ne correspond pas.
- La couleur `SCEAU` et le cadenas sont réservés aux conversations chiffrées par Lazarus.
- Appels : l'offre (clé publique et secret à usage unique) ne voyage que dans un message libsignal, jamais dans un annuaire. La déformation s'applique avant l'encodage. Débit constant.
- Extensions : aucune fonction de l'hôte n'est donnée à un module, son carburant et sa mémoire sont bornés, et ce qu'elle change se voit avant l'envoi. Changer le contrat (`lz_*`) demande de monter `CONTRAT`.
- Synchro : `oublier_reseau` (déconnexion) ne se propage jamais, `retirer` toujours. Un réseau n'est échangé que si le même compte est relié des deux côtés. Les clés Lazarus ne quittent pas leur appareil : l'autre est « invité » (`Hub::invite`).
- Ne jamais journaliser texte, numéro, jeton ou ticket. `Commande` n'affiche pas son contenu en `Debug`.
- `rusqlite` reste en 0.43 : whatsapp-rust impose `libsqlite3-sys` 0.40, et il ne peut y en avoir qu'un.
- Clés Telegram, `.env` et clés de signature Android ne sont jamais commités.
