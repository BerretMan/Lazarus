//! From the microphone to the packet, and from the packet to the speaker. 48 kHz, one channel, in frames of ten
//! milliseconds. No hardware: the sound is read and played by `sound`.
use crate::buffer::{Buffer, Taken};
use crate::voice::Voice;
use opus::{Application, Bitrate, Channels, Decoder, Encoder};
use sonora::config::{AdaptiveDigital, EchoCanceller, GainController2, HighPassFilter, NoiseSuppression};
use sonora::{AudioProcessing, Config, StreamConfig};
use std::collections::VecDeque;

pub const SAMPLE_RATE: u32 = 48_000;
pub const FRAME: usize = 480;
/// Twenty milliseconds per packet.
const PACKET: usize = 2 * FRAME;
const BITRATE: i32 = 32_000;

fn processing(echo: bool) -> AudioProcessing {
    let config = Config {
        high_pass_filter: Some(HighPassFilter::default()),
        echo_canceller: echo.then(EchoCanceller::default),
        noise_suppression: Some(NoiseSuppression::default()),
        gain_controller2: Some(GainController2 { adaptive_digital: Some(AdaptiveDigital::default()), ..Default::default() }),
        ..Default::default()
    };
    let f = StreamConfig::new(SAMPLE_RATE, 1);
    AudioProcessing::builder().config(config).capture_config(f).render_config(f).build()
}

/// Voice from the microphone without background noise, at a comfortable level. For a recording, where nothing else is
/// playing.
pub struct Own(AudioProcessing);

impl Own {
    pub fn new() -> Self {
        Self(processing(false))
    }

    pub fn pass_on(&mut self, sound: &[f32; FRAME]) -> [f32; FRAME] {
        let mut net = [0.0; FRAME];
        if self.0.process_capture_f32(&[sound], &mut [&mut net]).is_err() {
            net = *sound;
        }
        net
    }
}

pub struct Motor {
    apm: AudioProcessing,
    voice: Voice,
    coder: Encoder,
    decoder: Decoder,
    n: u32,
    wait: Vec<f32>,
    ready: VecDeque<f32>,
}

impl Motor {
    pub fn new() -> Result<Self, opus::Error> {
        let mut coder = Encoder::new(SAMPLE_RATE, Channels::Mono, Application::Voip)?;
        coder.set_bitrate(Bitrate::Bits(BITRATE))?;
        // Constant bitrate: the size of the packets, visible despite encryption, says nothing about what is being said.
        coder.set_vbr(false)?;
        coder.set_inband_fec(true)?;
        coder.set_packet_loss_perc(10)?;
        let decoder = Decoder::new(SAMPLE_RATE, Channels::Mono)?;
        Ok(Self {
            apm: processing(true),
            voice: Voice::default(),
            coder,
            decoder,
            n: 0,
            wait: Vec::with_capacity(PACKET),
            ready: VecDeque::new(),
        })
    }

    /// One frame from the microphone; gives a packet every other time. Microphone off: silence leaves at the same pace.
    pub fn capture(&mut self, sound: &[f32; FRAME], silent: bool, distort: bool) -> Option<Vec<u8>> {
        let mut net = [0.0; FRAME];
        if self.apm.process_capture_f32(&[sound], &mut [&mut net]).is_err() {
            net = *sound;
        }
        if distort {
            self.voice.process(&mut net);
        }
        if silent {
            net.fill(0.0);
        }
        self.wait.extend(net);
        if self.wait.len() < PACKET {
            return None;
        }
        let mut b = [0; 1000];
        let r = self.coder.encode_float(&self.wait, &mut b);
        self.wait.clear();
        let mut p = self.n.to_be_bytes().to_vec();
        self.n = self.n.wrapping_add(1);
        p.extend_from_slice(&b[..r.ok()?]);
        Some(p)
    }

    /// One frame to play. It is also the reference of the echo canceller.
    pub fn give_back(&mut self, t: &mut Buffer) -> [f32; FRAME] {
        while self.ready.len() < FRAME {
            let mut s = [0.0; PACKET];
            let r = match t.take() {
                Taken::Packet(p) => match self.decoder.decode_float(&p, &mut s, false) {
                    Ok(PACKET) => Ok(PACKET),
                    _ => self.decoder.decode_float(&[], &mut s, false),
                },
                Taken::LostOne(next_up) => self.decoder.decode_float(next_up.as_deref().unwrap_or_default(), &mut s, next_up.is_some()),
                Taken::Nothing => Ok(0),
            };
            if r.is_err() {
                s.fill(0.0);
            }
            self.ready.extend(s);
        }
        let mut sound = [0.0; FRAME];
        sound.iter_mut().zip(self.ready.drain(..FRAME)).for_each(|(a, b)| *a = b.clamp(-1.0, 1.0));
        let mut exit = [0.0; FRAME];
        let _ = self.apm.process_render_f32(&[&sound], &mut [&mut exit]);
        sound
    }
}

/// Splits a received packet: its rank and the voice.
pub fn open(p: &[u8]) -> Option<(u32, Vec<u8>)> {
    let (n, v) = p.split_first_chunk::<4>()?;
    (1..=1000).contains(&v.len()).then(|| (u32::from_be_bytes(*n), v.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn force(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
    }

    /// Sound close to a voice: a fundamental that varies, modulated like syllables.
    fn speech(i: usize) -> f32 {
        let t = i as f32 / SAMPLE_RATE as f32;
        let f = 140.0 + 20.0 * (t * 3.0).sin();
        let syllable = (t * 4.0 * std::f32::consts::TAU).sin().max(0.0);
        (1..8).map(|h| (t * f * h as f32 * std::f32::consts::TAU).sin() / h as f32).sum::<f32>() * 0.15 * syllable
    }

    fn frame(k: usize) -> [f32; FRAME] {
        std::array::from_fn(|i| speech(k * FRAME + i))
    }

    fn pass_on(lose: impl Fn(u32) -> bool, silent: bool, distort: bool) -> (Vec<f32>, HashSetTailles) {
        let (mut a, mut b) = (Motor::new().unwrap(), Motor::new().unwrap());
        let (mut t, mut s, mut sizes_of) = (Buffer::default(), vec![], HashSetTailles::new());
        for k in 0..300 {
            if let Some(p) = a.capture(&frame(k), silent, distort) {
                sizes_of.insert(p.len());
                let (n, v) = open(&p).unwrap();
                if !lose(n) {
                    t.add(n, v);
                }
            }
            s.extend(b.give_back(&mut t));
        }
        (s, sizes_of)
    }
    type HashSetTailles = std::collections::HashSet<usize>;

    #[test]
    fn voice_gets_through_despite_losses() {
        for (loss, distort) in [(0, false), (10, false), (0, true)] {
            let (s, sizes_of) = pass_on(|n| loss > 0 && n % loss == 7, false, distort);
            assert!(force(&s[48_000..]) > 0.02, "loss {loss}, distorted {distort}: {}", force(&s[48_000..]));
            assert_eq!(sizes_of.len(), 1, "the size of the packets would betray the voice");
        }
    }

    #[test]
    fn silent_and_absurd_packets() {
        let (s, sizes_of) = pass_on(|_| false, true, false);
        assert!(force(&s) < 1e-3);
        assert_eq!(sizes_of.len(), 1);
        let (mut m, mut t) = (Motor::new().unwrap(), Buffer::default());
        (0..20u32).for_each(|n| t.add(n, (0..n as u8 * 9 + 1).map(|x| x.wrapping_mul(37) ^ n as u8).collect()));
        (0..60).for_each(|_| assert!(m.give_back(&mut t).iter().all(|x| x.is_finite())));
        assert!(open(&[0; 4]).is_none() && open(&[0; 2000]).is_none() && open(&[]).is_none());
    }

    /// The speaker comes back into the microphone: almost none of it leaves again.
    #[test]
    fn echo_removed() {
        let (mut a, mut b) = (Motor::new().unwrap(), Motor::new().unwrap());
        let mut t = Buffer::default();
        let mut back_button = Buffer::default();
        let mut air: VecDeque<f32> = vec![0.0; FRAME * 4].into();
        let mut c = Motor::new().unwrap();
        let (mut echo, mut raw_data) = (vec![], vec![]);
        for k in 0..800 {
            if let Some((n, v)) = a.capture(&frame(k), false, false).and_then(|p| open(&p)) {
                t.add(n, v);
            }
            air.extend(b.give_back(&mut t).map(|x| x * 0.5));
            let mic: [f32; FRAME] = std::array::from_fn(|_| air.pop_front().unwrap());
            raw_data.extend(mic);
            if let Some((n, v)) = b.capture(&mic, false, false).and_then(|p| open(&p)) {
                back_button.add(n, v);
            }
            echo.extend(c.give_back(&mut back_button));
        }
        let (e, m) = (force(&echo[echo.len() / 2..]), force(&raw_data[raw_data.len() / 2..]));
        assert!(e < m * 0.1, "echo {e}, mic {m}");
    }
}
