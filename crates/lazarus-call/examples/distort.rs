//! Listen to the distorted voice without making a call. Reads and writes raw sound (f32, 48 kHz, one channel):
//! `ffmpeg -i voice.wav -f f32le -ar 48000 -ac 1 - | cargo run --example distort | ffplay -f f32le -ar 48000 -`
use std::io::{Read, Write};

fn main() -> std::io::Result<()> {
    let mut b = vec![];
    std::io::stdin().read_to_end(&mut b)?;
    let mut s: Vec<f32> = b.as_chunks::<4>().0.iter().map(|x| f32::from_le_bytes(*x)).collect();
    lazarus_call::distort(&mut s);
    std::io::stdout().write_all(&s.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
}
