//! which ports of a switch may send, and when

use super::NO_PORT;
use crate::bits::ones;
use crate::kernel::{Duration, Group, Inbox, Time};
use crate::model::port_set::PortSet;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

#[derive(Clone)]
pub(super) struct DuePorts {
    /// when each is due, as it said last. a visit in order of time sets it at its end
    dues: Box<[Time]>,
    /// those that have something to send
    waiting: PortSet,
    /// of a visit in order of time: when ports are due in it, the first on top. in ps after
    /// `since`, and the port in the last 32 bits
    queue: BinaryHeap<Reverse<u64>>,
    since: Time,
    until: Time,
}

impl DuePorts {
    pub fn new(ports: usize) -> DuePorts {
        DuePorts {
            dues: vec![Time::MAX; ports].into(),
            waiting: PortSet::new(ports),
            queue: BinaryHeap::new(),
            since: Time::ZERO,
            until: Time::ZERO,
        }
    }

    #[inline(always)]
    pub fn due(&self, port: u32) -> Time {
        self.dues[port as usize]
    }

    #[inline(always)]
    pub fn set(&mut self, port: u32, due: Time) {
        self.dues[port as usize] = due;
        self.waiting.set(port, due < Time::MAX);
    }

    /// `run_without_messages` leaves `port` out until it is put back
    #[inline(always)]
    pub fn take(&mut self, port: u32) {
        self.waiting.remove(port);
    }

    #[inline(always)]
    pub fn put_back(&mut self, port: u32) {
        self.set(port, self.due(port));
    }

    /// runs each port that is due in the visit, but for those with messages. returns when the first
    /// of them is after that
    #[inline(always)]
    pub fn run_without_messages<M: Copy, I>(
        &mut self,
        inbox: &mut Inbox<'_, M, I>,
        mut run: impl FnMut(u32, &mut Group<'_, M>) -> Time,
    ) -> Time {
        let until = inbox.until();
        let mut first = Time::MAX;
        for word in 0..self.waiting.words() {
            for bit in ones(self.waiting.word(word) & !inbox.with_messages(word)) {
                let port = word as u32 * u64::BITS + bit as u32;
                let mut due = self.due(port);
                if due <= until {
                    due = run(port, &mut inbox.empty_group());
                    self.set(port, due);
                }
                first = first.min(due);
            }
        }
        first
    }

    /// a visit in order of time begins, or goes on in it. each port says by `due` when it is
    pub fn begin(&mut self, (since, until): (Time, Time), due: impl Fn(u32) -> Time) {
        (self.since, self.until) = (since, until);
        self.queue.clear();
        let ports = self.waiting.iter().map(|port| (due(port), port));
        let ports = ports.filter(|(due, _)| *due <= until);
        self.queue
            .extend(ports.map(|(due, port)| DuePorts::key(due.since(since), port)));
    }

    /// no visit takes 2^32 ps
    #[inline(always)]
    fn key(after: Duration, port: u32) -> Reverse<u64> {
        Reverse(after.as_ps() << u32::BITS | u64::from(port))
    }

    /// `port` is due at `time`, in a visit in order of time
    #[inline(always)]
    pub fn push(&mut self, time: Time, port: u32) {
        self.waiting.insert(port);
        if time <= self.until {
            self.queue.push(DuePorts::key(time.since(self.since), port));
        }
    }

    /// when the first is due in this visit
    #[inline(always)]
    pub fn next(&self) -> Time {
        self.first().0
    }

    /// that, and its number
    #[inline(always)]
    pub fn first(&self) -> (Time, u32) {
        let due = |first: &Reverse<u64>| {
            let time = self.since + Duration::from_ps(first.0 >> u32::BITS);
            (time, first.0 as u32)
        };
        self.queue.peek().map_or((Time::MAX, NO_PORT), due)
    }

    /// takes it. a port may have said the same several times
    #[inline(always)]
    pub fn pop(&mut self) -> u32 {
        let Some(first) = self.queue.pop() else {
            return NO_PORT;
        };
        while self.queue.peek() == Some(&first) {
            self.queue.pop();
        }
        first.0 as u32
    }

    /// when the first port is due after the visit
    pub fn end(&mut self, due: impl Fn(u32) -> Time) -> Time {
        let dues = &mut self.dues;
        self.waiting.first_due(|port| {
            let due = due(port);
            dues[port as usize] = due;
            due
        })
    }
}
