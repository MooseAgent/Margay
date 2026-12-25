//! pending events, least first. a run never adds an event earlier than the
//! last it took, so no comparison tree is needed: an event waits in the slot
//! named by the highest digit of its time that differs from `base`, and moves
//! to a lower level when `base` reaches that digit. cost per event is the
//! same at a thousand pending events and at ten million.
//!
//! events of one time leave in order of place, then seq. few are sorted. many
//! are put in order of place by counting, a byte at a time, which costs the
//! same per event however many there are. those of one place are then sorted
//! by seq

use std::mem;

/// bits per digit: a level is 64 slots and one word says which hold events
const DIGIT: u32 = 6;
const SLOTS: usize = 1 << DIGIT;
const LEVELS: usize = u64::BITS.div_ceil(DIGIT) as usize;
/// events of one time from which counting costs less than sorting
const MANY: usize = 64;

/// place of an event in the order of a run
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) struct Key {
    pub(super) time: u64,
    /// node, then rank of the source
    pub(super) place: u64,
    /// among sends from one source
    pub(super) seq: u64,
}

pub(super) struct Queue<M> {
    /// no event in a slot is earlier. in each slot of level 0, one time
    base: u64,
    /// per level, a bit per slot that holds events
    held: [u64; LEVELS],
    slots: Vec<Vec<(Key, M)>>,
    /// per level, emptied slots: their memory serves the next slot filled there
    spare: [Vec<Vec<(Key, M)>>; LEVELS],
    /// place and index of each event of a crowded time, and room to count them into
    order: [Vec<(u64, usize)>; 2],
}

impl<M> Queue<M> {
    pub(super) fn new() -> Queue<M> {
        Queue {
            base: 0,
            held: [0; LEVELS],
            slots: (0..LEVELS * SLOTS).map(|_| Vec::new()).collect(),
            spare: [const { Vec::new() }; LEVELS],
            order: [Vec::new(), Vec::new()],
        }
    }

    /// `key.time` after the last time taken, and after any limit that left `take` empty
    pub(super) fn push(&mut self, key: Key, message: M) {
        debug_assert!(key.time >= self.base);
        let level = match key.time ^ self.base {
            0 => 0,
            differs => differs.ilog2() / DIGIT,
        };
        let slot = (key.time >> (level * DIGIT)) as usize % SLOTS;
        self.held[level as usize] |= 1 << slot;
        let held = &mut self.slots[level as usize * SLOTS + slot];
        if held.capacity() == 0 {
            *held = self.spare[level as usize].pop().unwrap_or_default();
        }
        held.push((key, message));
    }

    /// every event of the least time, in order, if that time is at or before `limit`.
    /// `batch` comes empty
    pub(super) fn take(&mut self, limit: u64, batch: &mut Vec<(Key, M)>) {
        while let Some(level) = self.held.iter().position(|held| *held != 0) {
            let slot = self.held[level].trailing_zeros() as usize;
            let shift = level as u32 * DIGIT;
            let floor = ((self.base >> shift >> DIGIT << DIGIT) | slot as u64) << shift;
            if floor > limit {
                return;
            }
            let held = &mut self.slots[level * SLOTS + slot];
            if level == 0 {
                self.held[0] &= !(1 << slot);
                self.base = floor;
                mem::swap(batch, held);
                match batch.len() {
                    ..MANY => batch.sort_unstable_by_key(|(key, _)| (key.place, key.seq)),
                    _ => count(batch, &mut self.order),
                }
                return;
            }
            if let [(key, _)] = held[..] {
                // alone in the least slot: the least event, without going down the levels
                if key.time > limit {
                    return;
                }
                self.held[level] &= !(1 << slot);
                self.base = key.time;
                batch.extend(held.pop());
                self.spare[level].push(mem::take(held));
                return;
            }
            self.held[level] &= !(1 << slot);
            let mut moved = mem::take(held);
            // not past `limit`: an event of another part may still come for any time after it
            let least = moved.iter().map(|(key, _)| key.time).min();
            self.base = least.unwrap_or(self.base).min(limit.saturating_add(1));
            // each differs from the new base in a lower digit: none comes back here
            for (key, message) in moved.drain(..) {
                self.push(key, message);
            }
            self.spare[level].push(moved);
        }
    }

    /// time of the least event
    pub(super) fn least(&self) -> Option<u64> {
        let level = self.held.iter().position(|held| *held != 0)?;
        let slot = self.held[level].trailing_zeros() as usize;
        let times = self.slots[level * SLOTS + slot].iter();
        times.map(|(key, _)| key.time).min()
    }
}

/// puts events of one time in order of place, then seq, as sorting would. out of line:
/// most times have few events and do not come here
#[inline(never)]
fn count<M>(batch: &mut [(Key, M)], [order, room]: &mut [Vec<(u64, usize)>; 2]) {
    order.clear();
    order.extend(batch.iter().map(|(key, _)| key.place).zip(0..));
    by_bytes(order, room);
    for same in order.chunk_by_mut(|a, b| a.0 == b.0) {
        if same.len() > 1 {
            same.sort_unstable_by_key(|(_, index)| batch[*index].0.seq);
        }
    }
    // each event to its place by swaps. an index below `at` names a place already
    // filled: what was there has moved on, to where that place's own index says
    for at in 0..order.len() {
        let mut from = order[at].1;
        while from < at {
            from = order[from].1;
        }
        order[at].1 = from;
        batch.swap(at, from);
    }
}

/// sorts `order` by its first field and keeps equals in the order they came: by counting,
/// a byte at a time, the bytes in which the fields differ. the work for each entry is
/// the same however many there are. `room` is space to count into
pub(super) fn by_bytes(order: &mut Vec<(u64, usize)>, room: &mut Vec<(u64, usize)>) {
    let Some((first, _)) = order.first().copied() else {
        return;
    };
    if room.len() < order.len() {
        room.resize(order.len(), (0, 0));
    }
    let differ = (order.iter()).fold(0, |differ, (key, _)| differ | (key ^ first));
    let sorted = order.len();
    let (mut from, mut to) = (&mut order[..], &mut room[..sorted]);
    let mut moved = false;
    // least byte first, each pass keeping the order of the pass before
    for shift in (0..u64::BITS).step_by(8) {
        let byte = |key: u64| (key >> shift) as usize & 0xff;
        if byte(differ) == 0 {
            continue;
        }
        let mut next = [0; 256];
        from.iter().for_each(|(key, _)| next[byte(*key)] += 1);
        let mut before = 0;
        for count in &mut next {
            (*count, before) = (before, before + *count);
        }
        for entry in from.iter() {
            let at = &mut next[byte(entry.0)];
            to[*at] = *entry;
            *at += 1;
        }
        mem::swap(&mut from, &mut to);
        moved = !moved;
    }
    if moved {
        mem::swap(order, room);
        order.truncate(sorted);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    fn random(state: &mut u64) -> u64 {
        *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = *state;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    /// a queue and the heap it must agree with
    struct Pair {
        queue: Queue<u64>,
        heap: BinaryHeap<Reverse<(Key, u64)>>,
        /// taken and not yet compared, last first
        batch: Vec<(Key, u64)>,
        seq: u64,
    }

    impl Pair {
        fn new() -> Pair {
            Pair {
                queue: Queue::new(),
                heap: BinaryHeap::new(),
                batch: Vec::new(),
                seq: 0,
            }
        }

        /// seq differs for each push and does not rise with them
        fn push(&mut self, time: u64, place: u64) {
            self.seq += 1;
            let seq = self.seq.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            let key = Key { time, place, seq };
            self.queue.push(key, seq);
            self.heap.push(Reverse((key, seq)));
        }

        /// pops both while the queue gives an event at or before `limit`
        fn pop(&mut self, limit: u64) -> Option<u64> {
            let least = self.heap.peek().map(|Reverse((key, _))| key.time);
            if self.batch.is_empty() {
                assert_eq!(self.queue.least(), least);
            }
            if self.batch.is_empty() {
                self.queue.take(limit, &mut self.batch);
                self.batch.reverse();
            }
            let popped = self.batch.pop();
            match least.filter(|least| *least <= limit) {
                Some(_) => assert_eq!(popped, self.heap.pop().map(|Reverse(event)| event)),
                None => assert_eq!(popped, None),
            }
            popped.map(|(key, _)| key.time)
        }
    }

    /// pushes ahead of the time popped, delays of every size, slots of few events and of many
    #[test]
    fn gives_what_a_heap_gives() {
        for seed in 0..60 {
            let (mut dice, mut pair, mut popped) = (seed, Pair::new(), 0);
            // odd seeds crowd a narrow range of times, so slots hold more than a few
            let spread = |dice: &mut u64| match seed % 2 {
                0 => (random(dice) >> (random(dice) % 64)).max(1),
                _ => 1 + random(dice) % 3_000,
            };
            for _ in 0..1 + seed * 40 {
                pair.push(spread(&mut dice), random(&mut dice) % 4);
            }
            while let Some(time) = pair.pop(u64::MAX) {
                popped += 1;
                for _ in 0..random(&mut dice) % 3 * u64::from(popped < 20_000) {
                    if let Some(time) = time.checked_add(spread(&mut dice)) {
                        pair.push(time, random(&mut dice) % 4);
                    }
                }
            }
            assert!(pair.heap.is_empty());
        }
    }

    /// one time with few events and with thousands, at places that differ in one byte, in
    /// every byte and in none, and with many events at one place
    #[test]
    fn orders_a_crowded_time() {
        let masks = [
            0,
            0xff,
            0x3,
            0xff00_0000_00ff,
            u64::MAX,
            0x8000_0001_0000_0100,
        ];
        for (seed, crowd) in (0..).zip([1, 2, MANY - 1, MANY, MANY + 1, 300, 5_000]) {
            for mask in masks {
                let (mut dice, mut pair) = (seed, Pair::new());
                for _ in 0..crowd {
                    pair.push(7, random(&mut dice) & mask);
                    pair.push(8 + random(&mut dice) % 2, random(&mut dice) & mask);
                }
                let popped = std::iter::from_fn(|| pair.pop(u64::MAX)).count();
                assert_eq!(popped, 2 * crowd);
            }
        }
    }

    /// keys that differ in no byte, in one, in all, and equal keys, which keep their order
    #[test]
    fn by_bytes_sorts_as_a_stable_sort_does() {
        let masks = [0, 0xff, 0xff00, 0xffff_0000_00ff, u64::MAX, 0x3];
        for (seed, count) in (0..).zip([0, 1, 2, 63, 1_000, 5_000]) {
            for mask in masks {
                let mut dice = seed;
                let keys = (0..count).map(|index| (random(&mut dice) & mask, index));
                let mut order: Vec<(u64, usize)> = keys.collect();
                let (mut sorted, mut room) = (order.clone(), vec![(7, 7); 3]);
                sorted.sort_by_key(|(key, _)| *key);
                by_bytes(&mut order, &mut room);
                assert_eq!(order, sorted);
            }
        }
    }

    /// the mistake an executor could make: an event for a time already taken
    #[test]
    #[cfg(debug_assertions)]
    #[should_panic]
    fn refuses_the_past() {
        let mut pair = Pair::new();
        pair.push(64, 0);
        pair.push(69, 0);
        assert_eq!(pair.pop(u64::MAX), Some(64));
        assert_eq!(pair.pop(u64::MAX), Some(69));
        pair.push(68, 0);
    }

    #[test]
    fn pops_the_first_and_the_last_instant() {
        let mut pair = Pair::new();
        for time in [u64::MAX, 0, u64::MAX, 1 << 63, 0] {
            pair.push(time, 0);
        }
        let times: Vec<u64> = std::iter::from_fn(|| pair.pop(u64::MAX)).collect();
        assert_eq!(times, [0, 0, 1 << 63, u64::MAX, u64::MAX]);
    }

    /// as a part of a run does: pops up to a limit, then takes events from
    /// elsewhere for any time after that limit, earlier than some it holds
    #[test]
    fn takes_late_arrivals_after_a_limit() {
        for seed in 0..60 {
            let (mut dice, mut pair, mut limit) = (seed, Pair::new(), 0u64);
            for _ in 0..2_000 {
                for _ in 0..random(&mut dice) % (4 + seed % 2 * 60) {
                    let ahead = (random(&mut dice) >> (random(&mut dice) % 64)) % (1 << 40);
                    pair.push(limit + 1 + ahead, random(&mut dice) % 4);
                }
                limit += 1 + (random(&mut dice) >> (20 + random(&mut dice) % 44));
                while let Some(time) = pair.pop(limit) {
                    // its own events, some within the limit
                    if random(&mut dice).is_multiple_of(4) {
                        pair.push(time + random(&mut dice) % 5_000, 9);
                    }
                }
            }
        }
    }
}
