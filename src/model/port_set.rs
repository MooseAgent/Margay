//! some of the ports of a node: a bit for each

use crate::bits::ones;
use crate::kernel::Time;

#[derive(Clone)]
pub(super) struct PortSet(Box<[u64]>);

impl PortSet {
    /// none of so many ports
    pub fn new(ports: usize) -> PortSet {
        PortSet(vec![0; ports.div_ceil(64)].into())
    }

    /// all ports that are not among them
    pub fn others(&self) -> PortSet {
        PortSet(self.0.iter().map(|word| !word).collect())
    }

    #[inline(always)]
    pub fn contains(&self, port: u32) -> bool {
        let word = self.0.get(port as usize / 64);
        word.is_some_and(|word| word >> (port % 64) & 1 != 0)
    }

    #[inline(always)]
    pub fn insert(&mut self, port: u32) {
        self.0[port as usize / 64] |= 1 << (port % 64);
    }

    #[inline(always)]
    pub fn set(&mut self, port: u32, is_in: bool) {
        let (word, bit) = (&mut self.0[port as usize / 64], port % 64);
        *word = *word & !(1 << bit) | u64::from(is_in) << bit;
    }

    #[inline(always)]
    pub fn remove(&mut self, port: u32) {
        self.0[port as usize / 64] &= !(1 << (port % 64));
    }

    pub fn words(&self) -> usize {
        self.0.len()
    }

    /// 64 of them, a bit each
    #[inline(always)]
    pub fn word(&self, word: usize) -> u64 {
        self.0[word]
    }

    pub fn clear(&mut self) {
        self.0.fill(0);
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|word| *word == 0)
    }

    /// the first at `from` or after it, and if there is none the first of all
    pub fn next(&self, from: u32) -> Option<u32> {
        let (word, bit) = (from as usize / 64, from % 64);
        let first = (self.0[word] >> bit << bit, word);
        let others = (word + 1..self.0.len()).chain(0..=word);
        let others = others.map(|word| (self.0[word], word));
        let found = std::iter::once(first)
            .chain(others)
            .find(|(bits, _)| *bits != 0);
        found.map(|(bits, word)| word as u32 * u64::BITS + bits.trailing_zeros())
    }

    /// takes each in turn, by number. returns when the first of them is due, and forgets those
    /// that never are
    #[inline(always)]
    pub fn first_due(&mut self, mut due: impl FnMut(u32) -> Time) -> Time {
        let mut first = Time::MAX;
        for (word, bits) in (0..).zip(&mut self.0) {
            for port in ones(*bits) {
                let due = due(word * u64::BITS + port as u32);
                *bits &= !(u64::from(due == Time::MAX) << port);
                first = first.min(due);
            }
        }
        first
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> {
        let words = (0..).zip(&self.0);
        words.flat_map(|(word, bits)| ones(*bits).map(move |bit| word * u64::BITS + bit as u32))
    }
}
