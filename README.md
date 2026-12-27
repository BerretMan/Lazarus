# Lazarus

> **Projet 100 % vibe codé.** Tout le code a été écrit par une IA (Claude, d'Anthropic), guidée et testée à l'usage par un humain. Aucun expert en sécurité ne l'a relu. Lisez les [limites](#limites) avant de lui confier quoi que ce soit d'important.

## Le principe

Vos conversations sont éparpillées entre plusieurs applications. Lazarus les réunit dans une seule, sur Linux et Android :

- **Tout au même endroit** : WhatsApp, Telegram, Instagram, et les SMS et RCS (par Google Messages, téléphone allumé et connecté). Les comptes d'une même personne se regroupent.
- **Une messagerie à soi** : entre utilisateurs de Lazarus, messages et appels vocaux sont chiffrés de bout en bout.
- **Sans intermédiaire** : l'application se connecte elle-même à chaque réseau, et vos messages restent sur vos appareils. Aucun serveur de Lazarus ne voit vos conversations WhatsApp, Telegram, Instagram ou SMS.
- **Sur tous vos appareils** : le téléphone et le PC se synchronisent directement.
- **À votre goût** : chaque fonction se désactive, et des [extensions](#extensions) en Rust s'ajoutent.

## Installer

Dans la [dernière version](https://github.com/BerretMan/Lazarus/releases/latest) :

- **Android** : ouvrir `lazarus.apk` sur le téléphone et accepter l'installation.
- **Linux** : télécharger `lazarus-linux-x86_64.tar.gz`, puis `tar xzf lazarus-linux-x86_64.tar.gz && ./lazarus-linux-x86_64/install.sh`.

Lazarus cherche ensuite les nouvelles versions tout seul. Sur Linux il les installe pour le prochain lancement ; sur Android il propose, et le système demande votre accord. Cela se coupe dans « Paramètres ».

## Messagerie chiffrée

Lazarus utilise [libsignal](https://github.com/signalapp/libsignal), la bibliothèque de Signal : PQXDH, Double Ratchet et SPQR (résistance aux ordinateurs quantiques).
On crée son compte avec un simple nom. On ajoute quelqu'un avec son **numéro de téléphone**, si WhatsApp est relié des deux côtés : Lazarus lui envoie une invitation par WhatsApp, et la personne n'a qu'à l'accepter dans son Lazarus.
L'invitation porte un **ticket**, qui contient l'empreinte de la clé. Sans WhatsApp, on peut échanger les tickets soi-même (QR code ou texte). Le relais ne voit jamais de numéro.

Les messages passent par un petit **relais** (`server/`), qui les garde jusqu'à leur réception, 30 jours au plus.

| Le relais voit | Le relais ne voit pas |
|---|---|
| le compte destinataire | le texte |
| l'heure et une taille arrondie | le nom et la clé de l'expéditeur |
| l'adresse IP de qui s'y connecte | la liste des contacts |

Qui exploite le relais peut toutefois rapprocher les adresses IP et les horaires pour deviner qui parle à qui.

## Appels

Le combiné, en haut d'une conversation Lazarus, appelle ce contact. L'invitation voyage dans un message chiffré par libsignal ; la voix passe ensuite directement d'un appareil à l'autre, chiffrée (QUIC et TLS 1.3, par [iroh](https://github.com/n0-computer/iroh)) avec une clé créée pour cet appel et jetée après. Quand les deux réseaux empêchent une liaison directe, un relais public d'iroh transporte la voix sans pouvoir l'écouter. Le débit est constant : la taille des paquets ne trahit pas ce qui se dit.

« Déformer ma voix » (pendant l'appel, avant de répondre ou dans « Paramètres ») remplace la voix par une voix artificielle, avant qu'elle quitte l'appareil. Sa hauteur et sa mélodie ne sont jamais envoyées. Les mots, l'accent, le débit et les bruits de fond peuvent toujours trahir quelqu'un : ce n'est pas un anonymat.

## Extensions

Dans les paramètres, chaque fonction (GIF, messages vocaux, appels, aperçus de liens) se désactive, et des extensions s'ajoutent. L'extension LaTeX est livrée avec Lazarus, à activer : « tu es dans `$\mathbb{R}$` » part « tu es dans ℝ », sur tous les réseaux.

Une extension est un petit programme Rust compilé en WebAssembly. Le même fichier sert sur PC et Android :

```rust
impl Extension for Cri {
    const INFOS: Infos = Infos { nom: "Cri", description: "« !texte » part en majuscules.", version: "1.0", auteur: "Moi" };

    fn a_l_envoi(&mut self, texte: &str) -> Option<String> {
        texte.strip_prefix('!').map(str::to_uppercase)
    }
}
```

**[Guide : écrire et installer une extension](extensions/README.md)**, avec [LaTeX](extensions/latex) comme exemple complet.

Une extension lit et change le texte des messages, y compris chiffrés, sans accès à Internet, aux fichiers ni aux comptes. Le résultat se voit avant l'envoi.

## Synchroniser ses appareils

Dans « Paramètres », partie « Appareils ». Reliez WhatsApp au même numéro sur les deux appareils, puis touchez « Retrouver mes autres appareils » : l'autre affiche la demande, on y tape le code à six chiffres. La demande passe par votre discussion WhatsApp avec vous-même et s'en efface ensuite. Sans WhatsApp, elle se copie à la main.

Les appareils se parlent ensuite **directement**, par une connexion chiffrée ([iroh](https://github.com/n0-computer/iroh)), quand Lazarus est ouvert des deux côtés. Sur le même réseau, rien ne passe par Internet pour les données ; ailleurs, un relais public d'iroh peut transporter les données chiffrées, sans pouvoir les lire. Il voit les adresses IP.

| | Sur l'autre appareil |
|---|---|
| Conversations, messages, suppressions | synchronisés, pour chaque compte relié des deux côtés |
| Regroupements de comptes, brouillons | synchronisés |
| Instagram | se relie tout seul : la session est copiée |
| WhatsApp, Telegram | à relier une fois, chaque appareil a sa propre session |
| SMS | à relier une fois, chaque appareil a sa propre liaison ; rien n'est échangé |
| Lazarus | l'appareil qui a le compte garde les clés ; l'autre lit et écrit à travers lui |

## Limites

- **L'intégration de libsignal dans Lazarus n'a pas été auditée.** Le protocole est celui de Signal, pas l'assurance qui va avec.
- Les fichiers locaux (messages, clés, sessions) ne sont pas chiffrés : ils sont seulement réservés à votre session (droits 0600, ou bac à sable Android).
- WhatsApp et Instagram n'autorisent pas les clients non officiels et peuvent suspendre un compte. Commencez avec un compte secondaire.
- Les SMS et RCS passent par Google Messages. La liaison se fait par le compte Google, dans une fenêtre de navigateur séparée (sur Android, une page dans l'application, qui se présente comme Chrome car Google refuse parfois les pages intégrées), puis par un emoji à toucher dans Google Messages. Les cookies de ce compte, qui ouvrent bien plus que les SMS, vont dans le trousseau du système (GNOME, KWallet) et jamais dans un fichier ; sur Android, ils sont chiffrés par une clé que le Keystore ne laisse pas sortir. Google exige pour certains comptes une vérification anti-robot : après la connexion, la fenêtre se rouvre, ou reste ouverte, quelques secondes pour que son propre code la fasse. Google peut changer ces règles à tout moment, et la liaison cesser de marcher. Sur PC, sans navigateur compatible ou sans trousseau, Lazarus propose un QR code, que Google semble avoir abandonné.
- Lazarus n'ajoute aucun chiffrement à WhatsApp, Telegram, Instagram ou aux SMS.
- Les clés d'un compte Lazarus vivent sur un seul appareil. Le perdre, c'est perdre le compte. Un appareil synchronisé n'envoie et ne reçoit ses messages Lazarus que lorsque celui qui a les clés est ouvert. Deux comptes déjà créés sur deux appareils restent séparés.
- Retirer un appareil arrête la synchronisation, mais n'efface pas ce qu'il a déjà. S'il est perdu, fermez aussi ses sessions sur chaque réseau.
- Instagram passe par l'interface non documentée de son site : relève toutes les 45 s environ, et elle peut cesser de marcher sans prévenir. La connexion se fait dans une fenêtre Chrome ou Chromium séparée, sur le site d'Instagram, ou en collant le cookie `sessionid`.
- Les comptes d'une même personne se regroupent à la main, depuis le « Profil » ouvert en haut d'une conversation. Chaque réseau garde son propre fil, en onglets.
- Les vidéos MP4 (H.264, son AAC) se lisent dans l'application : un clic les télécharge puis les lance, 25 Mo au plus. Les reels publics aussi, y compris depuis un lien reçu sur un autre réseau, sans passer par votre compte.
- Le premier lien d'un message a son aperçu. Il est chargé d'office pour les grands sites connus ; pour les autres, il faut cliquer sur « Afficher l'aperçu », car aller voir un site lui révèle votre adresse IP.
- Toucher le nom en haut d'une conversation ouvre le profil de la personne (photo, réseaux, pseudo ou numéro), ou la liste des membres d'un groupe.
- Images, GIF, autocollants reçus, photos de profil et réactions marchent partout. Sur Android, les GIF et autocollants du clavier se joignent au message. Vers WhatsApp, un GIF part converti en MP4, seule forme qu'il anime. Plusieurs photos ou vidéos reçues d'un coup sur Instagram s'affichent l'une sous l'autre. Sur Instagram, le texte joint à une image part dans un second message, et modifier ou supprimer un message n'est pas encore possible.
- Les messages vocaux s'écoutent et s'enregistrent partout, quinze minutes au plus. Sur Telegram, une musique jointe reste une simple mention. Vers Instagram, ils partent comme le fait son site, qui peut changer. Par SMS, selon l'opérateur et le téléphone d'en face, un vocal peut ne pas passer ; les vieux vocaux AMR reçus s'enregistrent sans pouvoir être lus ici.
- Pas encore de groupes chiffrés, ni de réception Android quand l'appli est fermée : un appel n'y sonne que si elle tourne encore.
- Un appel montre à votre contact votre adresse IP. Il se passe sur l'appareil qui porte le compte Lazarus, pas sur un appareil relié ensuite.

## Compiler

Il faut Rust 1.96 ou plus récent et `protoc` (`sudo apt install protobuf-compiler`), ainsi que les en-têtes ALSA pour le son (`sudo apt install libasound2-dev`).

```sh
rustup target add wasm32-unknown-unknown  # pour les tests des extensions
cargo run -- --demo        # essayer l'interface sans compte
cargo run --release
apps/android/build-apk.sh  # APK debug (SDK, NDK et cargo-ndk requis)
```

Telegram exige des identifiants gratuits, à créer sur <https://my.telegram.org> : variables `TELEGRAM_API_ID` et `TELEGRAM_API_HASH`, lues au lancement ou à la compilation (voir `.env.example`).

Les GIF viennent de KLIPY (Google a fermé l'accès à Tenor le 30 juin 2026), avec une clé gratuite à créer sur <https://partner.klipy.com> : chacun peut saisir la sienne dans le bouton « GIF », ou elle est fournie à tous par la variable `KLIPY_CLE`. KLIPY reçoit les mots cherchés et l'adresse IP, rien des conversations.

## Publier

Chaque envoi sur `main` publie une version si les tests passent (`.github/workflows/ci.yml`) : le numéro augmente seul. « [skip ci] » dans le message du commit l'évite. Secrets de l'environnement `release` : `ANDROID_KEYSTORE_BASE64`, `ANDROID_KEYSTORE_PASS`, `TELEGRAM_API_ID`, `TELEGRAM_API_HASH`, et `KLIPY_CLE` (facultatif).

## Relais

```sh
cd server
npm test
npm run dev -- 8788        # relais local
```

Le déploiement sur Cloudflare est décrit dans `server/wrangler.toml`. L'adresse obtenue s'écrit dans `RELAIS_PUBLIC` (`crates/lazarus-chiffre/src/relais.rs`) : l'inscription ne demande alors plus que le nom. `LAZARUS_RELAIS` passe avant ; sans l'un ni l'autre, l'appli demande l'adresse.

## Licence

AGPL-3.0-only, comme libsignal.
