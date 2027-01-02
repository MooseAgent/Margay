//! packet sequence numbers as one end of a connection counts them, which never start again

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
    /// PSN `p` is bit `p % 64` of word `p / 64`. the words from `base` on are in a ring: word `w`
    /// in place `w % 2` here, as long as 2 are enough. most sets never need more, and none of the
    /// heap
    near: [u64; 2],
    /// or in a larger one, of 4 words, 8 and so on
    far: Box<[u64]>,
}

impl PsnSet {
    /// all before `next`
    pub fn before(next: u64) -> PsnSet {
        let mut near = [0; 2];
        near[(next / 64 % 2) as usize] = (1 << (next % 64)) - 1;
        PsnSet {
            base: next / 64 * 64,
            near,
            far: Box::default(),
        }
    }

    #[inline(always)]
    fn ring(&self) -> &[u64] {
        match self.far.is_empty() {
            true => &self.near,
            false => &self.far,
        }
    }

    fn ring_mut(&mut self) -> &mut [u64] {
        match self.far.is_empty() {
            true => &mut self.near,
            false => &mut self.far,
        }
    }

    /// the lowest PSN not in the set
    #[inline(always)]
    pub fn next(&self) -> u64 {
        let ring = self.ring();
        let first = ring[(self.base / 64) as usize & (ring.len() - 1)];
        self.base + u64::from(first.trailing_ones())
    }

    /// PSNs `64 * at` to `64 * at + 63`, lowest bit first
    pub fn word(&self, at: u64) -> u64 {
        let ring = self.ring();
        match at.checked_sub(self.base / 64) {
            None => u64::MAX,
            Some(above) if above < ring.len() as u64 => ring[at as usize & (ring.len() - 1)],
            Some(_) => 0,
        }
    }

    pub fn has(&self, psn: u64) -> bool {
        self.word(psn / 64) >> (psn % 64) & 1 == 1
    }

    /// false if it was in the set
    #[inline(always)]
    pub fn insert(&mut self, psn: impl Into<u64>) -> bool {
        let psn = psn.into();
        let (at, above) = ((psn / 64) as usize, psn.wrapping_sub(self.base));
        let last = self.far.len().wrapping_sub(1);
        let word = match self.far.get_mut(at & last) {
            None if above < 128 => &mut self.near[at % 2],
            Some(word) if above / 64 <= last as u64 => word,
            _ => return self.insert_outside(psn),
        };
        let (before, bit) = (*word, 1 << (psn % 64));
        *word = before | bit;
        // the other words wait for the first
        if before | bit == u64::MAX && above < 64 {
            self.advance();
        }
        before & bit == 0
    }

    /// one that the ring has no place for
    #[cold]
    fn insert_outside(&mut self, psn: u64) -> bool {
        if psn < self.base {
            return false;
        }
        let (first, words) = (self.base / 64, self.ring().len() as u64);
        let more = (psn / 64 - first + 1).next_power_of_two();
        let mut ring = vec![0; more as usize];
        for at in first..first + words {
            ring[(at % more) as usize] = self.word(at);
        }
        ring[(psn / 64 % more) as usize] |= 1 << (psn % 64);
        self.far = ring.into();
        true
    }

    /// those of PSNs `64 * at` to `64 * at + 63` that have a bit, lowest first. returns which of them
    /// were not in the set
    pub fn insert_word(&mut self, at: u64, bits: u64) -> u64 {
        let news = bits & !self.word(at);
        if news == 0 {
            return 0;
        }
        if at - self.base / 64 >= self.ring().len() as u64 {
            self.insert_outside(at * 64 + u64::from(news.trailing_zeros()));
        }
        let ring = self.ring_mut();
        let word = &mut ring[at as usize & (ring.len() - 1)];
        *word |= news;
        if *word == u64::MAX && at == self.base / 64 {
            self.advance();
        }
        news
    }

    /// over the words that are full
    #[inline(never)]
    fn advance(&mut self) {
        let before = self.base / 64;
        while self.word(self.base / 64) == u64::MAX {
            let at = self.base / 64;
            let ring = self.ring_mut();
            ring[at as usize & (ring.len() - 1)] = 0;
            self.base += 64;
        }
        // once around a larger ring, 2 words may be enough again
        let (first, words) = (self.base / 64, self.far.len() as u64);
        if words > 0 && first / words > before / words && self.last_word() <= first + 1 {
            for at in first..first + 2 {
                self.near[(at % 2) as usize] = self.word(at);
            }
            self.far = Box::default();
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
        let first = self.base / 64;
        let mut words = (first..first + self.ring().len() as u64).rev();
        words.find(|at| self.word(*at) != 0).unwrap_or(first)
    }

    /// a PSN is missing below the highest
    pub fn has_gaps(&self) -> bool {
        let first = self.word(self.base / 64);
        first & (first + 1) != 0 || self.last_word() > self.base / 64
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bits::ones;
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

    /// some PSNs of a word at a time, some of them again
    #[test]
    fn a_word_at_a_time_is_the_same() {
        for (seed, start) in (0..50).flat_map(|seed| [(seed, 0), (seed, 70)]) {
            let mut random = Random::new(seed, 0, 0);
            let (mut words, mut one_by_one) = (PsnSet::before(start), PsnSet::before(start));
            for _ in 0..200 {
                let at = start / 64 + random.below(10);
                let bits = random.next() & random.next();
                let psns = ones(bits).map(|bit| at * 64 + bit as u64);
                let news = psns.filter(|psn| one_by_one.insert(*psn));
                let news = news.fold(0, |news, psn| news | 1 << (psn % 64));
                assert_eq!(words.insert_word(at, bits), news);
                assert_eq!(words.next(), one_by_one.next());
                assert!((0..12).all(|at| words.word(at) == one_by_one.word(at)));
            }
        }
    }

    /// one packet far ahead, and then all in order
    #[test]
    fn a_gap_that_has_closed_takes_no_room() {
        let mut set = PsnSet::default();
        assert!(set.insert(5_000u64));
        assert!((0..5_000u64).all(|psn| set.insert(psn)));
        assert!((5_001..14_000u64).all(|psn| set.insert(psn) && set.next() == psn + 1));
        assert!(set.far.is_empty());
        assert_eq!(set.end(), 14_000);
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
