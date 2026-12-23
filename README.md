# Lazarus

Une seule application, sur Linux et Android, pour :

- lire et écrire ses messages **WhatsApp**, **Telegram** et **Instagram** ;
- échanger des messages **chiffrés de bout en bout** avec d'autres utilisateurs de Lazarus.

> Projet en développement. Voir « Limites » avant de lui confier quoi que ce soit d'important.

## Messagerie chiffrée

Lazarus utilise [libsignal](https://github.com/signalapp/libsignal), la bibliothèque de Signal : PQXDH, Double Ratchet et SPQR (résistance aux ordinateurs quantiques).
Il n'y a ni numéro ni e-mail. On ajoute un contact avec son **ticket** (QR code ou texte), qui contient l'empreinte de sa clé.

Les messages passent par un petit **relais** (`server/`), qui les garde jusqu'à leur réception, 30 jours au plus.

| Le relais voit | Le relais ne voit pas |
|---|---|
| le compte destinataire | le texte |
| l'heure et une taille arrondie | le nom et la clé de l'expéditeur |
| l'adresse IP de qui s'y connecte | la liste des contacts |

Qui exploite le relais peut toutefois rapprocher les adresses IP et les horaires pour deviner qui parle à qui.

## Limites

- **L'intégration de libsignal dans Lazarus n'a pas été auditée.** Le protocole est celui de Signal, pas l'assurance qui va avec.
- Les fichiers locaux (messages, clés, sessions) ne sont pas chiffrés : ils sont seulement réservés à votre session (droits 0600, ou bac à sable Android).
- WhatsApp et Instagram n'autorisent pas les clients non officiels et peuvent suspendre un compte. Commencez avec un compte secondaire.
- Lazarus n'ajoute aucun chiffrement à WhatsApp, Telegram ou Instagram.
- Un compte Lazarus vit sur un seul appareil. Le perdre, c'est perdre le compte. PC et téléphone sont deux contacts distincts.
- Instagram passe par l'interface non documentée de son site : relève toutes les 45 s environ, et elle peut cesser de marcher sans prévenir. La connexion se fait dans une fenêtre Chrome ou Chromium séparée, sur le site d'Instagram, ou en collant le cookie `sessionid`.
- Images, GIF et photos de profil sont reçus partout ; l'envoi d'images marche partout sauf sur Instagram. Réactions et modifications : WhatsApp et Telegram pour l'instant.
- Pas encore de groupes chiffrés, d'envoi de médias, d'appels, ni de réception Android quand l'appli est fermée.

## Compiler

Il faut Rust 1.96 ou plus récent et `protoc` (`sudo apt install protobuf-compiler`).

```sh
cargo run -- --demo        # essayer l'interface sans compte
cargo run --release
apps/android/build-apk.sh  # APK debug (SDK, NDK et cargo-ndk requis)
```

Telegram exige des identifiants gratuits, à créer sur <https://my.telegram.org> : variables `TELEGRAM_API_ID` et `TELEGRAM_API_HASH`, lues au lancement ou à la compilation (voir `.env.example`).

## Relais

```sh
cd server
npm test
npm run dev -- 8788        # relais local
```

Le déploiement sur Cloudflare est décrit dans `server/wrangler.toml`. L'adresse obtenue s'écrit dans `RELAIS_PUBLIC` (`crates/lazarus-chiffre/src/relais.rs`) : l'inscription ne demande alors plus que le nom. `LAZARUS_RELAIS` passe avant ; sans l'un ni l'autre, l'appli demande l'adresse.

## Licence

AGPL-3.0-only, comme libsignal.
