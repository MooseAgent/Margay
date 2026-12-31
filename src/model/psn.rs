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
    next: u64,
    /// bit `b`: PSN `64 * (next / 64) + b`. the others go to the heap, and a set seldom has any
    first: u64,
    /// the words after it. the last is not zero
    others: VecDeque<u64>,
}

impl PsnSet {
    /// all before `next`
    pub fn before(next: u64) -> PsnSet {
        PsnSet {
            next,
            first: (1 << (next % 64)) - 1,
            others: VecDeque::new(),
        }
    }

    /// the lowest PSN not in the set
    pub fn next(&self) -> u64 {
        self.next
    }

    /// PSNs `64 * at` to `64 * at + 63`, lowest bit first
    pub fn word(&self, at: u64) -> u64 {
        match at.checked_sub(self.next / 64) {
            None => u64::MAX,
            Some(0) => self.first,
            Some(above) => (self.others.get(above as usize - 1)).map_or(0, |word| *word),
        }
    }

    pub fn has(&self, psn: u64) -> bool {
        self.word(psn / 64) >> (psn % 64) & 1 == 1
    }

    /// false if it was in the set
    #[inline(always)]
    pub fn insert(&mut self, psn: impl Into<u64>) -> bool {
        let psn = psn.into();
        let with = self.first | 1 << (psn % 64);
        // most fall into the first word, and do not fill it
        if psn / 64 != self.next / 64 || with == u64::MAX {
            return self.insert_slow(psn);
        }
        self.next = self.next / 64 * 64 + u64::from(with.trailing_ones());
        std::mem::replace(&mut self.first, with) != with
    }

    fn insert_slow(&mut self, psn: u64) -> bool {
        if self.has(psn) {
            return false;
        }
        let above = (psn / 64 - self.next / 64) as usize;
        if above == 0 {
            self.first |= 1 << (psn % 64);
        } else {
            if self.others.len() < above {
                self.others.resize(above, 0);
            }
            self.others[above - 1] |= 1 << (psn % 64);
        }
        while self.first == u64::MAX {
            self.first = self.others.pop_front().unwrap_or(0);
            self.next = (self.next / 64 + 1) * 64;
        }
        self.next = self.next / 64 * 64 + u64::from(self.first.trailing_ones());
        true
    }

    /// of the packets of a flow: the first from `from` on that is not in the set, or, with none
    /// below `end`, the lowest
    pub fn missing(&self, from: u32, end: u32) -> u32 {
        let from = u64::from(from).max(self.next);
        let missing = (from..end.into()).find(|psn| !self.has(*psn));
        missing.unwrap_or(self.next) as u32
    }

    /// one past the highest PSN in the set
    pub fn end(&self) -> u64 {
        let last = self.others.back().unwrap_or(&self.first);
        self.last_word() * 64 + u64::from(u64::BITS - last.leading_zeros())
    }

    /// the word with the highest PSN in the set
    pub fn last_word(&self) -> u64 {
        self.next / 64 + self.others.len() as u64
    }

    /// a PSN is missing below the highest
    pub fn has_gaps(&self) -> bool {
        !self.others.is_empty() || self.first & (self.first + 1) != 0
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
