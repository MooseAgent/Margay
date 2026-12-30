//! what a node has set for itself

use super::time::Time;
use std::cmp::Ordering;
use std::collections::BinaryHeap;

/// those of one time go off in the order they were set
#[derive(Clone)]
pub struct Timers<T> {
    /// when the first goes off
    next: Time,
    /// it is kept here: most nodes have one, and a heap is a cache miss
    first: Option<T>,
    later: BinaryHeap<Set<T>>,
    /// how many were set, and which of them `first` is
    set: u64,
    order: u64,
}

#[derive(Clone)]
struct Set<T> {
    time: Time,
    order: u64,
    timer: T,
}

impl<T> Default for Timers<T> {
    fn default() -> Timers<T> {
        Timers {
            next: Time::MAX,
            first: None,
            later: BinaryHeap::new(),
            set: 0,
            order: 0,
        }
    }
}

impl<T> Timers<T> {
    #[inline(always)]
    pub(super) fn set(&mut self, time: Time, timer: T) {
        self.set += 1;
        let mut later = Set {
            time,
            order: self.set,
            timer,
        };
        if time < self.next {
            let Some(first) = self.first.take() else {
                return self.is_first(later);
            };
            let first = Set {
                time: self.next,
                order: self.order,
                timer: first,
            };
            self.is_first(std::mem::replace(&mut later, first));
        }
        self.later.push(later);
    }

    #[inline(always)]
    fn is_first(&mut self, set: Set<T>) {
        (self.next, self.order, self.first) = (set.time, set.order, Some(set.timer));
    }

    /// when the first goes off. `Time::MAX`: none is set
    #[inline(always)]
    pub fn next(&self) -> Time {
        self.next
    }

    /// takes the first
    #[inline(always)]
    pub fn pop(&mut self) -> Option<T> {
        let first = self.first.take();
        self.next = Time::MAX;
        if !self.later.is_empty()
            && let Some(later) = self.later.pop()
        {
            self.is_first(later);
        }
        first
    }

    pub fn len(&self) -> usize {
        usize::from(self.first.is_some()) + self.later.len()
    }

    pub fn is_empty(&self) -> bool {
        self.first.is_none()
    }
}

// the greatest leaves a `BinaryHeap` first
impl<T> Ord for Set<T> {
    fn cmp(&self, other: &Set<T>) -> Ordering {
        (other.time, other.order).cmp(&(self.time, self.order))
    }
}

impl<T> PartialOrd for Set<T> {
    fn partial_cmp(&self, other: &Set<T>) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl<T> PartialEq for Set<T> {
    fn eq(&self, other: &Set<T>) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl<T> Eq for Set<T> {}
