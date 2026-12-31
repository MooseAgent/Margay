//! what is for a later pass: a hierarchical timing wheel (Varghese and Lauck, SOSP 1987)

/// slots of a level, a power of 2
const SLOTS: usize = 64;
const BITS: u32 = SLOTS.trailing_zeros();

/// entries, each for a pass. the level of one is the highest digit, to the base `SLOTS`, in
/// which its pass differs from `pass`, and its slot is that digit. so all entries of a pass
/// are in one slot, in the order they came, and those of a level are before those of the next
#[derive(Clone)]
pub(super) struct Wheel<T> {
    /// no entry is for an earlier one
    pass: u64,
    levels: Vec<Level<T>>,
}

#[derive(Clone)]
struct Level<T> {
    /// a bit for each slot that is not empty
    filled: u64,
    /// the first pass that a slot has an entry for. `u64::MAX` if it is empty
    first: [u64; SLOTS],
    slots: [Vec<(u64, T)>; SLOTS],
}

impl<T> Default for Wheel<T> {
    fn default() -> Wheel<T> {
        Wheel {
            pass: 0,
            levels: Vec::new(),
        }
    }
}

impl<T> Wheel<T> {
    /// `pass`: not before the last that `take` was called with
    #[inline(never)]
    pub(super) fn put(&mut self, pass: u64, entry: T) {
        debug_assert!(pass >= self.pass);
        let level = ((pass ^ self.pass) | 1).ilog2() / BITS;
        let slot = (pass >> (level * BITS)) as usize % SLOTS;
        if level as usize >= self.levels.len() {
            self.grow(level as usize + 1);
        }
        let level = &mut self.levels[level as usize];
        level.filled |= 1 << slot;
        level.first[slot] = pass.min(level.first[slot]);
        level.slots[slot].push((pass, entry));
    }

    #[cold]
    fn grow(&mut self, levels: usize) {
        self.levels.resize_with(levels, || Level {
            filled: 0,
            first: [u64::MAX; SLOTS],
            slots: std::array::from_fn(|_| Vec::new()),
        });
    }

    /// the first slot that is not empty: its level and its number
    fn first(&self) -> Option<(usize, usize)> {
        let level = self.levels.iter().position(|level| level.filled != 0)?;
        Some((level, self.levels[level].filled.trailing_zeros() as usize))
    }

    /// the first pass that has an entry
    pub(super) fn next_pass(&self) -> Option<u64> {
        let (level, slot) = self.first()?;
        Some(self.levels[level].first[slot])
    }

    /// the first of the passes that a slot is for
    fn begins(&self, level: usize, slot: usize) -> u64 {
        let shift = level as u32 * BITS;
        // the digits above are those of `pass`
        let above = self.pass & u64::MAX.checked_shl(shift + BITS).unwrap_or(0);
        above | (slot as u64) << shift
    }

    /// goes on to `pass`, if no entry has to move for that
    #[inline]
    pub(super) fn skips(&mut self, pass: u64) -> bool {
        let first = self.first();
        let skips = first.is_none_or(|(level, slot)| self.begins(level, slot) > pass);
        if skips {
            self.pass = pass.max(self.pass);
        }
        skips
    }

    /// takes out what is for passes up to `pass`, those of one pass in the order they came
    #[inline]
    pub(super) fn take(&mut self, pass: u64, mut due: impl FnMut(u64, T)) {
        while let Some((level, slot)) = self.first()
            && self.begins(level, slot) <= pass
        {
            self.pass = self.begins(level, slot);
            let from = &mut self.levels[level];
            from.filled &= !(1 << slot);
            from.first[slot] = u64::MAX;
            let mut entries = std::mem::take(&mut from.slots[slot]);
            for (at, entry) in entries.drain(..) {
                match at <= pass {
                    true => due(at, entry),
                    // of a lower level now. all of these are empty
                    false => self.put(at, entry),
                }
            }
            self.levels[level].slots[slot] = entries;
        }
        self.pass = pass.max(self.pass);
    }

    /// those of one pass in the order they came
    pub(super) fn into_entries(self) -> impl Iterator<Item = T> {
        let slots = self.levels.into_iter().flat_map(|level| level.slots);
        slots.flatten().map(|(_, entry)| entry)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &T> {
        let slots = self.levels.iter().flat_map(|level| &level.slots);
        slots.flatten().map(|(_, entry)| entry)
    }
}

#[cfg(test)]
mod tests {
    use super::Wheel;
    use crate::model::Random;
    use std::collections::BTreeMap;

    #[test]
    fn takes_those_of_a_pass_in_the_order_put() {
        for seed in 0..100 {
            let mut random = Random::new(seed, 0, 0);
            let (mut wheel, mut model) = (Wheel::default(), BTreeMap::new());
            let (mut pass, mut number) = (0, 0);
            while pass < 1 << 62 {
                for _ in 0..random.below(5) {
                    // as many near as far away
                    let later = pass + (random.next() >> (2 + random.below(62)));
                    model.insert((later, number), number);
                    wheel.put(later, number);
                    number += 1;
                }
                let first = model.keys().next().map(|(pass, _)| *pass);
                assert_eq!(wheel.next_pass(), first);
                pass = match random.below(8) {
                    0 => pass + (random.next() >> (2 + random.below(62))),
                    _ => first.unwrap_or(pass),
                };
                let later = model.split_off(&(pass + 1, 0));
                let due = std::mem::replace(&mut model, later);
                let mut taken = Vec::new();
                if !wheel.skips(pass) {
                    wheel.take(pass, |at, number| taken.push((at, number)));
                }
                // stable: entries of one pass stay as they came
                taken.sort_by_key(|(at, _)| *at);
                assert!(due.into_keys().eq(taken));
                assert_eq!(wheel.iter().count(), model.len());
            }
        }
    }
}
