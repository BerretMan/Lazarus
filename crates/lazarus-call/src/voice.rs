//! Distorted voice: a vocoder. All that is kept of the voice is its energy in frequency bands, over time, and it is
//! used to shape an artificial sound of fixed pitch. The melody of the voice, its pitch and the detail of its timbre
//! are never sent: unlike a voice that was merely made deeper, there is no going back by playing it higher. The pace,
//! the words and the accent do remain.
use std::f32::consts::{PI, TAU};

const SAMPLE_RATE: f32 = 48_000.0;
const STRIPS: usize = 26;
const LOW: f32 = 110.0;
const HIGH: f32 = 7_600.0;
/// Resonances moved down: the apparent size of the person changes.
const DRAG: f32 = 0.87;
/// Pitch of the artificial voice, in hertz.
const HEIGHT: f32 = 92.0;
/// Envelope tracking: slow enough not to let the vibrations of the real voice through.
const TRACKING: f32 = 28.0;

#[derive(Clone, Copy, Default)]
struct Filter {
    b0: f32,
    b2: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Filter {
    /// Band-pass, gain 1 at the centre.
    fn strip(f: f32, q: f32) -> Self {
        let w = TAU * f / SAMPLE_RATE;
        let alpha = w.sin() / (2.0 * q);
        let a0 = 1.0 + alpha;
        Self { b0: alpha / a0, b2: -alpha / a0, a1: -2.0 * w.cos() / a0, a2: (1.0 - alpha) / a0, z1: 0.0, z2: 0.0 }
    }

    fn pass_on(&mut self, x: f32) -> f32 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.z2 - self.a1 * y;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

struct Strip {
    analysis: [Filter; 2],
    synthesis: [Filter; 2],
    envelope: [f32; 2],
    /// Power of the artificial sound in this band, to even it out.
    power: f32,
    centre: f32,
}

pub struct Voice {
    strips: Vec<Strip>,
    tracking: f32,
    phase: f32,
    seed: u32,
    /// Share of breath: consonants, whispering.
    breath: f32,
}

impl Default for Voice {
    fn default() -> Self {
        let mel = |f: f32| 2595.0 * (1.0 + f / 700.0).log10();
        let hertz = |m: f32| 700.0 * (10f32.powf(m / 2595.0) - 1.0);
        let step = (mel(HIGH) - mel(LOW)) / (STRIPS - 1) as f32;
        let strips = (0..STRIPS)
            .map(|i| {
                let m = mel(LOW) + step * i as f32;
                let (f, wide) = (hertz(m), hertz(m + step / 2.0) - hertz(m - step / 2.0));
                // Two filters in a row narrow the band: we start wider.
                let q = (f / wide * 0.64).max(0.5);
                Strip {
                    analysis: [Filter::strip(f, q); 2],
                    synthesis: [Filter::strip(f * DRAG, q); 2],
                    envelope: [0.0; 2],
                    power: 1e-4,
                    centre: f,
                }
            })
            .collect();
        Self { strips, tracking: 1.0 - (-TAU * TRACKING / SAMPLE_RATE).exp(), phase: 0.0, seed: 0x9E37_79B9, breath: 0.0 }
    }
}

impl Voice {
    /// In place, without delay. 48 kHz, one channel.
    pub fn process(&mut self, sound: &mut [f32]) {
        // No detail of the timbre is deduced: only the balance between bass and treble decides the breath.
        let (mut bass, mut treble) = (0.0, 0.0);
        for b in &self.strips {
            if b.centre < 1000.0 {
                bass += b.envelope[1];
            } else if b.centre > 3000.0 {
                treble += b.envelope[1];
            }
        }
        let wanted_one = (treble / (bass + treble + 1e-6) * 2.2 - 0.6).clamp(0.0, 1.0);
        self.breath += (wanted_one - self.breath) * 0.5;
        for x in sound {
            self.phase = (self.phase + HEIGHT / SAMPLE_RATE).fract();
            // Softened sawtooth: rich in harmonics, without clicks.
            let saw = 1.0 - 2.0 * self.phase + (PI * self.phase).cos().powi(15);
            self.seed ^= self.seed << 13;
            self.seed ^= self.seed >> 17;
            self.seed ^= self.seed << 5;
            let noise = self.seed as f32 / u32::MAX as f32 * 2.0 - 1.0;
            let mut y = 0.0;
            for b in &mut self.strips {
                let [f, g] = &mut b.analysis;
                let v = g.pass_on(f.pass_on(*x)).abs();
                b.envelope[0] += (v - b.envelope[0]) * self.tracking;
                b.envelope[1] += (b.envelope[0] - b.envelope[1]) * self.tracking;
                let s = (self.breath + ((b.centre - 3500.0) / 4000.0).clamp(0.0, 0.5)).min(1.0);
                let carrier = saw * (1.0 - s) + noise * s;
                let [f, g] = &mut b.synthesis;
                let c = g.pass_on(f.pass_on(carrier));
                b.power += (c * c - b.power) * 0.0005;
                y += b.envelope[1] * c / (b.power + 1e-7).sqrt();
            }
            *x = (y * 1.8).tanh();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthetic vowel: pulses at `f0` in two resonances.
    fn vowel(f0: f32, n: usize) -> Vec<f32> {
        let mut r = [Filter::strip(600.0, 6.0), Filter::strip(1400.0, 8.0)];
        let mut phase = 0.0;
        (0..n)
            .map(|_| {
                phase += f0 / SAMPLE_RATE;
                let x = if phase >= 1.0 { 6.0 } else { 0.0 };
                phase = f32::fract(phase);
                r[0].pass_on(x) + 0.7 * r[1].pass_on(x)
            })
            .collect()
    }

    /// Dominant pitch, by autocorrelation.
    fn height(s: &[f32]) -> f32 {
        let s = &s[s.len() / 2..];
        let n = s.len() - 700;
        let c = |d: usize| (0..n).map(|i| s[i] * s[i + d]).sum::<f32>();
        let l: Vec<f32> = (160..700).map(c).collect();
        // The first peak: the next ones are its multiples.
        let threshold = l.iter().copied().fold(f32::MIN, f32::max) * 0.9;
        let d = 160 + (1..l.len() - 1).find(|&i| l[i] >= threshold && l[i] >= l[i - 1] && l[i] >= l[i + 1]).unwrap();
        SAMPLE_RATE / d as f32
    }

    fn force(s: &[f32]) -> f32 {
        (s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32).sqrt()
    }

    #[test]
    fn pitch_of_the_voice_erased() {
        for f0 in [110.0, 165.0, 240.0] {
            let before = vowel(f0, 24_000);
            assert!((height(&before) - f0).abs() < 4.0);
            let mut after = before.clone();
            let mut v = Voice::default();
            after.chunks_mut(480).for_each(|t| v.process(t));
            let h = height(&after);
            assert!((h - HEIGHT).abs() < 2.0, "{f0} Hz gives {h} Hz");
            let r = force(&after[12_000..]) / force(&before[12_000..]);
            assert!((0.4..2.5).contains(&r), "level changed: {r}");
        }
    }

    #[test]
    fn silence_and_extreme_sound() {
        let mut v = Voice::default();
        let mut s = vec![0.0; 9600];
        v.process(&mut s);
        assert!(force(&s) < 1e-3);
        let mut s: Vec<f32> = (0..9600).map(|i| if i % 50 < 25 { 1.0 } else { -1.0 }).collect();
        v.process(&mut s);
        assert!(s.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
        s.fill(0.0);
        v.process(&mut s);
        assert!(force(&s[4800..]) < 0.01, "the sound doesn't die out");
    }
}
