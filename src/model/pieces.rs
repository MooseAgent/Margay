//! what has arrived of a message whose packets come in any order, and some twice

use std::collections::BTreeMap;

#[derive(Clone, Default, Debug)]
pub(super) struct Pieces {
    /// all before this byte have arrived, and these beyond it: from, to
    until: u64,
    beyond: BTreeMap<u64, u64>,
    arrived: u64,
}

impl Pieces {
    /// bytes `from..to` arrive. how many of them had not
    pub fn add(&mut self, mut from: u64, mut to: u64) -> u64 {
        let before = self.arrived;
        from = from.max(self.until);
        if from >= to {
            return 0;
        }
        // merges with what it touches
        while let Some((start, end)) = self.beyond.range(..=to).next_back()
            && *end >= from
        {
            let start = *start;
            (from, to) = (from.min(start), to.max(*end));
            self.arrived -= self.beyond.remove(&start).expect("found") - start;
        }
        self.arrived += to - from;
        if from == self.until {
            self.until = to;
        } else {
            self.beyond.insert(from, to);
        }
        self.arrived - before
    }

    pub fn arrived(&self) -> u64 {
        self.arrived
    }

    /// the first bytes before `end` that have not arrived, though later ones may have
    pub fn missing(&self, end: u64) -> Option<(u64, u64)> {
        let end = self.beyond.keys().next().copied().unwrap_or(end);
        (self.until < end).then_some((self.until, end))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Random;

    /// against a list of all bytes
    #[test]
    fn pieces_in_any_order_make_the_message() {
        let mut dice = Random::new(1, 0, 0);
        for _ in 0..500 {
            let size = 1 + dice.below(60);
            let mut pieces = Pieces::default();
            let mut here = vec![false; size as usize];
            while let Some((from, to)) = pieces.missing(size) {
                let first = here.iter().position(|here| !here).expect("one is missing");
                let run = here[first..].iter().take_while(|here| !**here).count();
                assert_eq!((from, to), (first as u64, (first + run) as u64));
                let at = dice.below(size);
                let end = size.min(at + 1 + dice.below(9));
                let new = here[at as usize..end as usize]
                    .iter()
                    .filter(|here| !**here);
                let new = new.count() as u64;
                assert_eq!(pieces.add(at, end), new);
                here[at as usize..end as usize].fill(true);
                let arrived = here.iter().filter(|here| **here).count();
                assert_eq!(pieces.arrived(), arrived as u64);
            }
            assert_eq!(pieces.arrived(), size);
        }
    }
}
