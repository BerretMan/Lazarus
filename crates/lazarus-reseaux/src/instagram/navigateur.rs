//! Connexion par une vraie fenêtre de navigateur, sur un profil neuf et jetable : l'utilisateur s'identifie sur le site
//! d'Instagram, Lazarus ne voit jamais son mot de passe et ne touche pas à son profil habituel.
use super::acces::Acces;
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use rusqlite::{Connection, OpenFlags};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tokio::process::{Child, Command};

const PAGE: &str = "https://www.instagram.com/accounts/login/";
const SITES: [&str; 3] = ["instagram.com", ".instagram.com", "www.instagram.com"];
/// Tous de la famille Chromium : même rangement des cookies.
const CONNUS: [&str; 7] =
    ["google-chrome", "google-chrome-stable", "chromium", "chromium-browser", "brave-browser", "microsoft-edge", "vivaldi"];
/// Clé publique, la même partout : avec `--password-store=basic`, Chromium se contente de brouiller ses cookies.
const CLE: [u8; 16] = [0xfd, 0x62, 0x1f, 0xe5, 0xa2, 0xb4, 0x02, 0x53, 0x9d, 0xfa, 0x14, 0x7c, 0xa9, 0x27, 0x27, 0x78];

/// Un navigateur utilisable. Ceux de Snap et Flatpak ne peuvent pas écrire dans notre dossier.
pub fn trouver() -> Option<PathBuf> {
    let chemins = std::env::var_os("PATH")?;
    CONNUS.iter().find_map(|n| {
        std::env::split_paths(&chemins).map(|d| d.join(n)).find(|p| {
            let vrai = p.canonicalize().unwrap_or_default();
            vrai.is_file() && !vrai.starts_with("/snap") && !vrai.ends_with("snap") && !enrobe_snap(&vrai)
        })
    })
}

/// Ubuntu livre un petit script `chromium-browser` qui ne fait que lancer la version Snap.
fn enrobe_snap(p: &Path) -> bool {
    std::fs::metadata(p).is_ok_and(|m| m.len() < 8192) && std::fs::read_to_string(p).is_ok_and(|t| t.contains("/snap/bin"))
}

pub struct Fenetre {
    enfant: Child,
    profil: PathBuf,
}

impl Fenetre {
    pub fn ouvrir(programme: &Path, profil: PathBuf) -> Result<Self, String> {
        Self::lancer(programme, profil, &[PAGE])
    }

    fn lancer(programme: &Path, profil: PathBuf, args: &[&str]) -> Result<Self, String> {
        let _ = std::fs::remove_dir_all(&profil);
        let mut d = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut d, 0o700);
        d.create(&profil).map_err(|e| e.to_string())?;
        let enfant = Command::new(programme)
            .arg(format!("--user-data-dir={}", profil.display()))
            .args(["--password-store=basic", "--no-first-run", "--no-default-browser-check", "--disable-sync"])
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("Le navigateur ne s'ouvre pas : {e}"))?;
        Ok(Self { enfant, profil })
    }

    pub fn fermee(&mut self) -> bool {
        !matches!(self.enfant.try_wait(), Ok(None))
    }

    /// La session, dès que l'utilisateur est entré dans son compte.
    pub fn acces(&self) -> Option<Acces> {
        Acces::new(self.cookies(&SITES).ok()?, self.agent())
    }

    fn cookies(&self, sites: &[&str]) -> rusqlite::Result<Vec<(String, String)>> {
        // Une copie : le navigateur écrit dans l'original.
        let copie = self.profil.join("lazarus-cookies");
        let source = ["Default/Cookies", "Default/Network/Cookies"].map(|n| self.profil.join(n));
        let Some(source) = source.iter().find(|s| s.exists()) else { return Ok(vec![]) };
        if std::fs::copy(source, &copie).is_err() {
            return Ok(vec![]);
        }
        let cx = Connection::open_with_flags(&copie, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let version: i64 = cx.query_row("SELECT CAST(value AS INTEGER) FROM meta WHERE key='version'", [], |r| r.get(0))?;
        let mut s = cx.prepare("SELECT host_key,name,value,encrypted_value FROM cookies")?;
        let l = s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get(1)?, r.get::<_, String>(2)?, r.get::<_, Vec<u8>>(3)?)))?;
        let mut cookies = vec![];
        for x in l {
            let (site, nom, clair, code) = x?;
            if sites.contains(&site.as_str())
                && let Some(v) = if clair.is_empty() { dechiffrer(&code, version) } else { Some(clair) }
            {
                cookies.push((nom, v));
            }
        }
        Ok(cookies)
    }

    /// Le nom sous lequel ce navigateur se présente aux sites : seule sa version principale y figure.
    fn agent(&self) -> Option<String> {
        let v = std::fs::read_to_string(self.profil.join("Last Version")).ok()?;
        let v = v.split('.').next().filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit()))?;
        Some(format!("Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/{v}.0.0.0 Safari/537.36"))
    }

    /// Ferme la fenêtre et efface son profil, qui contient une copie de la session.
    pub async fn finir(mut self) {
        let _ = self.enfant.kill().await;
        // Ses processus secondaires peuvent encore écrire un instant.
        for _ in 0..20 {
            if std::fs::remove_dir_all(&self.profil).is_ok() || !self.profil.exists() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        log::warn!("instagram : profil de connexion non effacé");
    }
}

impl Drop for Fenetre {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.profil);
    }
}

fn dechiffrer(code: &[u8], version: i64) -> Option<String> {
    let mut b = code.strip_prefix(b"v10")?.to_vec();
    let clair = cbc::Decryptor::<aes::Aes128>::new(&CLE.into(), &[b' '; 16].into()).decrypt_padded::<Pkcs7>(&mut b).ok()?;
    // Depuis la version 24, une empreinte du site précède la valeur.
    let clair = if version >= 24 { clair.get(32..)? } else { clair };
    String::from_utf8(clair.to_vec()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Avec le vrai navigateur de la machine, sur un site local : sans navigateur, rien à vérifier.
    #[tokio::test(flavor = "multi_thread")]
    async fn cookies_du_navigateur() {
        let Some(p) = trouver() else { return eprintln!("aucun navigateur : test sauté") };
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", l.local_addr().unwrap());
        tokio::spawn(async move {
            while let Ok((mut s, _)) = l.accept().await {
                let _ = s.read(&mut [0; 4096]).await;
                let r = "HTTP/1.1 200 OK\r\nset-cookie: sessionid=1000%3AAbCdEfGhIjKlMn%3A12; Max-Age=9999; HttpOnly\r\n\
                         set-cookie: csrftoken=jeton; Max-Age=9999\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok";
                let _ = s.write_all(r.as_bytes()).await;
            }
        });
        let profil = std::env::temp_dir().join(format!("lazarus-nav-{}", std::process::id()));
        let mut f = Fenetre::lancer(&p, profil.clone(), &["--headless=new", &url]).unwrap();
        let mut a = None;
        for _ in 0..90 {
            tokio::time::sleep(Duration::from_millis(500)).await;
            a = Acces::new(f.cookies(&["127.0.0.1"]).unwrap_or_default(), f.agent());
            if a.is_some() {
                break;
            }
        }
        let etat = format!("{} fermé : {}, cookies : {:?}", p.display(), f.fermee(), f.cookies(&["127.0.0.1"]).map(|l| l.len()));
        f.finir().await;
        let a = a.unwrap_or_else(|| panic!("cookies non trouvés, {etat}"));
        assert_eq!(a.entete(), "csrftoken=jeton; ds_user_id=1000; sessionid=1000%3AAbCdEfGhIjKlMn%3A12");
        assert!(a.agent.contains("Chrome/"), "{}", a.agent);
        assert!(!profil.exists(), "le profil contient une session : il doit disparaître");
    }
}
