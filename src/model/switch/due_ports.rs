//! which ports of a switch may send, and when

use super::NO_PORT;
use crate::kernel::{Duration, Time};
use crate::model::port_set::PortSet;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(Clone)]
pub(super) struct DuePorts {
    /// those that may have something to send
    waiting: PortSet,
    /// of a visit that runs one port after the other: those that are still to be run
    pub left: PortSet,
    /// of a visit in order of time: when ports are due in it, the first on top. in ps after `since`,
    /// and the port in the last 32 bits
    due: BinaryHeap<Reverse<u64>>,
    since: Time,
    until: Time,
}

impl DuePorts {
    pub fn new(ports: usize) -> DuePorts {
        DuePorts {
            waiting: PortSet::new(ports),
            left: PortSet::new(ports),
            due: BinaryHeap::new(),
            since: Time::ZERO,
            until: Time::ZERO,
        }
    }

    /// `port` is next due at this time
    #[inline(always)]
    pub fn set(&mut self, port: u32, due: Time) {
        self.waiting.set(port, due < Time::MAX);
    }

    /// `port` may have something to send
    #[inline(always)]
    pub fn expect(&mut self, port: u32) {
        self.waiting.insert(port);
    }

    /// all of them are still to be run
    #[inline(always)]
    pub fn leave_all(&mut self) {
        self.left.copy_from(&self.waiting);
    }

    /// runs those. returns when the first of them is due again
    #[inline(always)]
    pub fn run_left(&mut self, mut run: impl FnMut(u32) -> Time) -> Time {
        let mut first = Time::MAX;
        for port in self.left.iter() {
            let due = run(port);
            self.waiting.set(port, due < Time::MAX);
            first = first.min(due);
        }
        first
    }

    /// a visit in order of time begins, or goes on in it. `due`: when a port is, as far as it knows
    pub fn begin(&mut self, (since, until): (Time, Time), due: impl Fn(u32) -> Time) {
        (self.since, self.until) = (since, until);
        self.due.clear();
        let ports = self.waiting.iter().map(|port| (due(port), port));
        let ports = ports.filter(|(time, _)| *time <= until);
        self.due
            .extend(ports.map(|(time, port)| DuePorts::key(time.since(since), port)));
    }

    /// no visit takes 2^32 ps
    #[inline(always)]
    fn key(after: Duration, port: u32) -> Reverse<u64> {
        Reverse(after.as_ps() << u32::BITS | u64::from(port))
    }

    /// `port` is due at `time`, in a visit in order of time
    #[inline(always)]
    pub fn push(&mut self, time: Time, port: u32) {
        self.expect(port);
        if time <= self.until {
            self.due.push(DuePorts::key(time.since(self.since), port));
        }
    }

    /// when the first is due in this visit
    #[inline(always)]
    pub fn next(&self) -> Time {
        let time = |first: &Reverse<u64>| self.since + Duration::from_ps(first.0 >> u32::BITS);
        self.due.peek().map_or(Time::MAX, time)
    }

    /// takes it
    #[inline(always)]
    pub fn pop(&mut self) -> u32 {
        self.due.pop().map_or(NO_PORT, |Reverse(key)| key as u32)
    }

    /// when the first port is due after the visit
    pub fn end(&mut self, due: impl Fn(u32) -> Time) -> Time {
        self.waiting.first_due(due)
    }
}
