//! Messages vocaux : du son au fichier (Ogg Opus, le format de WhatsApp et de Telegram) et retour. Sans matériel, sans réseau.
//! Tout fichier lu ici vient d'un inconnu : rien de ce qu'il annonce n'est cru sur parole.
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use std::io::Cursor;

pub const TAUX: u32 = 48_000;
pub const MIME: &str = "audio/ogg; codecs=opus";
/// Vingt millisecondes.
const PAQUET: usize = 960;
/// Une voix nette pour 240 Ko par minute.
const DEBIT: i32 = 32_000;
/// Une page par seconde : un lecteur peut y sauter.
const PAGE: u64 = 50;
/// Le plus long paquet Opus : 120 ms.
const PAQUET_MAX: usize = 5760;
/// Au-delà d'une demi-heure, la fin n'est pas lue : tout le son tient en mémoire.
const MAX: usize = 30 * 60 * TAUX as usize;

type Res<T> = Result<T, String>;

fn texte(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Son décodé, une voie.
#[derive(Default)]
pub struct Son {
    pub taux: u32,
    pub suite: Vec<i16>,
}

impl Son {
    pub fn millisecondes(&self) -> u32 {
        (self.suite.len() as u64 * 1000 / u64::from(self.taux.max(1))) as u32
    }

    /// Forme de la voix en `n` valeurs de 0 à 1, la plus forte valant 1. Une voix lointaine reste ainsi lisible.
    pub fn onde(&self, n: usize) -> Vec<f32> {
        let l = self.suite.len();
        let force = |i: usize| {
            let s = &self.suite[i * l / n..((i + 1) * l / n).max(i * l / n + 1).min(l)];
            // Un échantillon sur huit suffit à l'œil.
            let (t, k) = s.iter().step_by(8).fold((0.0, 0u32), |(t, k), x| (t + f32::from(*x).powi(2), k + 1));
            (t / k.max(1) as f32).sqrt()
        };
        if l < n {
            return vec![0.0; n];
        }
        let v: Vec<f32> = (0..n).map(force).collect();
        // Sous ce seuil, c'est du silence : l'agrandir montrerait du bruit.
        let haut = v.iter().copied().fold(200.0, f32::max);
        v.into_iter().map(|x| (x / haut).sqrt()).collect()
    }

    /// WAV 16 bits, pour qui ne lit pas l'Opus.
    pub fn wav(&self) -> Vec<u8> {
        let n = self.suite.len() as u32 * 2;
        let mut o = Vec::with_capacity(44 + n as usize);
        o.extend(b"RIFF");
        o.extend((36 + n).to_le_bytes());
        o.extend(b"WAVEfmt ");
        o.extend(16u32.to_le_bytes());
        o.extend([1, 0, 1, 0]);
        o.extend(self.taux.to_le_bytes());
        o.extend((self.taux * 2).to_le_bytes());
        o.extend([2, 0, 16, 0]);
        o.extend(b"data");
        o.extend(n.to_le_bytes());
        o.extend(self.suite.iter().flat_map(|x| x.to_le_bytes()));
        o
    }
}

/// Code une voix au fil de l'enregistrement.
pub struct Codeur {
    codeur: Encoder,
    sortie: PacketWriter<'static, Vec<u8>>,
    attente: Vec<f32>,
    /// Paquet prêt, gardé jusqu'au suivant : le dernier doit porter la fin.
    pret: Option<Vec<u8>>,
    paquets: u64,
    /// Échantillons reçus.
    recus: u64,
    /// Retard du codeur, que le lecteur retire au début.
    avance: u16,
}

const SERIE: u32 = 1;

impl Codeur {
    pub fn new() -> Res<Self> {
        let mut codeur = Encoder::new(TAUX, Channels::Mono, Application::Voip).map_err(texte)?;
        codeur.set_bitrate(Bitrate::Bits(DEBIT)).map_err(texte)?;
        let avance = codeur.get_lookahead().map_err(texte)?.clamp(0, 5760) as u16;
        let mut sortie = PacketWriter::new(vec![]);
        let mut tete = b"OpusHead\x01\x01".to_vec();
        tete.extend(avance.to_le_bytes());
        tete.extend(TAUX.to_le_bytes());
        tete.extend([0, 0, 0]);
        // Rien qui désigne Lazarus ni l'appareil.
        let mut notes = b"OpusTags\x07\0\0\0libopus".to_vec();
        notes.extend([0; 4]);
        for t in [tete, notes] {
            sortie.write_packet(t, SERIE, PacketWriteEndInfo::EndPage, 0).map_err(texte)?;
        }
        Ok(Self { codeur, sortie, attente: Vec::with_capacity(2 * PAQUET), pret: None, paquets: 0, recus: 0, avance })
    }

    /// 48 kHz, une voie.
    pub fn pousser(&mut self, son: &[f32]) -> Res<()> {
        self.recus += son.len() as u64;
        self.attente.extend_from_slice(son);
        while self.attente.len() >= PAQUET {
            self.coder()?;
        }
        Ok(())
    }

    fn coder(&mut self) -> Res<()> {
        let p = self.codeur.encode_vec_float(&self.attente[..PAQUET], 1500).map_err(texte)?;
        self.attente.drain(..PAQUET);
        if let Some(avant) = self.pret.replace(p) {
            self.paquets += 1;
            let fin = if self.paquets.is_multiple_of(PAGE) { PacketWriteEndInfo::EndPage } else { PacketWriteEndInfo::NormalPacket };
            self.sortie.write_packet(avant, SERIE, fin, self.paquets * PAQUET as u64).map_err(texte)?;
        }
        Ok(())
    }

    pub fn millisecondes(&self) -> u32 {
        (self.recus * 1000 / u64::from(TAUX)) as u32
    }

    /// Le fichier entier.
    pub fn finir(mut self) -> Res<Vec<u8>> {
        // Le retard du codeur, puis de quoi remplir le dernier paquet.
        let total = self.recus + u64::from(self.avance);
        self.attente.extend(vec![0.0; usize::from(self.avance)]);
        let n = self.attente.len().next_multiple_of(PAQUET);
        self.attente.resize(n, 0.0);
        while !self.attente.is_empty() {
            self.coder()?;
        }
        let dernier = self.pret.take().ok_or("enregistrement vide")?;
        self.sortie.write_packet(dernier, SERIE, PacketWriteEndInfo::EndStream, total).map_err(texte)?;
        Ok(self.sortie.into_inner())
    }
}

/// Code d'un coup.
pub fn coder(son: &[f32]) -> Res<Vec<u8>> {
    let mut c = Codeur::new()?;
    c.pousser(son)?;
    c.finir()
}

pub fn est_ogg(o: &[u8]) -> bool {
    o.starts_with(b"OggS")
}

/// Un son sans image, d'après ses premiers octets. Un MP4 n'en est pas : il peut être une vidéo.
pub fn extension(o: &[u8]) -> Option<&'static str> {
    Some(match o {
        _ if est_ogg(o) => "ogg",
        [b'I', b'D', b'3', ..] | [0xff, 0xf2 | 0xf3 | 0xfa | 0xfb, ..] => "mp3",
        [0xff, 0xf1 | 0xf9, ..] => "aac",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => "wav",
        _ if o.starts_with(b"#!AMR") => "amr",
        _ if o.get(4..11) == Some(b"ftypM4A") => "m4a",
        _ => return None,
    })
}

/// Décode un fichier entier. Ce qui suit un passage abîmé est perdu, ce qui précède est gardé.
pub fn lire(o: &[u8]) -> Res<Son> {
    // Une panique d'un décodeur sur un fichier piégé ne coûte que ce message.
    let r = std::panic::catch_unwind(|| if est_ogg(o) { opus(o).unwrap_or_else(|| autre(o)) } else { autre(o) });
    r.unwrap_or_else(|_| Err("son illisible".into())).and_then(|s| if s.suite.is_empty() { Err("son vide".into()) } else { Ok(s) })
}

/// `None` : un Ogg qui ne contient pas d'Opus.
fn opus(o: &[u8]) -> Option<Res<Son>> {
    let mut l = PacketReader::new(Cursor::new(o));
    let tete = l.read_packet().ok()??;
    let t = &tete.data;
    if !t.starts_with(b"OpusHead") || t.len() < 19 {
        return None;
    }
    let (voies, avance, gain) = (t[9], u16::from_le_bytes([t[10], t[11]]), i16::from_le_bytes([t[16], t[17]]));
    // Une ou deux voies : le décodeur les réunit lui-même. Le reste n'existe pas dans un message vocal.
    if t[18] != 0 || !(1..=2).contains(&voies) {
        return Some(Err("son à plusieurs voies".into()));
    }
    let gain = 10f32.powf(f32::from(gain) / 256.0 / 20.0);
    Some((|| {
        let mut d = Decoder::new(TAUX, Channels::Mono).map_err(texte)?;
        let (mut suite, mut fin) = (vec![], None);
        let mut b = [0i16; PAQUET_MAX];
        let mut notes = true;
        while let Ok(Some(p)) = l.read_packet() {
            if p.stream_serial() != tete.stream_serial() {
                continue;
            }
            if std::mem::take(&mut notes) && p.data.starts_with(b"OpusTags") {
                continue;
            }
            // Un paquet abîmé : rien, plutôt que d'arrêter là.
            let n = d.decode(&p.data, &mut b, false).unwrap_or(0);
            suite.extend(b[..n].iter().map(|x| (f32::from(*x) * gain) as i16));
            if p.last_in_stream() {
                fin = Some(p.absgp_page());
            }
            if suite.len() > MAX {
                break;
            }
        }
        // La dernière page dit où s'arrête vraiment le son ; seulement si c'est vraisemblable.
        if let Some(f) = fin.and_then(|f| usize::try_from(f).ok()).filter(|f| *f <= suite.len() && suite.len() - f <= PAQUET_MAX) {
            suite.truncate(f);
        }
        suite.drain(..usize::from(avance).min(suite.len()));
        Ok(Son { taux: TAUX, suite })
    })())
}

fn autre(o: &[u8]) -> Res<Son> {
    use symphonia::core::{audio::SampleBuffer, codecs, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint};
    let flux = MediaSourceStream::new(Box::new(Cursor::new(o.to_vec())), Default::default());
    let lu = symphonia::default::get_probe().format(&Hint::new(), flux, &FormatOptions::default(), &MetadataOptions::default());
    let mut f = lu.map_err(texte)?.format;
    let piste = f.tracks().iter().find(|t| t.codec_params.codec != codecs::CODEC_TYPE_NULL).ok_or("aucun son")?;
    let id = piste.id;
    let mut d = symphonia::default::get_codecs().make(&piste.codec_params, &codecs::DecoderOptions::default()).map_err(texte)?;
    let mut s = Son::default();
    while let Ok(p) = f.next_packet() {
        if p.track_id() != id {
            continue;
        }
        let Ok(a) = d.decode(&p) else { continue };
        let (forme, n) = (*a.spec(), a.capacity() as u64);
        let voies = forme.channels.count().max(1);
        let mut b = SampleBuffer::<i16>::new(n, forme);
        b.copy_interleaved_ref(a);
        s.taux = forme.rate;
        s.suite.extend(b.samples().chunks_exact(voies).map(|v| (v.iter().map(|x| i32::from(*x)).sum::<i32>() / voies as i32) as i16));
        if s.suite.len() > MAX {
            break;
        }
    }
    if s.taux == 0 { Err("son illisible".into()) } else { Ok(s) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Une seconde faible, puis une forte.
    fn note(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / TAUX as f32;
                (t * 300.0 * std::f32::consts::TAU).sin() * if t < 1.0 { 0.05 } else { 0.5 }
            })
            .collect()
    }

    #[test]
    fn aller_et_retour() {
        // Ni multiple d'un paquet, ni d'une page.
        let n = 2 * TAUX as usize + 1234;
        let mut c = Codeur::new().unwrap();
        for m in note(n).chunks(480) {
            c.pousser(m).unwrap();
        }
        assert_eq!(c.millisecondes(), 2025);
        let o = c.finir().unwrap();
        assert!(o.len() < 14_000, "{} octets", o.len());
        assert_eq!(extension(&o), Some("ogg"));
        let s = lire(&o).unwrap();
        assert_eq!((s.taux, s.suite.len(), s.millisecondes()), (TAUX, n, 2025), "durée exacte");
        let v = s.onde(20);
        assert!(v[2] < 0.5 && v[15] > 0.9, "{v:?}");
        // Le son est resté à sa place : même phase, à peu près la même force.
        let (a, b) = (&note(n)[60_000..70_000], &s.suite[60_000..70_000]);
        let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
        for (a, b) in a.iter().zip(b) {
            let b = f32::from(*b) / 32768.0;
            (ab, aa, bb) = (ab + a * b, aa + a * a, bb + b * b);
        }
        assert!(ab / (aa * bb).sqrt() > 0.9, "corrélation {}", ab / (aa * bb).sqrt());
    }

    #[test]
    fn wav_relu() {
        let s = lire(&coder(&note(30_000)).unwrap()).unwrap();
        let w = s.wav();
        assert_eq!((w.len(), extension(&w)), (44 + 60_000, Some("wav")));
        let r = lire(&w).unwrap();
        assert_eq!((r.taux, &r.suite), (TAUX, &s.suite));
    }

    #[test]
    fn instagram_et_sms() {
        for f in [&include_bytes!("../tests/note.m4a")[..], include_bytes!("../tests/note.mp3")] {
            let s = lire(f).unwrap();
            assert!(s.millisecondes().abs_diff(1000) < 120, "{} ms", s.millisecondes());
            assert!(s.suite.iter().any(|x| x.abs() > 3000));
        }
    }

    #[test]
    fn abime_ou_vide() {
        let o = coder(&note(3 * 48_000)).unwrap();
        // Coupé : le début reste, à la page près.
        assert!(lire(&o[..o.len() * 2 / 3]).unwrap().suite.len() > 10_000);
        for f in [&b""[..], b"OggS", b"RIFF\0\0\0\0WAVE", &o[..60], &[0xff; 400], b"#!AMR\n\x3c\x01\x02"] {
            assert!(lire(f).is_err());
        }
        // Octets changés un peu partout : jamais de panique.
        for k in 0..200 {
            let mut x = o.clone();
            let i = (k * 7919) % x.len();
            x[i] ^= 0x55;
            let _ = lire(&x);
        }
        assert_eq!(Son::default().onde(8), [0.0; 8]);
        assert!(Codeur::new().unwrap().finir().is_ok(), "un appui très bref n'est pas une erreur du codeur");
    }
}
