//! which class of a port sends next, where strict priority alone does not say: classes that
//! take turns, and classes behind a token bucket

use super::drr::Drr;
use super::port::Queue;
use super::rate::Rate;
use crate::kernel::Time;

/// token bucket: a packet leaves once the bucket holds its bytes. it begins full
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Shaper {
    pub rate: Rate,
    /// bytes the bucket holds. a longer packet panics: it could never leave
    pub burst: u32,
}

#[derive(Clone)]
pub(super) struct Scheduler {
    drr: Option<Drr>,
    /// by class. empty if there are none
    buckets: Box<[Option<Bucket>]>,
    /// bit `c`: someone holds class `c` (`HeldBy`)
    pub(super) paused: u32,
}

#[derive(Clone)]
struct Bucket {
    shaper: Shaper,
    /// when the bucket is full if nothing more leaves
    full_at: Time,
}

impl Bucket {
    /// when it holds `bytes`
    fn holds(&self, bytes: u32) -> Time {
        let Shaper { rate, burst } = self.shaper;
        let missing = burst.checked_sub(bytes).unwrap_or_else(|| {
            panic!("a packet of {bytes} bytes at a shaper with a burst of {burst} bytes")
        });
        let before = rate.time(missing.into()).as_ps();
        Time::from_ps(self.full_at.as_ps().saturating_sub(before))
    }

    fn take(&mut self, now: Time, bytes: u32) {
        self.full_at = self.full_at.max(now) + self.shaper.rate.time(bytes.into());
    }
}

impl Scheduler {
    /// `None` if strict priority is all there is
    pub(super) fn new(queues: &[Queue]) -> Option<Scheduler> {
        let drr = Drr::new(queues);
        let bucket = |queue: &Queue| {
            queue.shaper.map(|shaper| Bucket {
                shaper,
                full_at: Time::ZERO,
            })
        };
        let buckets = match queues.iter().all(|queue| queue.shaper.is_none()) {
            true if drr.is_none() => return None,
            true => Box::default(),
            false => queues.iter().map(bucket).collect(),
        };
        Some(Scheduler {
            drr,
            buckets,
            paused: 0,
        })
    }

    #[inline(always)]
    pub(super) fn has_shapers(&self) -> bool {
        !self.buckets.is_empty()
    }

    /// if no class has a shaper
    pub(super) fn turns(&mut self) -> Option<&mut Drr> {
        self.drr.as_mut().filter(|_| self.buckets.is_empty())
    }

    /// classes with a bucket, one bit each
    pub(super) fn shaped(&self) -> u32 {
        let bits = (0..).zip(&self.buckets);
        bits.map(|(class, bucket)| u32::from(bucket.is_some()) << class)
            .sum()
    }

    /// the class that sends now, if one can. `waiting`: a bit for each that has packets. `held`: a
    /// bit for each that may not send, or has a bucket. `first`: bytes of the first packet of a
    /// class that has some
    pub(super) fn pick(
        &mut self,
        now: Time,
        (waiting, held): (u32, u32),
        first: impl Fn(usize) -> u32,
    ) -> Option<usize> {
        let mut ready = waiting & !held;
        let mut behind = match self.has_shapers() {
            true => waiting & held & !self.paused,
            false => 0,
        };
        while behind != 0 {
            let class = behind.trailing_zeros();
            behind &= behind - 1;
            let bucket = &self.buckets[class as usize];
            let holds = |bucket: &Bucket| bucket.holds(first(class as usize)) <= now;
            ready |= u32::from(bucket.as_ref().is_some_and(holds)) << class;
        }
        if ready == 0 {
            return None;
        }
        let class = match &mut self.drr {
            Some(drr) => drr.pick(ready, &first),
            None => ready.trailing_zeros() as usize,
        };
        if let Some(Some(bucket)) = self.buckets.get_mut(class) {
            bucket.take(now, first(class));
        }
        Some(class)
    }

    /// whether a packet goes at once that finds the port idle and its class empty
    pub(super) fn passes(&mut self, now: Time, class: usize, bytes: u32) -> bool {
        let Some(Some(bucket)) = self.buckets.get_mut(class) else {
            return false;
        };
        let passes = self.paused >> class & 1 == 0 && bucket.holds(bytes) <= now;
        if passes {
            bucket.take(now, bytes);
        }
        passes
    }

    /// when the first of the packets that wait for their buckets may go. `first` as in `pick`
    #[inline(always)]
    pub(super) fn next(&self, first: impl Fn(usize) -> Option<u32>) -> Option<Time> {
        match self.has_shapers() {
            true => self.next_shaped(first),
            false => None,
        }
    }

    #[inline(never)]
    fn next_shaped(&self, first: impl Fn(usize) -> Option<u32>) -> Option<Time> {
        let holds = |(class, bucket): (usize, &Option<Bucket>)| {
            let bucket = (bucket.as_ref()).filter(|_| self.paused >> class & 1 == 0)?;
            first(class).map(|bytes| bucket.holds(bytes))
        };
        self.buckets.iter().enumerate().filter_map(holds).min()
    }
}
