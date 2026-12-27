//! Écouter la voix déformée sans passer d'appel. Lit et rend du son brut (f32, 48 kHz, une voie) :
//! `ffmpeg -i voix.wav -f f32le -ar 48000 -ac 1 - | cargo run --example deformer | ffplay -f f32le -ar 48000 -`
use std::io::{Read, Write};

fn main() -> std::io::Result<()> {
    let mut b = vec![];
    std::io::stdin().read_to_end(&mut b)?;
    let mut s: Vec<f32> = b.as_chunks::<4>().0.iter().map(|x| f32::from_le_bytes(*x)).collect();
    lazarus_appel::deformer(&mut s);
    std::io::stdout().write_all(&s.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
}
