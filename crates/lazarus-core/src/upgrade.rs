//! Updates published on GitHub at each push to `main` (see `.github/workflows/ci.yml`).
//!
//! The SHA-256 checksum detects a damaged file, not a hacked GitHub account: it comes from the same place as the
//! archive.
use crate::net::client_builder;
use std::time::Duration;

pub const REPOSITORY: &str = "https://github.com/BerretMan/Lazarus";
const LAST_ONE: &str = "https://api.github.com/repos/BerretMan/Lazarus/releases/latest";
/// Fixed names, shared with the release.
const LINUX: &str = "lazarus-linux-x86_64.tar.gz";
const APK: &str = "lazarus.apk";
const SUMS: &str = "SHA256SUMS";

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// True for a program built by the release. A version compiled by hand doesn't update itself: it may be newer than what
/// is online, despite its number.
pub fn published() -> bool {
    option_env!("LAZARUS_PUBLIEE").is_some_and(|v| !v.is_empty())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    pub name: String,
    /// Archive or APK.
    pub packet: String,
    pub sums: String,
}

fn number(v: &str) -> Option<[u32; 3]> {
    let l = v.trim_start_matches('v').split('.').map(|x| x.parse().ok()).collect::<Option<Vec<u32>>>()?;
    l.try_into().ok()
}

/// The version described by GitHub, if it is newer and complete for this device.
fn pick(json: &[u8], current: &str, packet: &str) -> Result<Option<Version>, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|_| "GitHub's answer can't be read.")?;
    let name = v["tag_name"].as_str().unwrap_or_default().trim_start_matches('v');
    let (Some(n), Some(a)) = (number(name), number(current)) else { return Err("The version number can't be read.".into()) };
    if n <= a {
        return Ok(None);
    }
    let address = |x: &str| {
        let f = v["assets"].as_array()?.iter().find(|f| f["name"] == x)?;
        f["browser_download_url"].as_str().map(str::to_string)
    };
    match (address(packet), address(SUMS)) {
        (Some(packet), Some(sums)) => Ok(Some(Version { name: name.into(), packet, sums })),
        _ => Err(format!("Version {name} is incomplete on GitHub.")),
    }
}

async fn ask_for(url: &str) -> Result<reqwest::Response, String> {
    let c = client_builder()
        .user_agent("Lazarus")
        .https_only(!cfg!(test))
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|_| "HTTP client unavailable.")?;
    let r = c.get(url).send().await.map_err(|_| "GitHub can't be reached. Check the connection.")?;
    match r.status().as_u16() {
        200 => Ok(r),
        403 | 429 => Err("GitHub is limiting requests. Try again in an hour.".into()),
        404 => Err("No version has been published yet.".into()),
        s => Err(format!("GitHub answered {s}.")),
    }
}

async fn read(url: &str) -> Result<Vec<u8>, String> {
    let mut r = ask_for(url).await?;
    let mut o = vec![];
    while let Some(b) = r.chunk().await.map_err(|_| "GitHub's answer was cut short.")? {
        o.extend_from_slice(&b);
        if o.len() > 1024 * 1024 {
            return Err("GitHub's answer is too long.".into());
        }
    }
    Ok(o)
}

/// `None`: already up to date.
pub async fn search() -> Result<Option<Version>, String> {
    pick(&read(LAST_ONE).await?, VERSION, if cfg!(target_os = "android") { APK } else { LINUX })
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

    /// Far more than needed: only avoids filling the disk.
    const MAX: u64 = 400 * 1024 * 1024;

    /// File erased whatever happens.
    struct Temporary(PathBuf);
    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn program() -> Result<PathBuf, String> {
        let p = std::env::current_exe().map_err(|_| "Program not found.")?;
        // Linux adds this when the file was replaced while running.
        Ok(p.to_str().and_then(|s| s.strip_suffix(" (deleted)")).map(PathBuf::from).unwrap_or(p))
    }

    /// Replaces the running program with version `v` and returns its path. It will be used at the next start.
    pub async fn installer(v: &Version, progress: impl Fn(u64, Option<u64>)) -> Result<PathBuf, String> {
        let target_one = program()?;
        replace_with(v, &target_one, progress).await?;
        Ok(target_one)
    }

    pub(super) async fn replace_with(v: &Version, target_one: &Path, progress: impl Fn(u64, Option<u64>)) -> Result<(), String> {
        let refusal = |e: std::io::Error| format!("Can't write next to the program ({}).", e.kind());
        let sums = read(&v.sums).await?;
        let sums = String::from_utf8_lossy(&sums);
        let expected_one = sums.lines().filter_map(|l| l.split_once("  ")).find(|l| l.1 == LINUX).ok_or("The checksum is missing.")?.0;
        let neighbour = |x: &str| Temporary(target_one.with_file_name(format!(".lazarus-{}.{x}", std::process::id())));
        // Same folder as the program: the final replacement is then instant, without an intermediate state.
        let (archive, brand_new) = (neighbour("archive"), neighbour("neuf"));
        let mut f = std::fs::File::create(&archive.0).map_err(refusal)?;
        let mut r = ask_for(&v.packet).await?;
        let (total, mut received, mut sum) = (r.content_length(), 0u64, Sha256::new());
        while let Some(b) = r.chunk().await.map_err(|_| "The download was interrupted.")? {
            received += b.len() as u64;
            if received > MAX {
                return Err("The archive is too big.".into());
            }
            sum.update(&b);
            f.write_all(&b).map_err(refusal)?;
            progress(received, total);
        }
        drop(f);
        let obtained: String = sum.finalize().iter().map(|b| format!("{b:02x}")).collect();
        if obtained != expected_one {
            return Err("The file received is damaged. Try again.".into());
        }
        let (a, n, c) = (archive.0.clone(), brand_new.0.clone(), target_one.to_path_buf());
        let extract = move || -> Result<(), String> {
            extract(&a, &n)?;
            std::fs::rename(&n, &c).map_err(refusal)
        };
        tokio::task::spawn_blocking(extract).await.map_err(|_| "The installation was interrupted.")?
    }

    fn extract(archive: &Path, brand_new: &Path) -> Result<(), String> {
        let unreadable = |_| "The archive can't be read.".to_string();
        let f = std::fs::File::open(archive).map_err(unreadable)?;
        let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(f));
        for e in tar.entries().map_err(unreadable)? {
            let e = e.map_err(unreadable)?;
            let wanted_one = e.header().entry_type().is_file() && e.path().is_ok_and(|p| p.file_name().is_some_and(|n| n == "lazarus"));
            if !wanted_one {
                continue;
            }
            let mut e = e.take(MAX);
            let mut beginning = [0; 4];
            e.read_exact(&mut beginning).map_err(unreadable)?;
            if beginning != *b"\x7fELF" {
                break;
            }
            let _ = std::fs::remove_file(brand_new);
            let mut o = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o755).open(brand_new).map_err(unreadable)?;
            o.write_all(&beginning).and_then(|()| std::io::copy(&mut e, &mut o)).and_then(|_| o.sync_all()).map_err(unreadable)?;
            return Ok(());
        }
        Err("The archive doesn't contain Lazarus.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_version_only() {
        let j = |tag: &str, names: &[&str]| {
            let l: Vec<_> =
                names.iter().map(|n| serde_json::json!({"name": n, "browser_download_url": format!("https://x/{n}")})).collect();
            serde_json::json!({"tag_name": tag, "assets": l}).to_string().into_bytes()
        };
        let everything = [LINUX, APK, SUMS];
        let v = pick(&j("v0.1.10", &everything), "0.1.9", APK).unwrap().unwrap();
        assert_eq!((v.name.as_str(), v.packet.as_str(), v.sums.as_str()), ("0.1.10", "https://x/lazarus.apk", "https://x/SHA256SUMS"));
        for old_one in ["v0.1.9", "v0.1.8", "v0.0.99"] {
            assert_eq!(pick(&j(old_one, &everything), "0.1.9", LINUX), Ok(None), "{old_one}");
        }
        assert!(pick(&j("v0.2.0", &[APK, SUMS]), "0.1.9", LINUX).is_err(), "no archive");
        assert!(pick(&j("v0.2.0", &[LINUX]), "0.1.9", LINUX).is_err(), "no checksums");
        for x in ["v1.0", "v1.0.0-beta.1", "truc", ""] {
            assert!(pick(&j(x, &everything), "0.1.9", LINUX).is_err(), "{x}");
        }
        assert!(pick(b"<html>", "0.1.9", LINUX).is_err());
    }

    fn archive(name: &str, content: &[u8]) -> Vec<u8> {
        let mut t = tar::Builder::new(flate2::write::GzEncoder::new(vec![], flate2::Compression::fast()));
        for (n, c) in [("lazarus-linux-x86_64/install.sh", &b"#!/bin/sh"[..]), (name, content)] {
            let mut h = tar::Header::new_gnu();
            h.set_size(c.len() as u64);
            h.set_mode(0o644);
            h.set_cksum();
            t.append_data(&mut h, n, c).unwrap();
        }
        t.into_inner().unwrap().finish().unwrap()
    }

    /// The program is only replaced by a whole archive, that matches and really contains a program.
    #[tokio::test]
    async fn replacing_the_program() {
        use sha2::{Digest, Sha256};
        use std::os::unix::fs::PermissionsExt;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let good_one = archive("lazarus-linux-x86_64/lazarus", b"\x7fELF new");
        let script = archive("lazarus-linux-x86_64/lazarus", b"#!/bin/sh");
        let without = archive("autre", b"\x7fELF");
        let sum = |o: &[u8]| Sha256::digest(o).iter().map(|b| format!("{b:02x}")).collect::<String>() + "  " + LINUX + "\n";
        let case_ = [
            (good_one.clone(), sum(&good_one), Some(())),
            (good_one[..good_one.len() - 9].to_vec(), sum(&good_one), None),
            (good_one.clone(), "00  autre.tar.gz\n".into(), None),
            (script.clone(), sum(&script), None),
            (without.clone(), sum(&without), None),
            (b"abc".to_vec(), sum(b"abc"), None),
        ];
        let d = std::env::temp_dir().join(format!("lazarus-maj-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let target_one = d.join("lazarus");
        for (n, (packet, sums, expected)) in case_.into_iter().enumerate() {
            std::fs::write(&target_one, "old").unwrap();
            let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", l.local_addr().unwrap());
            tokio::spawn(async move {
                while let Ok((mut s, _)) = l.accept().await {
                    let mut b = [0; 2048];
                    let k = s.read(&mut b).await.unwrap();
                    let o = if b[..k].starts_with(b"GET /p") { packet.clone() } else { sums.clone().into_bytes() };
                    let _ =
                        s.write_all(format!("HTTP/1.1 200 X\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", o.len()).as_bytes()).await;
                    let _ = s.write_all(&o).await;
                }
            });
            let v = Version { name: "9.9.9".into(), packet: format!("{url}/p"), sums: format!("{url}/s") };
            let r = pc::replace_with(&v, &target_one, |_, _| {}).await;
            assert_eq!(r.as_ref().ok(), expected.as_ref(), "case {n}: {r:?}");
            let wanted_one: &[u8] = if expected.is_some() { b"\x7fELF new" } else { b"old" };
            assert_eq!(std::fs::read(&target_one).unwrap(), wanted_one, "case {n}");
            if expected.is_some() {
                assert_eq!(std::fs::metadata(&target_one).unwrap().permissions().mode() & 0o111, 0o111);
            }
            assert_eq!(std::fs::read_dir(&d).unwrap().count(), 1, "case {n}: leftover file");
        }
        std::fs::remove_dir_all(&d).unwrap();
    }
}
