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
        Some(Scheduler { drr, buckets })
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

    /// the class that sends now, if one can. `open`: a bit for each that has packets and may send,
    /// but for its bucket. `first`: bytes of the first packet of a class that has some
    pub(super) fn pick(
        &mut self,
        now: Time,
        open: u32,
        first: impl Fn(usize) -> u32,
    ) -> Option<usize> {
        let mut ready = open;
        for (class, bucket) in self.buckets.iter().enumerate() {
            if let Some(bucket) = bucket
                && open >> class & 1 != 0
                && bucket.holds(first(class)) > now
            {
                ready ^= 1 << class;
            }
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

    /// whether the bucket of a class, if it has one, lets a packet go at once that finds the port
    /// idle and its class empty
    pub(super) fn passes(&mut self, now: Time, class: usize, bytes: u32) -> bool {
        let Some(Some(bucket)) = self.buckets.get_mut(class) else {
            return true;
        };
        let passes = bucket.holds(bytes) <= now;
        if passes {
            bucket.take(now, bytes);
        }
        passes
    }

    /// when the first of the packets that wait for their buckets may go. `open` and `first` as in
    /// `pick`
    pub(super) fn next(&self, open: u32, first: impl Fn(usize) -> Option<u32>) -> Option<Time> {
        let holds = |(class, bucket): (usize, &Option<Bucket>)| {
            let bucket = (bucket.as_ref()).filter(|_| open >> class & 1 != 0)?;
            first(class).map(|bytes| bucket.holds(bytes))
        };
        self.buckets.iter().enumerate().filter_map(holds).min()
    }
}
