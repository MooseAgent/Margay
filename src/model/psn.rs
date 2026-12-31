//! packet sequence numbers as one end of a connection counts them, which never start again

use std::collections::VecDeque;

/// the PSN whose lower 32 bits a packet carries: of those with these bits the nearest to `known`
pub fn nearest(carried: u32, known: u64) -> u64 {
    let ahead = carried.wrapping_sub(known as u32) as i32;
    known.wrapping_add_signed(ahead.into())
}

/// PSNs that one end has seen, a bit each. they fill up from below: all before `next`, and some
/// after it
#[derive(Clone, Default, Debug)]
pub struct PsnSet {
    /// a multiple of 64, up to `next` and less than 64 below it
    base: u64,
    /// bit `b` of word `w`: PSN `base + 64 * w + b`. packets that several paths reorder fall into
    /// these two. the others go to the heap, and a set seldom has any
    near: [u64; 2],
    /// the words after them. the last is not zero
    others: VecDeque<u64>,
}

impl PsnSet {
    /// all before `next`
    pub fn before(next: u64) -> PsnSet {
        PsnSet {
            base: next / 64 * 64,
            near: [(1 << (next % 64)) - 1, 0],
            others: VecDeque::new(),
        }
    }

    /// the lowest PSN not in the set
    #[inline(always)]
    pub fn next(&self) -> u64 {
        self.base + u64::from(self.near[0].trailing_ones())
    }

    pub fn len(&self) -> u64 {
        let words = self.near.iter().chain(&self.others);
        self.base + words.map(|word| u64::from(word.count_ones())).sum::<u64>()
    }

    /// PSNs `64 * at` to `64 * at + 63`, lowest bit first
    pub fn word(&self, at: u64) -> u64 {
        match at.checked_sub(self.base / 64) {
            None => u64::MAX,
            Some(near @ 0..2) => self.near[near as usize],
            Some(above) => (self.others.get(above as usize - 2)).map_or(0, |word| *word),
        }
    }

    pub fn has(&self, psn: u64) -> bool {
        self.word(psn / 64) >> (psn % 64) & 1 == 1
    }

    /// false if it was in the set
    #[inline(always)]
    pub fn insert(&mut self, psn: impl Into<u64>) -> bool {
        let psn = psn.into();
        let above = psn.wrapping_sub(self.base);
        let Some(word) = self.near.get_mut((above / 64) as usize) else {
            return self.insert_far(psn);
        };
        let (before, bit) = (*word, 1 << (above % 64));
        *word = before | bit;
        if self.near[0] == u64::MAX {
            self.advance();
        }
        before & bit == 0
    }

    #[cold]
    fn insert_far(&mut self, psn: u64) -> bool {
        if self.has(psn) {
            return false;
        }
        let above = (psn - self.base) as usize / 64 - 2;
        if self.others.len() <= above {
            self.others.resize(above + 1, 0);
        }
        self.others[above] |= 1 << (psn % 64);
        true
    }

    /// over the words that are full
    #[inline(never)]
    fn advance(&mut self) {
        while self.near[0] == u64::MAX {
            self.near = [self.near[1], self.others.pop_front().unwrap_or(0)];
            self.base += 64;
        }
    }

    /// of the packets of a flow: the first from `from` on that is not in the set, or, with none
    /// below `end`, the lowest
    pub fn missing(&self, from: u32, end: u32) -> u32 {
        let from = u64::from(from).max(self.next());
        let missing = (from..end.into()).find(|psn| !self.has(*psn));
        missing.unwrap_or(self.next()) as u32
    }

    /// one past the highest PSN in the set
    pub fn end(&self) -> u64 {
        let last = self.last_word();
        last * 64 + u64::from(u64::BITS - self.word(last).leading_zeros())
    }

    /// the word with the highest PSN in the set
    pub fn last_word(&self) -> u64 {
        let above = match self.others.len() as u64 {
            0 => u64::from(self.near[1] != 0),
            others => 1 + others,
        };
        self.base / 64 + above
    }

    /// a PSN is missing below the highest
    pub fn has_gaps(&self) -> bool {
        let [first, second] = self.near;
        !self.others.is_empty() || second != 0 || first & (first + 1) != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Random;
    use std::collections::BTreeSet;

    /// against a plain set, with 300 PSNs in random order, each offered twice. they begin at 0, in
    /// a word, and before 2^32
    #[test]
    fn it_is_the_set_of_what_was_inserted() {
        for (seed, start) in
            (0..20).flat_map(|seed| [(seed, 0), (seed, 70), (seed, (1 << 32) - 99)])
        {
            let mut random = Random::new(seed, 0, 0);
            let all = start..start + 300;
            let mut psns: Vec<u64> = all.clone().chain(all.clone()).collect();
            for left in (1..psns.len()).rev() {
                psns.swap(left, random.below(left as u64 + 1) as usize);
            }
            let (mut set, mut plain) = (PsnSet::before(start), BTreeSet::new());
            assert!((start - start % 64..start + 100).all(|psn| set.has(psn) == (psn < start)));
            for psn in psns {
                assert_eq!(set.insert(psn), plain.insert(psn));
                let next = (start..).find(|psn| !plain.contains(psn)).unwrap();
                let highest = *plain.last().unwrap();
                assert_eq!(set.next(), next);
                assert_eq!(set.has_gaps(), highest > next);
                assert_eq!(set.end(), highest + 1);
                assert_eq!(set.len(), start + plain.len() as u64);
                assert_eq!(set.last_word(), highest.max(next) / 64);
                assert!((start..start + 400).all(|psn| set.has(psn) == plain.contains(&psn)));
                if start == 0 {
                    let from = random.below(300);
                    let missing = (from..300).chain(0..).find(|psn| !plain.contains(psn));
                    assert_eq!(Some(set.missing(from as u32, 300).into()), missing);
                }
            }
        }
    }

    #[test]
    fn a_psn_is_the_nearest_with_what_a_packet_carries() {
        const WRAP: u64 = 1 << 32;
        for known in [0, 5, WRAP - 1, WRAP, WRAP + 7, 9 * WRAP - 3] {
            for psn in known.saturating_sub(1_000)..known + 1_000 {
                assert_eq!(nearest(psn as u32, known), psn);
            }
            assert_eq!(
                nearest((known + (WRAP / 2 - 1)) as u32, known),
                known + (WRAP / 2 - 1)
            );
        }
    }
}
