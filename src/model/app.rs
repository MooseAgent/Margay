//! what runs above the transport at a host: it starts flows and hears of their end

use super::checks::{check_range, check_span};
use super::directory::{Destination, HostId, OcsId, Source};
use super::host::Flow;
use super::packet::Connections;
use super::psn::PsnSet;
use crate::kernel::{Duration, Time};
use std::convert::Infallible;
use std::hash::Hash;

/// a flow that has arrived in full, as the application at its receiver hears of it. it may get a
/// field: make one with `ReceivedFlow::new`
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub struct ReceivedFlow {
    pub src: HostId,
    /// `Flow::id` and `Flow::tag` at its sender
    pub id: u32,
    pub tag: u64,
}

impl ReceivedFlow {
    pub const fn new(src: HostId, id: u32, tag: u64) -> ReceivedFlow {
        ReceivedFlow { src, id, tag }
    }
}

/// what runs above the transport of a host, in a network whose programs send messages `M`. one that
/// has nothing to do with them is written for all `M`
#[diagnostic::on_unimplemented(
    message = "`{Self}` is no application for a network with messages `{M}`",
    note = "an application that has nothing to do with messages is `impl<M> Application<M> for ...`"
)]
pub trait Application<M = Infallible>: Sized {
    type Timer: Hash + Clone;
    /// what `Network::start` gives it
    type Input: Hash + Clone;
    type Record;

    /// `link_changed` is called. without that a link that comes up is no event
    const HANDLES_LINK_CHANGED: bool = true;

    fn input<H: Host<Self, M>>(&mut self, input: Self::Input, host: &mut H);
    fn timer<H: Host<Self, M>>(&mut self, timer: Self::Timer, host: &mut H);
    /// the transport is done with `flow`, which this application started: the last byte is
    /// acknowledged, or it has left if the transport has no acknowledgements (Homa, open loop)
    fn sent<H: Host<Self, M>>(&mut self, _flow: Flow, _host: &mut H) {}
    /// a flow has arrived in full. nothing tells its sender so but the ACK, one way later
    fn received<H: Host<Self, M>>(&mut self, _arrival: ReceivedFlow, _host: &mut H) {}
    /// a message for this host, which the transport has passed on
    fn message<H: Host<Self, M>>(&mut self, _from: Source, _message: M, _host: &mut H) {}
    /// an outage of the link of `port` has begun, during another perhaps, or the link is up again:
    /// `Host::is_up` says which. so a host on an optical circuit switch hears of its circuits, if
    /// loss of signal is detected there
    fn link_changed<H: Host<Self, M>>(&mut self, _port: u32, _host: &mut H) {}
}

/// a host as its application sees it: what the application may do during one call
pub trait Host<A: Application<M>, M = Infallible> {
    fn now(&self) -> Time;
    fn id(&self) -> HostId;
    /// the link of `port` is up, for what the host sends
    fn is_up(&self, port: u32) -> bool;
    /// hands `flow` to the transport
    fn start(&mut self, flow: Flow);
    /// a packet of `bytes` with `message`. it can be lost, and nothing sends it again
    fn send_message(&mut self, to: impl Into<Destination>, class: u8, bytes: u32, message: M);
    /// a command to an optical circuit switch: a packet as a message is, of class 0
    fn connect(&mut self, ocs: OcsId, connections: Connections);
    fn timer(&mut self, delay: Duration, timer: A::Timer);
    fn record(&mut self, record: impl Fn() -> A::Record);
}

/// no application: the host starts each flow it is given, whatever became of the others
impl<M> Application<M> for () {
    type Timer = Infallible;
    type Input = Flow;
    type Record = Infallible;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<(), M>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }

    fn timer<H: Host<(), M>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }
}

/// one member of a ring all-reduce (Patarasuk and Yuan, 2009). in each step it sends a chunk to
/// `next`: its own in step 0, and then the one that came from `prev` in the step before. a step
/// ends when the chunk for it has arrived, and all before that. chunks are the flows with the
/// numbers of the steps
#[derive(Clone, Debug)]
pub struct RingAllReduce {
    prev: HostId,
    next: HostId,
    /// payload bytes sent per step
    chunk: u64,
    /// 2 (n - 1) for an all-reduce over n members
    steps: u32,
    compute: Duration,
    window: u32,
    /// the step in progress
    step: u32,
    acknowledged: PsnSet,
    arrived: PsnSet,
    start: Option<Time>,
    computing: bool,
}

/// written by a member when its last step ends. what it sent in that may still be on its way
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Completion {
    pub steps: u32,
    /// from the start to the end of the last step
    pub cct: Duration,
}

impl RingAllReduce {
    /// `compute`: from the end of a step to the start of the next, to reduce a chunk
    #[track_caller]
    pub fn new(
        [prev, next]: [HostId; 2],
        chunk: u64,
        steps: u32,
        compute: Duration,
    ) -> RingAllReduce {
        check_range("chunk", chunk, 1..=u64::MAX);
        check_range("steps", steps, 1..=u32::MAX);
        check_span("compute", compute);
        RingAllReduce {
            prev,
            next,
            chunk,
            steps,
            compute,
            window: u32::MAX,
            step: 0,
            acknowledged: PsnSet::default(),
            arrived: PsnSet::default(),
            start: None,
            computing: false,
        }
    }

    /// a step that another follows also has to wait until fewer than `chunks` are on their way to
    /// `next`: `Application::sent` has not come for them, or for one before them. a program that
    /// waits for its own send in every step has room for 1. NCCL has room for 2: a chunk of an
    /// all-reduce takes 4 of its 8 buffers (`NCCL_STEPS`)
    #[track_caller]
    pub fn window(mut self, chunks: u32) -> RingAllReduce {
        check_range("chunks", chunks, 1..=u32::MAX);
        self.window = chunks;
        self
    }

    /// steps ended so far
    pub fn step(&self) -> u32 {
        self.step
    }

    fn send<M, H: Host<RingAllReduce, M>>(&mut self, host: &mut H) {
        host.start(Flow::new(self.next, self.step, self.chunk));
    }

    fn can_end(&self) -> bool {
        let on_the_way = self.step + 1 - self.acknowledged.next() as u32;
        let is_last = self.step + 1 == self.steps;
        self.arrived.next() > self.step.into() && (is_last || on_the_way < self.window)
    }

    /// ends all steps that can end now
    fn advance<M, H: Host<RingAllReduce, M>>(&mut self, host: &mut H) {
        let Some(start) = self.start else {
            return;
        };
        while !self.computing && self.step < self.steps && self.can_end() {
            self.step += 1;
            if self.step == self.steps {
                let (steps, cct) = (self.steps, host.now() - start);
                host.record(|| Completion { steps, cct });
            } else if self.compute > Duration::ZERO {
                self.computing = true;
                host.timer(self.compute, ());
            } else {
                self.send(host);
            }
        }
    }
}

impl<M> Application<M> for RingAllReduce {
    type Timer = ();
    type Input = ();
    type Record = Completion;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<RingAllReduce, M>>(&mut self, (): (), host: &mut H) {
        if self.start.is_none() && self.steps > 0 {
            self.start = Some(host.now());
            self.send(host);
            self.advance(host);
        }
    }

    fn timer<H: Host<RingAllReduce, M>>(&mut self, (): (), host: &mut H) {
        self.computing = false;
        self.send(host);
        self.advance(host);
    }

    fn sent<H: Host<RingAllReduce, M>>(&mut self, flow: Flow, host: &mut H) {
        self.acknowledged.insert(flow.id);
        self.advance(host);
    }

    fn received<H: Host<RingAllReduce, M>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        let ReceivedFlow { src, id, .. } = flow;
        if src == self.prev {
            self.arrived.insert(id);
            self.advance(host);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Random;
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    /// what a member did in one call
    struct Desk {
        now: Time,
        flows: Vec<u32>,
        timers: Vec<Duration>,
        done: Option<Completion>,
    }

    impl Host<RingAllReduce> for Desk {
        fn now(&self) -> Time {
            self.now
        }
        fn id(&self) -> HostId {
            unreachable!("a member knows its neighbors alone")
        }
        fn is_up(&self, _: u32) -> bool {
            true
        }
        fn start(&mut self, flow: Flow) {
            self.flows.push(flow.id);
        }
        fn send_message(&mut self, _: impl Into<Destination>, _: u8, _: u32, m: Infallible) {
            match m {}
        }
        fn connect(&mut self, _: OcsId, _: Connections) {
            unreachable!("a member has no circuit switch")
        }
        fn timer(&mut self, delay: Duration, (): ()) {
            self.timers.push(delay);
        }
        fn record(&mut self, record: impl Fn() -> Completion) {
            assert!(self.done.replace(record()).is_none());
        }
    }

    #[derive(PartialEq, Eq, PartialOrd, Ord)]
    enum What {
        Start,
        Compute,
        Arrived(u32),
        Acknowledged(u32),
    }

    /// a ring in which chunk `step` of member `m` takes `ways[m][step].0` to the next member
    /// and its ACK `.1` back. returns how long each member takes
    fn runs(members: &mut [RingAllReduce], starts: &[u64], ways: &[Vec<(u64, u64)>]) -> Vec<u64> {
        let count = members.len();
        let mut events: BinaryHeap<_> = (0..)
            .zip(starts)
            .map(|(member, start)| Reverse((*start, member, What::Start)))
            .collect();
        let mut took = vec![0; count];
        while let Some(Reverse((now, at, what))) = events.pop() {
            let mut desk = Desk {
                now: Time::from_ps(now),
                flows: Vec::new(),
                timers: Vec::new(),
                done: None,
            };
            let (member, before) = (&mut members[at], HostId(((at + count - 1) % count) as u32));
            let flow = |id| Flow::new(HostId(0), id, 1);
            match what {
                What::Start => member.input((), &mut desk),
                What::Compute => member.timer((), &mut desk),
                What::Arrived(id) => member.received(ReceivedFlow::new(before, id, 0), &mut desk),
                What::Acknowledged(id) => member.sent(flow(id), &mut desk),
            }
            for id in desk.flows {
                let (there, back) = ways[at][id as usize];
                let arrived = (now + there, (at + 1) % count, What::Arrived(id));
                let acknowledged = (now + there + back, at, What::Acknowledged(id));
                events.extend([arrived, acknowledged].map(Reverse));
            }
            let computed = desk
                .timers
                .iter()
                .map(|delay| Reverse((now + delay.as_ps(), at, What::Compute)));
            events.extend(computed);
            if let Some(done) = desk.done {
                took[at] = done.cct.as_ps();
            }
        }
        took
    }

    /// the same by recurrence over the steps
    fn takes((window, compute): (u32, u64), starts: &[u64], ways: &[Vec<(u64, u64)>]) -> Vec<u64> {
        let (count, steps) = (starts.len(), ways[0].len());
        let mut sent = starts.to_vec();
        // when all chunks up to that of a step are at a member, and acknowledged to it
        let (mut here, mut free) = (vec![0; count], vec![vec![0]; count]);
        let mut ended = sent.clone();
        for step in 0..steps {
            for at in 0..count {
                let (there, back) = ways[at][step];
                let next = (at + 1) % count;
                here[next] = (sent[at] + there).max(here[next]);
                let last = free[at][step];
                free[at].push(last.max(sent[at] + there + back));
            }
            for at in 0..count {
                // the ACK of the chunk `window` steps before the next one, if there is one
                let next = [0, step as u64 + 2][usize::from(step + 1 < steps)];
                let needed = next.saturating_sub(window.into());
                ended[at] = sent[at].max(here[at]).max(free[at][needed as usize]);
                sent[at] = ended[at] + compute;
            }
        }
        let took = ended.iter().zip(starts);
        took.map(|(ended, start)| ended - start).collect()
    }

    #[test]
    fn a_ring_is_as_fast_as_what_its_steps_wait_for() {
        for seed in 0..400 {
            let mut random = Random::new(seed, 0, 0);
            let mut below = |most| random.below(most);
            let count = 2 + below(6) as u32;
            let steps = 2 * (count - 1);
            let window = [1, 2, 3, 8, u32::MAX][below(5) as usize];
            let compute = below(3) * 70;
            let starts: Vec<u64> = (0..count).map(|_| below(500)).collect();
            // so different that chunks and ACKs overtake each other
            let way = |below: &mut dyn FnMut(u64) -> u64| (1 + below(400), 1 + below(400));
            let ways: Vec<Vec<_>> = (0..count)
                .map(|_| (0..steps).map(|_| way(&mut below)).collect())
                .collect();
            let member = |at| {
                let ends = [at + count - 1, at + 1].map(|end| HostId(end % count));
                RingAllReduce::new(ends, 1, steps, Duration::from_ps(compute)).window(window)
            };
            let mut members: Vec<_> = (0..count).map(member).collect();
            let took = runs(&mut members, &starts, &ways);
            assert_eq!(
                took,
                takes((window, compute), &starts, &ways),
                "seed {seed}"
            );
        }
    }

    /// a host may get other flows than those of the ring
    #[test]
    fn a_flow_from_elsewhere_is_no_chunk() {
        let mut member = RingAllReduce::new([HostId(1), HostId(2)], 1, 4, Duration::ZERO);
        let mut desk = Desk {
            now: Time::ZERO,
            flows: Vec::new(),
            timers: Vec::new(),
            done: None,
        };
        member.input((), &mut desk);
        member.received(ReceivedFlow::new(HostId(3), 0, 0), &mut desk);
        assert_eq!((member.step(), &desk.flows[..]), (0, &[0][..]));
        member.received(ReceivedFlow::new(HostId(1), 0, 0), &mut desk);
        assert_eq!((member.step(), &desk.flows[..]), (1, &[0, 1][..]));
    }
}
