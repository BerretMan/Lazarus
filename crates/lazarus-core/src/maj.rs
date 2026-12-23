//! Mises à jour publiées sur GitHub à chaque envoi sur `main` (voir `.github/workflows/ci.yml`).
//!
//! La somme SHA-256 détecte un fichier abîmé, pas un compte GitHub piraté : elle vient du même endroit que l'archive.
use crate::net::client_builder;
use std::time::Duration;

pub const DEPOT: &str = "https://github.com/BerretMan/Lazarus";
const DERNIERE: &str = "https://api.github.com/repos/BerretMan/Lazarus/releases/latest";
/// Noms fixes, partagés avec la publication.
const LINUX: &str = "lazarus-linux-x86_64.tar.gz";
const APK: &str = "lazarus.apk";
const SOMMES: &str = "SHA256SUMS";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Vrai pour un programme construit par la publication. Une version compilée à la main ne se met pas à jour seule :
/// elle peut être plus récente que ce qui est en ligne, malgré son numéro.
pub fn publiee() -> bool {
    option_env!("LAZARUS_PUBLIEE").is_some_and(|v| !v.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub nom: String,
    /// Archive ou APK.
    pub paquet: String,
    pub sommes: String,
}

fn numero(v: &str) -> Option<[u32; 3]> {
    let l = v.trim_start_matches('v').split('.').map(|x| x.parse().ok()).collect::<Option<Vec<u32>>>()?;
    l.try_into().ok()
}

/// La version décrite par GitHub, si elle est plus récente et complète pour cet appareil.
fn choisir(json: &[u8], actuelle: &str, paquet: &str) -> Result<Option<Version>, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| "Réponse de GitHub illisible.")?;
    let nom = v["tag_name"].as_str().unwrap_or_default().trim_start_matches('v');
    let (Some(n), Some(a)) = (numero(nom), numero(actuelle)) else { return Err("Numéro de version illisible.".into()) };
    if n <= a {
        return Ok(None);
    }
    let adresse = |x: &str| {
        let f = v["assets"].as_array()?.iter().find(|f| f["name"] == x)?;
        f["browser_download_url"].as_str().map(str::to_string)
    };
    match (adresse(paquet), adresse(SOMMES)) {
        (Some(paquet), Some(sommes)) => Ok(Some(Version { nom: nom.into(), paquet, sommes })),
        _ => Err(format!("La version {nom} est incomplète sur GitHub.")),
    }
}

async fn demander(url: &str) -> Result<reqwest::Response, String> {
    let c = client_builder()
        .user_agent("Lazarus")
        .https_only(!cfg!(test))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "Client HTTP indisponible.")?;
    let r = c.get(url).send().await.map_err(|_| "GitHub est injoignable. Vérifiez la connexion.")?;
    match r.status().as_u16() {
        200 => Ok(r),
        403 | 429 => Err("GitHub limite les demandes. Réessayez dans une heure.".into()),
        404 => Err("Aucune version publiée pour l'instant.".into()),
        s => Err(format!("GitHub a répondu {s}.")),
    }
}

async fn lire(url: &str) -> Result<Vec<u8>, String> {
    let mut r = demander(url).await?;
    let mut o = vec![];
    while let Some(b) = r.chunk().await.map_err(|_| "Réponse de GitHub interrompue.")? {
        o.extend_from_slice(&b);
        if o.len() > 1024 * 1024 {
            return Err("Réponse de GitHub trop longue.".into());
        }
    }
    Ok(o)
}

/// `None` : déjà à jour.
pub async fn chercher() -> Result<Option<Version>, String> {
    choisir(&lire(DERNIERE).await?, VERSION, if cfg!(target_os = "android") { APK } else { LINUX })
}

#[cfg(not(target_os = "android"))]
pub use pc::installer;

#[cfg(not(target_os = "android"))]
mod pc {
    use super::*;
    use sha2::{Digest, Sha256};
    use std::io::{Read, Write};
    use std::os::unix::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    /// Bien plus que nécessaire : évite seulement de remplir le disque.
    const MAX: u64 = 400 * 1024 * 1024;

    /// Fichier effacé quoi qu'il arrive.
    struct Provisoire(PathBuf);
    impl Drop for Provisoire {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn programme() -> Result<PathBuf, String> {
        let p = std::env::current_exe().map_err(|_| "Programme introuvable.")?;
        // Linux ajoute ceci quand le fichier a été remplacé pendant l'exécution.
        Ok(p.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).unwrap_or(p))
    }

    /// Remplace le programme en cours par la version `v` et rend son chemin. Elle servira au prochain lancement.
    pub async fn installer(v: &Version, progres: impl Fn(u64, Option<u64>)) -> Result<PathBuf, String> {
        let cible = programme()?;
        remplacer(v, &cible, progres).await?;
        Ok(cible)
    }

    pub(super) async fn remplacer(v: &Version, cible: &Path, progres: impl Fn(u64, Option<u64>)) -> Result<(), String> {
        let refus = |e: std::io::Error| format!("Impossible d'écrire à côté du programme ({}).", e.kind());
        let sommes = lire(&v.sommes).await?;
        let sommes = String::from_utf8_lossy(&sommes);
        let attendue = sommes.lines().filter_map(|l| l.split_once("  ")).find(|l| l.1 == LINUX).ok_or("Somme de contrôle absente.")?.0;
        let voisin = |x: &str| Provisoire(cible.with_file_name(format!(".lazarus-{}.{x}", std::process::id())));
        // Même dossier que le programme : le remplacement final est alors instantané, sans état intermédiaire.
        let (archive, neuf) = (voisin("archive"), voisin("neuf"));
        let mut f = std::fs::File::create(&archive.0).map_err(refus)?;
        let mut r = demander(&v.paquet).await?;
        let (total, mut recus, mut somme) = (r.content_length(), 0u64, Sha256::new());
        while let Some(b) = r.chunk().await.map_err(|_| "Téléchargement interrompu.")? {
            recus += b.len() as u64;
            if recus > MAX {
                return Err("Archive trop lourde.".into());
            }
            somme.update(&b);
            f.write_all(&b).map_err(refus)?;
            progres(recus, total);
        }
        drop(f);
        let obtenue: String = somme.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if obtenue != attendue {
            return Err("Le fichier reçu est abîmé. Réessayez.".into());
        }
        let (a, n, c) = (archive.0.clone(), neuf.0.clone(), cible.to_path_buf());
        let extraire = move || -> Result<(), String> {
            extraire(&a, &n)?;
            std::fs::rename(&n, &c).map_err(refus)
        };
        tokio::task::spawn_blocking(extraire).await.map_err(|_| "Installation interrompue.")?
    }

    fn extraire(archive: &Path, neuf: &Path) -> Result<(), String> {
        let illisible = |_| "Archive illisible.".to_string();
        let f = std::fs::File::open(archive).map_err(illisible)?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(f));
        for e in tar.entries().map_err(illisible)? {
            let e = e.map_err(illisible)?;
            let voulu = e.header().entry_type().is_file() && e.path().is_ok_and(|p| p.file_name().is_some_and(|n| n == "lazarus"));
            if !voulu {
                continue;
            }
            let mut e = e.take(MAX);
            let mut debut = [0; 4];
            e.read_exact(&mut debut).map_err(illisible)?;
            if debut != *b"\x7fELF" {
                break;
            }
            let _ = std::fs::remove_file(neuf);
            let mut o = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(neuf).map_err(illisible)?;
            o.write_all(&debut).and_then(|()| std::io::copy(&mut e, &mut o)).and_then(|_| o.sync_all()).map_err(illisible)?;
            return Ok(());
        }
        Err("L'archive ne contient pas Lazarus.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_plus_recente_seulement() {
        let j = |tag: &str, noms: &[&str]| {
            let l: Vec<_> = noms.iter().map(|n| serde_json::json!({"name": n, "browser_download_url": format!("https://x/{n}")})).collect();
            serde_json::json!({"tag_name": tag, "assets": l}).to_string().into_bytes()
        };
        let tout = [LINUX, APK, SOMMES];
        let v = choisir(&j("v0.1.10", &tout), "0.1.9", APK).unwrap().unwrap();
        assert_eq!((v.nom.as_str(), v.paquet.as_str(), v.sommes.as_str()), ("0.1.10", "https://x/lazarus.apk", "https://x/SHA256SUMS"));
        for vieille in ["v0.1.9", "v0.1.8", "v0.0.99"] {
            assert_eq!(choisir(&j(vieille, &tout), "0.1.9", LINUX), Ok(None), "{vieille}");
        }
        assert!(choisir(&j("v0.2.0", &[APK, SOMMES]), "0.1.9", LINUX).is_err(), "pas d'archive");
        assert!(choisir(&j("v0.2.0", &[LINUX]), "0.1.9", LINUX).is_err(), "pas de sommes");
        for x in ["v1.0", "v1.0.0-beta.1", "truc", ""] {
            assert!(choisir(&j(x, &tout), "0.1.9", LINUX).is_err(), "{x}");
        }
        assert!(choisir(b"<html>", "0.1.9", LINUX).is_err());
    }

    fn archive(nom: &str, contenu: &[u8]) -> Vec<u8> {
        let mut t = tar::Builder::new(flate2::write::GzEncoder::new(vec![], flate2::Compression::fast()));
        for (n, c) in [("lazarus-linux-x86_64/install.sh", &b"#!/bin/sh"[..]), (nom, contenu)] {
            let mut h = tar::Header::new_gnu();
            h.set_size(c.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            t.append_data(&mut h, n, c).unwrap();
        }
        t.into_inner().unwrap().finish().unwrap()
    }

    /// Le programme n'est remplacé que par une archive entière, conforme et qui contient bien un programme.
    #[tokio::test]
    async fn remplacement_du_programme() {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let bonne = archive("lazarus-linux-x86_64/lazarus", b"\x7fELF neuf");
        let script = archive("lazarus-linux-x86_64/lazarus", b"#!/bin/sh");
        let sans = archive("autre", b"\x7fELF");
        let somme = |o: &[u8]| Sha256::digest(o).iter().map(|b| format!("{b:02x}")).collect::<String>() + "  " + LINUX + "\n";
        let cas = [
            (bonne.clone(), somme(&bonne), Some(())),
            (bonne[..bonne.len() - 9].to_vec(), somme(&bonne), None),
            (bonne.clone(), "00  autre.tar.gz\n".into(), None),
            (script.clone(), somme(&script), None),
            (sans.clone(), somme(&sans), None),
            (b"abc".to_vec(), somme(b"abc"), None),
        ];
        let d = std::env::temp_dir().join(format!("lazarus-maj-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let cible = d.join("lazarus");
        for (n, (paquet, sommes, attendu)) in cas.into_iter().enumerate() {
            std::fs::write(&cible, "ancien").unwrap();
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", l.local_addr().unwrap());
            tokio::spawn(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    let mut b = [0; 2048];
                    let k = s.read(&mut b).await.unwrap();
                    let o = if b[..k].starts_with(b"GET /p") { paquet.clone() } else { sommes.clone().into_bytes() };
                    let _ =
                        s.write_all(format!("HTTP/1.1 200 X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", o.len()).as_bytes()).await;
                    let _ = s.write_all(&o).await;
                }
            });
            let v = Version { nom: "9.9.9".into(), paquet: format!("{url}/p"), sommes: format!("{url}/s") };
            let r = pc::remplacer(&v, &cible, |_, _| {}).await;
            assert_eq!(r.as_ref().ok(), attendu.as_ref(), "cas {n} : {r:?}");
            let voulu: &[u8] = if attendu.is_some() { b"\x7fELF neuf" } else { b"ancien" };
            assert_eq!(std::fs::read(&cible).unwrap(), voulu, "cas {n}");
            if attendu.is_some() {
                assert_eq!(std::fs::metadata(&cible).unwrap().permissions().mode() & 0o111, 0o111);
            }
            assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "cas {n} : fichier oublié");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
