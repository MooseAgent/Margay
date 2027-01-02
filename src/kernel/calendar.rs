//! which parts each pass visits (see `plan`)

use super::bounds::{Bounds, NEAR, Visit};
use super::wheel::Wheel;
use std::ops::Range;

#[derive(Clone)]
pub(super) struct Calendar {
    pub(super) bounds: Bounds,
    /// per place
    parts: Vec<Visit>,
    /// the pass in progress, or the last
    pass: u64,
    /// no later one has been in progress
    pub(super) front: u64,
    /// a run ends in the middle of some passes, and the next goes back to the first of these: so
    /// many before the last, at most. 0: they are too many
    pub(super) back: u64,
    phases: usize,
    /// for `NEAR` passes from `front - back` on, by `pass % NEAR` and phase: how many parts, and
    /// a bit for each place in `words` words
    near: Vec<(u32, Box<[u64]>)>,
    /// bit `pass % NEAR`, of passes from `pass` on: that pass has a visit, or had one
    filled: u64,
    /// places, for later passes
    far: Wheel<u32>,
}

const BACK: u64 = 8;

impl Calendar {
    /// `parts`: by place. `last`: the greatest lag of any, on this thread or not
    pub(super) fn new((step, last): (u64, u64), phases: usize, parts: Vec<Visit>) -> Calendar {
        let words = parts.len().div_ceil(64);
        let none = || (0, vec![0; words].into_boxed_slice());
        // the parts that run furthest are so many ahead of the others, and a thread may have
        // turned to one more
        let back = last / step + 2;
        Calendar {
            bounds: Bounds::new(step, last),
            parts,
            pass: 0,
            front: 0,
            back: if back <= BACK { back } else { 0 },
            phases,
            near: (0..NEAR as usize * phases).map(|_| none()).collect(),
            filled: 0,
            far: Wheel::default(),
        }
    }

    /// no visits any more. `pass`: nothing will be before it
    pub(super) fn clear(&mut self, pass: u64) {
        (self.pass, self.front, self.filled) = (pass, pass, 0);
        for (count, places) in &mut self.near {
            *count = 0;
            places.fill(0);
        }
        self.far = Wheel::default();
    }

    /// at the end of a run: goes back to the passes that it ended in
    pub(super) fn reopen(&mut self) {
        self.pass = self.front.saturating_sub(self.back);
        for pass in self.pass..=self.front {
            let first = self.slot(pass, 0);
            let mut phases = self.near[first..first + self.phases].iter();
            let has_visit = u64::from(phases.any(|(count, _)| *count > 0));
            self.filled &= !(1 << (pass % NEAR));
            self.filled |= has_visit << (pass % NEAR);
        }
    }

    pub(super) fn pass(&self) -> u64 {
        self.pass
    }

    /// by place
    pub(super) fn visits(&self) -> &[Visit] {
        &self.parts
    }

    fn slot(&self, pass: u64, phase: u32) -> usize {
        (pass % NEAR) as usize * self.phases + phase as usize
    }

    #[inline(always)]
    pub(super) fn add(&mut self, place: u32, pass: u64) {
        if !self.is_near(pass) {
            return self.far.put(pass, place);
        }
        let slot = self.slot(pass, self.parts[place as usize].phase);
        let (count, places) = &mut self.near[slot];
        let (word, bit) = (&mut places[place as usize / 64], 1 << (place % 64));
        // it is set for a part that was put off to this pass, came sooner, and comes again
        *count += u32::from(*word & bit == 0);
        *word |= bit;
        self.filled |= 1 << (pass % NEAR);
    }

    /// whether it was added for `pass` and that is still to come. so too if that is far
    pub(super) fn has(&self, place: u32, pass: u64) -> bool {
        let slot = self.slot(pass, self.parts[place as usize].phase);
        !self.is_near(pass) || self.near[slot].1[place as usize / 64] >> (place % 64) & 1 != 0
    }

    /// the first pass from `pass` on that has a visit. `pass`: that in progress, or later
    pub(super) fn next_pass(&self, pass: u64) -> Option<u64> {
        // those behind the one in progress are of passes ahead
        let behind = self.filled.rotate_right((pass % NEAR) as u32);
        let ahead = behind & u64::MAX.checked_shr((pass - self.pass) as u32).unwrap_or(0);
        match ahead {
            0 => self.far.next_pass(),
            ahead => Some(pass + u64::from(ahead.trailing_zeros())),
        }
    }

    /// the places that a pass visits, of which there is room for in `near`
    pub(super) fn places(&self, pass: u64) -> impl Iterator<Item = u32> {
        let first = self.slot(pass, 0);
        let phases = self.near[first..first + self.phases].iter();
        phases
            .filter(|(count, _)| *count > 0)
            .flat_map(|(_, places)| {
                (0..).zip(places).flat_map(|(word, bits)| {
                    let mut rest = *bits;
                    std::iter::from_fn(move || {
                        let bit = rest.trailing_zeros();
                        rest &= rest.wrapping_sub(1);
                        (bit < u64::BITS).then_some(word * u64::BITS + bit)
                    })
                })
            })
    }

    /// whether `places` knows all visits of a pass
    pub(super) fn is_near(&self, pass: u64) -> bool {
        pass < self.front + NEAR - self.back
    }

    /// so many, from the first that the next run may go back to
    pub(super) fn kept(&self, passes: u32) -> Range<u64> {
        let first = self.front.saturating_sub(self.back);
        first..first + u64::from(passes)
    }

    /// goes on to `pass`. there is nothing to visit in the passes before it
    pub(super) fn begin_pass(&mut self, pass: u64) {
        if pass > self.pass {
            self.filled &= !(1 << (self.pass % NEAR));
        }
        (self.pass, self.front) = (pass, pass.max(self.front));
        let last = self.front + NEAR - self.back - 1;
        if !self.far.skips(last) {
            let mut far = std::mem::take(&mut self.far);
            far.take(last, |pass, place| self.add(place, pass));
            self.far = far;
        }
    }

    /// takes the first place from `from` on that the pass in progress visits in `phase`. a
    /// visit may add others behind it
    #[inline(always)]
    pub(super) fn next_place(&mut self, phase: u32, from: u32) -> Option<u32> {
        let slot = self.slot(self.pass, phase);
        let (count, places) = &mut self.near[slot];
        if *count == 0 {
            return None;
        }
        let mut word = from as usize / 64;
        let mut bits = *places.get(word)? & (u64::MAX << (from % 64));
        while bits == 0 {
            word += 1;
            bits = *places.get(word)?;
        }
        let bit = bits.trailing_zeros();
        places[word] &= !(1 << bit);
        *count -= 1;
        Some(word as u32 * 64 + bit)
    }
}
