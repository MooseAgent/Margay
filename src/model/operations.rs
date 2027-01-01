//! an application made of operations that wait for each other: what a collective, a training step or
//! a request to storage is at one host

mod goal;

use super::app::{Application, Host, ReceivedFlow};
use super::checks::{check_range, check_span};
use super::directory::HostId;
use super::host::Flow;
use crate::kernel::{Duration, Time};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

/// what a host computes, sends and receives, and what each of that requires. its input `()` starts
/// it, and it records the end of every operation
#[derive(Clone, Default, Debug)]
pub struct OperationGraph {
    plan: Arc<Plan>,
    /// until it runs: `Plan::kinds` by message
    kinds: BTreeMap<(Way, HostId, u32), u32>,
    run: Run,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Way {
    To,
    From,
}

/// an operation, by the order in which a graph got it
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
pub struct OperationId(pub u32);

/// what does not change as it runs
#[derive(Clone, Default, Debug)]
struct Plan {
    operations: Vec<Operation>,
    edges: Vec<Edge>,
    /// how many kinds of messages there are: to or from which host, and with which tag
    kinds: u32,
    overhead: Duration,
    eager: u64,
}

#[derive(Clone, Copy, Debug)]
struct Operation {
    what: What,
    cpu: u8,
    port: Option<u8>,
    /// how many others have to come first
    requires: u32,
    /// the last of its edges. each names the next, and the last the first
    last: Option<u32>,
}

#[derive(Clone, Copy, Debug)]
enum What {
    Compute(Duration),
    Send {
        to: HostId,
        bytes: u64,
        message: Message,
    },
    Receive {
        from: HostId,
        message: Message,
    },
}

#[derive(Clone, Copy, Debug)]
struct Message {
    tag: u32,
    kind: u32,
}

/// `to` waits for an operation, or for its start alone
#[derive(Clone, Copy, Debug)]
struct Edge {
    to: OperationId,
    at_start: bool,
    next: u32,
}

/// where a graph stands
#[derive(Clone, Default, Debug)]
struct Run {
    /// by operation, how many others it waits for
    waits: Vec<u32>,
    /// operations that have not ended
    left: u32,
    /// by CPU, when it is free
    cpus: Vec<Time>,
    /// by `Flow::id`
    sends: Vec<OperationId>,
    /// of each of `Plan::kinds`, the sends or the receives that have started
    started: Vec<u32>,
    /// by sender and `Flow::tag`: the receive that waits for a message, or none where the message
    /// waits for its receive
    messages: BTreeMap<(HostId, u64), Option<OperationId>>,
    /// all that happens now
    now: VecDeque<Moment>,
}

/// in the course of an operation
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
#[non_exhaustive]
pub enum Moment {
    /// what it requires is there
    Ready(OperationId),
    /// its CPU is free
    Start(OperationId),
    /// a send leaves its CPU
    Leave(OperationId),
    End(OperationId),
}

impl OperationGraph {
    pub fn new() -> OperationGraph {
        OperationGraph::default()
    }

    /// the time that a send or a receive takes its CPU, `o` in LogP. none by default
    #[track_caller]
    pub fn overhead(mut self, overhead: Duration) -> OperationGraph {
        check_span("overhead", overhead);
        self.plan().overhead = overhead;
        self
    }

    /// a send of up to `bytes` ends as it leaves its CPU, which has kept a copy. a larger one ends
    /// at `Application::sent`, and by default every one does
    pub fn eager(mut self, bytes: u64) -> OperationGraph {
        self.plan().eager = bytes;
        self
    }

    /// takes a CPU for `duration`
    #[track_caller]
    pub fn compute(&mut self, duration: Duration) -> OperationId {
        check_span("duration", duration);
        self.add(What::Compute(duration))
    }

    /// a flow
    #[track_caller]
    pub fn send(&mut self, to: HostId, bytes: u64, tag: u32) -> OperationId {
        check_range("bytes", bytes, 1..=u64::MAX);
        let message = self.message((Way::To, to, tag));
        self.add(What::Send { to, bytes, message })
    }

    /// ends when its message is there. of those with one tag, the first receive from a host to start
    /// is for the first send of that host to start, the second for the second, and so on, as in MPI
    pub fn receive(&mut self, from: HostId, tag: u32) -> OperationId {
        let message = self.message((Way::From, from, tag));
        self.add(What::Receive { from, message })
    }

    /// `later` starts after the end of `earlier`
    pub fn requires(&mut self, later: OperationId, earlier: OperationId) {
        self.connect(later, earlier, false);
    }

    /// `later` starts after the start of `earlier`
    pub fn requires_start(&mut self, later: OperationId, earlier: OperationId) {
        self.connect(later, earlier, true);
    }

    /// any `count` of those that `operation` requires so far are enough
    #[track_caller]
    pub fn requires_any(&mut self, operation: OperationId, count: u32) {
        let operation = self.operation(operation);
        check_range("count", count, 0..=operation.requires);
        operation.requires = count;
    }

    /// what is on one CPU goes one after the other, in the order in which it was ready. it may stand
    /// for a stream of a GPU as well. 0 by default
    pub fn on_cpu(&mut self, operation: OperationId, cpu: u8) {
        self.operation(operation).cpu = cpu;
    }

    /// `Flow::port` of a send
    pub fn at_port(&mut self, operation: OperationId, port: u8) {
        self.operation(operation).port = Some(port);
    }

    /// operations that have not ended
    pub fn unfinished(&self) -> u32 {
        match self.run.waits.is_empty() {
            true => self.plan.operations.len() as u32,
            false => self.run.left,
        }
    }

    fn message(&mut self, message: (Way, HostId, u32)) -> Message {
        let next = self.kinds.len() as u32;
        let kind = *self.kinds.entry(message).or_insert(next);
        self.plan().kinds = self.kinds.len() as u32;
        let (.., tag) = message;
        Message { tag, kind }
    }

    fn plan(&mut self) -> &mut Plan {
        assert!(self.run.waits.is_empty(), "it runs");
        Arc::make_mut(&mut self.plan)
    }

    fn operation(&mut self, OperationId(number): OperationId) -> &mut Operation {
        &mut self.plan().operations[number as usize]
    }

    fn add(&mut self, what: What) -> OperationId {
        let operations = &mut self.plan().operations;
        let number = u32::try_from(operations.len()).expect("2^32 operations at most");
        operations.push(Operation {
            what,
            cpu: 0,
            port: None,
            requires: 0,
            last: None,
        });
        OperationId(number)
    }

    fn connect(&mut self, later: OperationId, earlier: OperationId, at_start: bool) {
        self.operation(later).requires += 1;
        let Plan {
            operations, edges, ..
        } = self.plan();
        let number = u32::try_from(edges.len()).expect("2^32 edges at most");
        let next = match operations[earlier.0 as usize].last.replace(number) {
            Some(last) => std::mem::replace(&mut edges[last as usize].next, number),
            None => number,
        };
        edges.push(Edge {
            to: later,
            at_start,
            next,
        });
    }
}

impl Plan {
    fn at(&self, OperationId(number): OperationId) -> Operation {
        self.operations[number as usize]
    }
}

impl Run {
    fn begin(&mut self, plan: &Plan) {
        let operations = &plan.operations;
        self.waits = operations.iter().map(|it| it.requires).collect();
        self.left = operations.len() as u32;
        let last = operations.iter().map(|it| usize::from(it.cpu)).max();
        self.cpus = vec![Time::ZERO; last.map_or(0, |last| last + 1)];
        self.started = vec![0; plan.kinds as usize];
        let first = (0..).zip(operations).filter(|(_, it)| it.requires == 0);
        (self.now).extend(first.map(|(number, _)| Moment::Ready(OperationId(number))));
    }

    /// all that is to happen now, and what follows from it at once
    fn go<M, H: Host<OperationGraph, M>>(&mut self, plan: &Plan, host: &mut H) {
        while let Some(moment) = self.now.pop_front() {
            match moment {
                Moment::Ready(id) => {
                    let wait = match plan.at(id).what {
                        What::Compute(duration) => self.take_cpu(plan.at(id).cpu, duration, host),
                        What::Send { .. } => self.take_cpu(plan.at(id).cpu, plan.overhead, host),
                        // it needs none before its message is there
                        What::Receive { .. } => Duration::ZERO,
                    };
                    self.expect(wait, Moment::Start(id), host);
                }
                Moment::Start(id) => {
                    self.follow(plan, id, true);
                    match plan.at(id).what {
                        What::Compute(duration) => self.expect(duration, Moment::End(id), host),
                        What::Send { .. } => self.expect(plan.overhead, Moment::Leave(id), host),
                        What::Receive { from, message } => {
                            let tag = self.tag(message);
                            self.meet(plan, (from, tag), Some(id), host);
                        }
                    }
                }
                Moment::Leave(id) => {
                    let Operation { what, port, .. } = plan.at(id);
                    let What::Send { to, bytes, message } = what else {
                        unreachable!("a send leaves");
                    };
                    let tag = self.tag(message);
                    let flow = Flow::new(to, self.sends.len() as u32, bytes);
                    let port = port.map(u32::from);
                    self.sends.push(id);
                    host.start(Flow { tag, port, ..flow });
                    if bytes <= plan.eager {
                        self.now.push_back(Moment::End(id));
                    }
                }
                Moment::End(id) => {
                    self.left -= 1;
                    host.record(|| id);
                    self.follow(plan, id, false);
                }
            }
        }
    }

    /// `Flow::tag` of the next message of a kind
    fn tag(&mut self, Message { tag, kind }: Message) -> u64 {
        let started = &mut self.started[kind as usize];
        *started += 1;
        u64::from(tag) << 32 | u64::from(*started)
    }

    /// `moment` comes after `wait`
    fn expect<M, H: Host<OperationGraph, M>>(
        &mut self,
        wait: Duration,
        moment: Moment,
        host: &mut H,
    ) {
        match wait {
            Duration::ZERO => self.now.push_back(moment),
            wait => host.timer(wait, moment),
        }
    }

    /// after how long it has the CPU, for `busy`
    fn take_cpu<M, H: Host<OperationGraph, M>>(
        &mut self,
        cpu: u8,
        busy: Duration,
        host: &H,
    ) -> Duration {
        let free = &mut self.cpus[usize::from(cpu)];
        let start = host.now().max(*free);
        *free = start + busy;
        start - host.now()
    }

    /// a message is there, or a receive that waits for it: with the second of the two it goes on
    fn meet<M, H: Host<OperationGraph, M>>(
        &mut self,
        plan: &Plan,
        message: (HostId, u64),
        receive: Option<OperationId>,
        host: &mut H,
    ) {
        let Some(other) = self.messages.remove(&message) else {
            self.messages.insert(message, receive);
            return;
        };
        if let Some(id) = receive.or(other) {
            let wait = self.take_cpu(plan.at(id).cpu, plan.overhead, host);
            self.expect(wait + plan.overhead, Moment::End(id), host);
        }
    }

    /// `id` has started or ended: those that waited for that alone are ready
    fn follow(&mut self, plan: &Plan, id: OperationId, at_start: bool) {
        let Some(last) = plan.at(id).last else {
            return;
        };
        let mut at = last;
        loop {
            at = plan.edges[at as usize].next;
            let edge = plan.edges[at as usize];
            let waits = &mut self.waits[edge.to.0 as usize];
            // 0: enough of the others have come
            if edge.at_start == at_start && *waits > 0 {
                *waits -= 1;
                if *waits == 0 {
                    self.now.push_back(Moment::Ready(edge.to));
                }
            }
            if at == last {
                return;
            }
        }
    }
}

impl<M> Application<M> for OperationGraph {
    type Timer = Moment;
    type Input = ();
    type Record = OperationId;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<OperationGraph, M>>(&mut self, (): (), host: &mut H) {
        assert!(self.run.waits.is_empty(), "a graph runs once");
        self.kinds = BTreeMap::new();
        self.run.begin(&self.plan);
        self.run.go(&self.plan, host);
    }

    fn timer<H: Host<OperationGraph, M>>(&mut self, moment: Moment, host: &mut H) {
        self.run.now.push_back(moment);
        self.run.go(&self.plan, host);
    }

    fn sent<H: Host<OperationGraph, M>>(&mut self, flow: Flow, host: &mut H) {
        if flow.size > self.plan.eager {
            let id = self.run.sends[flow.id as usize];
            self.run.now.push_back(Moment::End(id));
            self.run.go(&self.plan, host);
        }
    }

    fn received<H: Host<OperationGraph, M>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        self.run.meet(&self.plan, (flow.src, flow.tag), None, host);
        self.run.go(&self.plan, host);
    }
}
