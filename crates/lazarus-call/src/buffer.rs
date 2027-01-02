//! Puts voice packets back in order and absorbs their lateness: the smallest delay that avoids cutoffs.
use std::collections::BTreeMap;

const MIN: usize = 2;
const MAX: usize = 10;
/// Beyond that, the peer has started counting again or is fooling us.
const JUMP: u32 = 500;
const GUARDS: usize = 50;
/// Frames invented in a row before going quiet.
const FILL_IN: u32 = 4;
/// A longer hole isn't filled: we resume at the present.
const HOLE: u32 = 5;

#[derive(Debug, PartialEq, Eq)]
pub enum Taken {
    Packet(Vec<u8>),
    /// Lost or late; the next packet, if it is there, makes it possible to rebuild it in part.
    LostOne(Option<Vec<u8>>),
    Nothing,
}

pub struct Buffer {
    packets: BTreeMap<u32, Vec<u8>>,
    /// `None`: waits until there is enough lead.
    next_one: Option<u32>,
    /// Packets of lead wanted.
    target_one: usize,
    empty_ones: u32,
    /// Takes since the last adjustment.
    calm: u32,
}

impl Default for Buffer {
    fn default() -> Self {
        Self { packets: BTreeMap::new(), next_one: None, target_one: 3, empty_ones: 0, calm: 0 }
    }
}

impl Buffer {
    pub fn add(&mut self, n: u32, p: Vec<u8>) {
        if let Some(x) = self.next_one {
            if n < x && x - n < JUMP {
                return; // too late
            }
            if n.abs_diff(x) >= JUMP {
                self.packets.clear();
                self.next_one = None;
            }
        }
        self.packets.insert(n, p);
        while self.packets.len() > GUARDS {
            self.packets.pop_first();
        }
    }

    /// Twenty milliseconds of voice.
    pub fn take(&mut self) -> Taken {
        let first = self.packets.first_key_value().map(|(n, _)| *n);
        let mut n = match (self.next_one, first) {
            (None, Some(p)) if self.packets.len() >= self.target_one => p,
            (None, _) => return Taken::Nothing,
            (Some(n), Some(p)) if p > n && p - n > HOLE => p,
            (Some(n), _) => n,
        };
        self.calm += 1;
        if self.packets.is_empty() {
            self.empty_ones += 1;
            self.calm = 0;
            self.next_one = Some(n);
            if self.empty_ones <= FILL_IN {
                return Taken::LostOne(None);
            }
            self.next_one = None;
            self.target_one = (self.target_one + 1).min(MAX);
            return Taken::Nothing;
        }
        self.empty_ones = 0;
        // Too much lead is lateness to the ear: one frame is skipped from time to time.
        if self.packets.len() > self.target_one + 2 && self.calm.is_multiple_of(10) {
            self.packets.remove(&n);
            n = n.saturating_add(1);
        }
        if self.calm >= 500 {
            (self.calm, self.target_one) = (0, (self.target_one - 1).max(MIN));
        }
        self.next_one = Some(n.saturating_add(1));
        match self.packets.remove(&n) {
            Some(p) => Taken::Packet(p),
            None => Taken::LostOne(self.packets.get(&n.saturating_add(1)).cloned()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(n: u32) -> Vec<u8> {
        n.to_be_bytes().to_vec()
    }

    #[test]
    fn order_loss_and_duplicate() {
        let mut t = Buffer::default();
        assert_eq!(t.take(), Taken::Nothing);
        for n in [11, 10, 13, 10] {
            t.add(n, p(n));
        }
        assert_eq!(t.take(), Taken::Packet(p(10)));
        assert_eq!(t.take(), Taken::Packet(p(11)));
        assert_eq!(t.take(), Taken::LostOne(Some(p(13))));
        t.add(12, p(12)); // too late
        assert_eq!(t.take(), Taken::Packet(p(13)));
        assert_eq!(t.take(), Taken::LostOne(None));
        t.add(14, p(14)); // merely being late loses nothing
        assert_eq!(t.take(), Taken::Packet(p(14)));
    }

    #[test]
    fn cutoff_then_back_to_the_present() {
        let mut t = Buffer::default();
        (0..3).for_each(|n| t.add(n, p(n)));
        (0..3).for_each(|n| assert_eq!(t.take(), Taken::Packet(p(n))));
        (0..FILL_IN).for_each(|_| assert_eq!(t.take(), Taken::LostOne(None)));
        assert_eq!(t.take(), Taken::Nothing);
        (90..93).for_each(|n| t.add(n, p(n)));
        assert_eq!(t.take(), Taken::Nothing, "the cutoff asked for more lead");
        t.add(93, p(93));
        assert_eq!(t.take(), Taken::Packet(p(90)));
        // The other side starts counting again.
        (5000..5004).for_each(|n| t.add(n, p(n)));
        assert_eq!(t.take(), Taken::Packet(p(5000)));
        t.add(u32::MAX, p(1));
        t.add(u32::MAX - 1, p(1));
        (0..60).for_each(|_| drop(t.take()));
    }

    /// A late burst doesn't leave a delay that lasts.
    #[test]
    fn lateness_absorbed() {
        let mut t = Buffer::default();
        (0..30).for_each(|n| t.add(n, p(n)));
        for n in 30..700 {
            t.take();
            t.add(n, p(n));
        }
        assert!(t.packets.len() <= t.target_one + 3, "{} packets of lead", t.packets.len());
    }
}
