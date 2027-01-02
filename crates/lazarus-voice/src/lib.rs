//! Voice messages: from sound to file (Ogg Opus, the format of WhatsApp and Telegram) and back. No hardware, no
//! network. Any file read here comes from a stranger: nothing it announces is taken at its word.
use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use std::io::Cursor;

pub const SAMPLE_RATE: u32 = 48_000;
pub const MIME: &str = "audio/ogg; codecs=opus";
/// Twenty milliseconds.
const PACKET: usize = 960;
/// A clear voice for 240 KB per minute.
const BITRATE: i32 = 32_000;
/// One page per second: a player can jump there.
const PAGE: u64 = 50;
/// The longest Opus packet: 120 ms.
const MAX_PACKET: usize = 5760;
/// Beyond half an hour, the end isn't read: all the sound is held in memory.
const MAX: usize = 30 * 60 * SAMPLE_RATE as usize;

type Res<T> = Result<T, String>;

fn text(e: impl std::fmt::Display) -> String {
    e.to_string()
}

/// Decoded sound, one channel.
#[derive(Default)]
pub struct Sound {
    pub sample_rate: u32,
    pub rest_part: Vec<i16>,
}

impl Sound {
    pub fn milliseconds(&self) -> u32 {
        (self.rest_part.len() as u64 * 1000 / u64::from(self.sample_rate.max(1))) as u32
    }

    /// Shape of the voice in `n` values from 0 to 1, the loudest being 1. A distant voice stays readable this way.
    pub fn wave(&self, n: usize) -> Vec<f32> {
        let l = self.rest_part.len();
        let force = |i: usize| {
            let s = &self.rest_part[i * l / n..((i + 1) * l / n).max(i * l / n + 1).min(l)];
            // One sample in eight is enough for the eye.
            let (t, k) = s.iter().step_by(8).fold((0.0, 0u32), |(t, k), x| (t + f32::from(*x).powi(2), k + 1));
            (t / k.max(1) as f32).sqrt()
        };
        if l < n {
            return vec![0.0; n];
        }
        let v: Vec<f32> = (0..n).map(force).collect();
        // Below this threshold, it is silence: enlarging it would show noise.
        let top = v.iter().copied().fold(200.0, f32::max);
        v.into_iter().map(|x| (x / top).sqrt()).collect()
    }

    /// 16-bit WAV, for those who don't read Opus.
    pub fn wav(&self) -> Vec<u8> {
        let n = self.rest_part.len() as u32 * 2;
        let mut o = Vec::with_capacity(44 + n as usize);
        o.extend(b"RIFF");
        o.extend((36 + n).to_le_bytes());
        o.extend(b"WAVEfmt ");
        o.extend(16u32.to_le_bytes());
        o.extend([1, 0, 1, 0]);
        o.extend(self.sample_rate.to_le_bytes());
        o.extend((self.sample_rate * 2).to_le_bytes());
        o.extend([2, 0, 16, 0]);
        o.extend(b"data");
        o.extend(n.to_le_bytes());
        o.extend(self.rest_part.iter().flat_map(|x| x.to_le_bytes()));
        o
    }
}

/// Encodes a voice as it is recorded.
pub struct Coder {
    coder: Encoder,
    exit: PacketWriter<'static, Vec<u8>>,
    wait: Vec<f32>,
    /// Packet that is ready, kept until the next one: the last one must carry the end.
    ready: Option<Vec<u8>>,
    packets: u64,
    /// Samples received.
    received: u64,
    /// Delay of the encoder, which the player removes at the start.
    lead: u16,
}

const SERIES: u32 = 1;

impl Coder {
    pub fn new() -> Res<Self> {
        let mut coder = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip).map_err(text)?;
        coder.set_bitrate(Bitrate::Bits(BITRATE)).map_err(text)?;
        let lead = coder.get_lookahead().map_err(text)?.clamp(0, 5760) as u16;
        let mut exit = PacketWriter::new(vec![]);
        let mut head_part = b"OpusHead\x01\x01".to_vec();
        head_part.extend(lead.to_le_bytes());
        head_part.extend(SAMPLE_RATE.to_le_bytes());
        head_part.extend([0, 0, 0]);
        // Nothing that points to Lazarus or to the device.
        let mut notes = b"OpusTags\x07\0\0\0libopus".to_vec();
        notes.extend([0; 4]);
        for t in [head_part, notes] {
            exit.write_packet(t, SERIES, PacketWriteEndInfo::EndPage, 0).map_err(text)?;
        }
        Ok(Self { coder, exit, wait: Vec::with_capacity(2 * PACKET), ready: None, packets: 0, received: 0, lead })
    }

    /// 48 kHz, one channel.
    pub fn push_out(&mut self, sound: &[f32]) -> Res<()> {
        self.received += sound.len() as u64;
        self.wait.extend_from_slice(sound);
        while self.wait.len() >= PACKET {
            self.encode()?;
        }
        Ok(())
    }

    fn encode(&mut self) -> Res<()> {
        let p = self.coder.encode_vec_float(&self.wait[..PACKET], 1500).map_err(text)?;
        self.wait.drain(..PACKET);
        if let Some(before) = self.ready.replace(p) {
            self.packets += 1;
            let end = if self.packets.is_multiple_of(PAGE) { PacketWriteEndInfo::EndPage } else { PacketWriteEndInfo::NormalPacket };
            self.exit.write_packet(before, SERIES, end, self.packets * PACKET as u64).map_err(text)?;
        }
        Ok(())
    }

    pub fn milliseconds(&self) -> u32 {
        (self.received * 1000 / u64::from(SAMPLE_RATE)) as u32
    }

    /// The whole file.
    pub fn finish(mut self) -> Res<Vec<u8>> {
        // The delay of the encoder, then what it takes to fill the last packet.
        let total = self.received + u64::from(self.lead);
        self.wait.extend(vec![0.0; usize::from(self.lead)]);
        let n = self.wait.len().next_multiple_of(PACKET);
        self.wait.resize(n, 0.0);
        while !self.wait.is_empty() {
            self.encode()?;
        }
        let last = self.ready.take().ok_or("empty recording")?;
        self.exit.write_packet(last, SERIES, PacketWriteEndInfo::EndStream, total).map_err(text)?;
        Ok(self.exit.into_inner())
    }
}

/// Encodes in one go.
pub fn encode(sound: &[f32]) -> Res<Vec<u8>> {
    let mut c = Coder::new()?;
    c.push_out(sound)?;
    c.finish()
}

pub fn is_ogg(o: &[u8]) -> bool {
    o.starts_with(b"OggS")
}

/// A sound without an image, from its first bytes. An MP4 isn't one: it may be a video.
pub fn extension(o: &[u8]) -> Option<&'static str> {
    Some(match o {
        _ if is_ogg(o) => "ogg",
        [b'I', b'D', b'3', ..] | [0xff, 0xf2 | 0xf3 | 0xfa | 0xfb, ..] => "mp3",
        [0xff, 0xf1 | 0xf9, ..] => "aac",
        [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'A', b'V', b'E', ..] => "wav",
        _ if o.starts_with(b"#!AMR") => "amr",
        _ if o.get(4..11) == Some(b"ftypM4A") => "m4a",
        _ => return None,
    })
}

/// Decodes a whole file. What follows a damaged passage is lost, what comes before is kept.
pub fn read(o: &[u8]) -> Res<Sound> {
    // A decoder panicking on a booby-trapped file only costs this message.
    let r = std::panic::catch_unwind(|| if is_ogg(o) { opus(o).unwrap_or_else(|| other(o)) } else { other(o) });
    r.unwrap_or_else(|_| Err("unreadable sound".into()))
        .and_then(|s| if s.rest_part.is_empty() { Err("empty sound".into()) } else { Ok(s) })
}

/// `None`: an Ogg that doesn't contain Opus.
fn opus(o: &[u8]) -> Option<Res<Sound>> {
    let mut l = PacketReader::new(Cursor::new(o));
    let head_part = l.read_packet().ok()??;
    let t = &head_part.data;
    if !t.starts_with(b"OpusHead") || t.len() < 19 {
        return None;
    }
    let (lanes, lead, gain) = (t[9], u16::from_le_bytes([t[10], t[11]]), i16::from_le_bytes([t[16], t[17]]));
    // One or two channels: the decoder brings them together itself. Anything else doesn't exist in a voice message.
    if t[18] != 0 || !(1..=2).contains(&lanes) {
        return Some(Err("sound with several channels".into()));
    }
    let gain = 10f32.powf(f32::from(gain) / 256.0 / 20.0);
    Some((|| {
        let mut d = Decoder::new(SAMPLE_RATE, Channels::Mono).map_err(text)?;
        let (mut rest_part, mut end) = (vec![], None);
        let mut b = [0i16; MAX_PACKET];
        let mut notes = true;
        while let Ok(Some(p)) = l.read_packet() {
            if p.stream_serial() != head_part.stream_serial() {
                continue;
            }
            if std::mem::take(&mut notes) && p.data.starts_with(b"OpusTags") {
                continue;
            }
            // A damaged packet: nothing, rather than stopping there.
            let n = d.decode(&p.data, &mut b, false).unwrap_or(0);
            rest_part.extend(b[..n].iter().map(|x| (f32::from(*x) * gain) as i16));
            if p.last_in_stream() {
                end = Some(p.absgp_page());
            }
            if rest_part.len() > MAX {
                break;
            }
        }
        // The last page says where the sound really stops; only if it is plausible.
        if let Some(f) = end.and_then(|f| usize::try_from(f).ok()).filter(|f| *f <= rest_part.len() && rest_part.len() - f <= MAX_PACKET) {
            rest_part.truncate(f);
        }
        rest_part.drain(..usize::from(lead).min(rest_part.len()));
        Ok(Sound { sample_rate: SAMPLE_RATE, rest_part })
    })())
}

fn other(o: &[u8]) -> Res<Sound> {
    use symphonia::core::{audio::SampleBuffer, codecs, formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint};
    let stream = MediaSourceStream::new(Box::new(Cursor::new(o.to_vec())), Default::default());
    let read_it = symphonia::default::get_probe().format(&Hint::new(), stream, &FormatOptions::default(), &MetadataOptions::default());
    let mut f = read_it.map_err(text)?.format;
    let track = f.tracks().iter().find(|t| t.codec_params.codec != codecs::CODEC_TYPE_NULL).ok_or("no sound")?;
    let id = track.id;
    let mut d = symphonia::default::get_codecs().make(&track.codec_params, &codecs::DecoderOptions::default()).map_err(text)?;
    let mut s = Sound::default();
    while let Ok(p) = f.next_packet() {
        if p.track_id() != id {
            continue;
        }
        let Ok(a) = d.decode(&p) else { continue };
        let (shape, n) = (*a.spec(), a.capacity() as u64);
        let lanes = shape.channels.count().max(1);
        let mut b = SampleBuffer::<i16>::new(n, shape);
        b.copy_interleaved_ref(a);
        s.sample_rate = shape.rate;
        s.rest_part.extend(b.samples().chunks_exact(lanes).map(|v| (v.iter().map(|x| i32::from(*x)).sum::<i32>() / lanes as i32) as i16));
        if s.rest_part.len() > MAX {
            break;
        }
    }
    if s.sample_rate == 0 { Err("unreadable sound".into()) } else { Ok(s) }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quiet second, then a loud one.
    fn note(n: usize) -> Vec<f32> {
        (0..n)
            .map(|i| {
                let t = i as f32 / SAMPLE_RATE as f32;
                (t * 300.0 * std::f32::consts::TAU).sin() * if t < 1.0 { 0.05 } else { 0.5 }
            })
            .collect()
    }

    #[test]
    fn there_and_back() {
        // Neither a multiple of a packet nor of a page.
        let n = 2 * SAMPLE_RATE as usize + 1234;
        let mut c = Coder::new().unwrap();
        for m in note(n).chunks(480) {
            c.push_out(m).unwrap();
        }
        assert_eq!(c.milliseconds(), 2025);
        let o = c.finish().unwrap();
        assert!(o.len() < 14_000, "{} bytes", o.len());
        assert_eq!(extension(&o), Some("ogg"));
        let s = read(&o).unwrap();
        assert_eq!((s.sample_rate, s.rest_part.len(), s.milliseconds()), (SAMPLE_RATE, n, 2025), "exact duration");
        let v = s.wave(20);
        assert!(v[2] < 0.5 && v[15] > 0.9, "{v:?}");
        // The sound stayed in its place: same phase, about the same strength.
        let (a, b) = (&note(n)[60_000..70_000], &s.rest_part[60_000..70_000]);
        let (mut ab, mut aa, mut bb) = (0.0, 0.0, 0.0);
        for (a, b) in a.iter().zip(b) {
            let b = f32::from(*b) / 32768.0;
            (ab, aa, bb) = (ab + a * b, aa + a * a, bb + b * b);
        }
        assert!(ab / (aa * bb).sqrt() > 0.9, "correlation {}", ab / (aa * bb).sqrt());
    }

    #[test]
    fn wav_read_back() {
        let s = read(&encode(&note(30_000)).unwrap()).unwrap();
        let w = s.wav();
        assert_eq!((w.len(), extension(&w)), (44 + 60_000, Some("wav")));
        let r = read(&w).unwrap();
        assert_eq!((r.sample_rate, &r.rest_part), (SAMPLE_RATE, &s.rest_part));
    }

    #[test]
    fn instagram_and_sms() {
        for f in [&include_bytes!("../tests/note.m4a")[..], include_bytes!("../tests/note.mp3")] {
            let s = read(f).unwrap();
            assert!(s.milliseconds().abs_diff(1000) < 120, "{} ms", s.milliseconds());
            assert!(s.rest_part.iter().any(|x| x.abs() > 3000));
        }
    }

    #[test]
    fn damaged_or_empty() {
        let o = encode(&note(3 * 48_000)).unwrap();
        // Cut off: the beginning stays, to the nearest page.
        assert!(read(&o[..o.len() * 2 / 3]).unwrap().rest_part.len() > 10_000);
        for f in [&b""[..], b"OggS", b"RIFF\0\0\0\0WAVE", &o[..60], &[0xff; 400], b"#!AMR\n\x3c\x01\x02"] {
            assert!(read(f).is_err());
        }
        // Bytes changed here and there: never a panic.
        for k in 0..200 {
            let mut x = o.clone();
            let i = (k * 7919) % x.len();
            x[i] ^= 0x55;
            let _ = read(&x);
        }
        assert_eq!(Sound::default().wave(8), [0.0; 8]);
        assert!(Coder::new().unwrap().finish().is_ok(), "a very short press isn't an encoder error");
    }
}
