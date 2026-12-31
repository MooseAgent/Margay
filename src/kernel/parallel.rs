//! the run of `Sequential`, fast, on one thread or several. it goes through the nodes in
//! passes (`plan`): a visit gives a node all that it is sure to have for some time, so its
//! state is in the cache for many events, and no queue holds the events of all nodes. threads
//! meet at the beginning of each phase of a pass, and hand over the lists of messages that are
//! due in it

use super::bounds::{Bounds, END};
use super::calendar::Calendar;
use super::checksum::{Checksum, Checksums};
use super::edges::Edges;
use super::error::{InputError, Rule, Violation};
use super::inbox::{Inbox, Order as InOrder};
use super::inputs::{Inputs, instant, meant, own_parts};
use super::mailboxes::{Mail, Mailboxes, NEVER, Visit};
use super::node::{At, Entry, Node, NodeId, Outbox, OutboxOf, Part};
use super::plan::{Plan, plan};
use super::ties::Codes;
use super::time::{Duration, Time};
use super::trace::Sink;
use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

/// gives each node what `Sequential` gives it, in the same order, and has the same trace
pub struct Parallel<N: Node> {
    /// one per domain
    workers: Vec<Worker<N>>,
    threads: usize,
    /// per part: its thread, and its place there. those of a node next to each other
    placement: Arc<[(u32, u32)]>,
    /// per node, its first part
    first: Arc<[u32]>,
    phases: usize,
    step: u64,
    /// the run has done all that was due before this time
    done_before: u64,
    stopped: Option<Violation>,
}

/// the nodes of one thread
struct Worker<N: Node> {
    nodes: Vec<N>,
    /// by place
    states: Vec<PartState<N>>,
    /// the parts of other threads that these send to, by place, where those of this one end:
    /// thread and place there
    remote: Vec<(u32, u32)>,
    out: OutboxOf<N>,
    checksums: Option<Checksums>,
    /// for its memory
    order: InOrder,
    /// the first here
    violation: Option<PartViolation>,
}

/// a violation, with its part
type PartViolation = (u64, Part, Rule);

/// a part, and what a visit needs beside what is to come to it
struct PartState<N: Node> {
    /// which of `Worker::nodes`
    node: u32,
    /// how many edges lead to that
    fan_in: u32,
    at: At,
    /// those not yet given, and the time of the first. `NEVER`: none
    inputs: VecDeque<(u64, N::Input)>,
    input: u64,
}

impl<N: Node> PartState<N> {
    /// later ones after those of the same time
    fn expect(&mut self, time: u64, input: N::Input) {
        let at = self.inputs.partition_point(|(other, _)| *other <= time);
        self.inputs.insert(at, (time, input));
        self.input = time.min(self.input);
    }
}

/// how far a run has come, the same for all threads: the pass to do, none if it is over, and
/// the last time that counts, which is that of the first violation if there is one
#[derive(Clone, Copy)]
struct Progress {
    pass: Option<u64>,
    until: u64,
}

impl Progress {
    /// what follows the reports of all threads
    fn next<N: Node>(self, bounds: Bounds, report: &mut Report<N>) -> Progress {
        let until = (report.violation).map_or(self.until, |(time, ..)| self.until.min(time));
        Progress::new(report.next_pass.take(), until, bounds)
    }

    /// `next_pass`: the first pass with something to do, which may all be later than `until`
    fn new(next_pass: Option<u64>, until: u64, bounds: Bounds) -> Progress {
        let is_due =
            |pass: &u64| pass.checked_sub(1).and_then(|last| bounds.covered(last)) < Some(until);
        Progress {
            pass: next_pass.filter(is_due),
            until,
        }
    }
}

/// what the threads found, up to some pass
struct Report<N: Node> {
    /// the next pass that has a visit
    next_pass: Option<u64>,
    violation: Option<PartViolation>,
    /// of the times that every part has passed
    records: Vec<Entry<N::Record>>,
}

impl<N: Node> Parallel<N> {
    /// a run at time zero, on `threads` threads, one at least
    pub fn new(inputs: Inputs<N>, threads: usize) -> Parallel<N> {
        Parallel::start(inputs, threads, false)
    }

    /// the same run, hashing all that the nodes are given
    pub fn with_checksum(inputs: Inputs<N>, threads: usize) -> Parallel<N> {
        Parallel::start(inputs, threads, true)
    }

    fn start(inputs: Inputs<N>, threads: usize, checksum: bool) -> Parallel<N> {
        let mut sealed = inputs.seal();
        let count = sealed.nodes.len();
        let executors = threads.clamp(1, count.max(1));
        // try: domains for each thread
        #[allow(clippy::disallowed_methods)]
        let each = std::env::var("DOMAINS").map_or(1, |n| n.parse().unwrap());
        let threads = match executors {
            1 => 1,
            _ => (executors * each).clamp(1, count.max(1)),
        };
        let plan = plan(&sealed, threads);
        assert!(
            plan.is_safe(&sealed),
            "with this plan a message can come late"
        );
        let Plan {
            visits,
            phases,
            step,
            ahead,
            placement,
        } = plan;
        let placement: Arc<[(u32, u32)]> = placement.into();
        let last = visits.iter().map(|visit| visit.lag).max().unwrap_or(0);
        let mut by_place: Vec<u32> = (0..placement.len() as u32).collect();
        by_place.sort_unstable_by_key(|part| placement[*part as usize]);
        let mut first = Vec::with_capacity(count);
        first.extend(
            (0..)
                .zip(&sealed.parts)
                .filter_map(|(at, part)| (part.number == 0).then_some(at)),
        );
        let mut nodes: Vec<Option<N>> = sealed.nodes.drain(..).map(Some).collect();
        // by node, once it has one: its place among those of its thread, and where its edges begin
        let mut own: Vec<Option<(u32, u32)>> = vec![None; count];
        let worker = |thread: u32| {
            let (mut edges, mut here, mut states) = (Edges::default(), Vec::new(), Vec::new());
            let is_here = |part: &u32| placement[*part as usize].0 == thread;
            let parts: Vec<u32> = by_place.iter().copied().filter(is_here).collect();
            // those of this thread, and then those of others that they send to
            let (mut known, mut places) = (parts.clone(), BTreeMap::new());
            let mut place = |part: u32| match placement[part as usize] {
                (at, place) if at == thread => place,
                _ => *places.entry(part).or_insert_with(|| {
                    known.push(part);
                    known.len() as u32 - 1
                }),
            };
            for part in &parts {
                let (at, this) = (*part as usize, sealed.parts[*part as usize]);
                let node = this.node.0 as usize;
                let (place, own) = *own[node].get_or_insert_with(|| {
                    here.extend(nodes[node].take());
                    (
                        here.len() as u32 - 1,
                        edges.node(sealed.edges(this.node), &mut place),
                    )
                });
                states.push(PartState {
                    node: place,
                    fan_in: sealed.fan_in[node],
                    at: At {
                        part: this,
                        place: placement[at].1,
                        next: sealed.next(*part).map(|next| placement[next as usize].1),
                        edges: own,
                    },
                    inputs: VecDeque::new(),
                    input: NEVER,
                });
            }
            let order = known.iter().map(|part| visits[*part as usize]);
            let calendar = Calendar::new((step, last), phases, order.collect());
            let ahead: Vec<u64> = known.iter().map(|part| ahead[*part as usize]).collect();
            let mailboxes = Mailboxes::new(parts.len() as u32, calendar, &ahead);
            let remote = known[parts.len()..].iter();
            Worker {
                nodes: here,
                checksums: checksum.then(|| Checksums::new(states.len())),
                states,
                remote: remote.map(|part| placement[*part as usize]).collect(),
                out: Outbox::new(edges, mailboxes, None),
                order: InOrder::default(),
                violation: None,
            }
        };
        let mut workers: Vec<Worker<N>> = (0..threads as u32).map(worker).collect();
        for (time, part, input) in sealed.events {
            let (thread, place) = placement[part as usize];
            let worker = &mut workers[thread as usize];
            worker.out.mailboxes.expect_input(place, time);
            worker.states[place as usize].expect(time, input);
        }
        Parallel {
            workers,
            threads: executors,
            placement,
            first: first.into(),
            phases,
            step,
            done_before: 0,
            stopped: None,
        }
    }

    /// one more input, later than all that has happened. the same as if it had been given at
    /// the start, after the others of its node at that time.
    ///
    /// a fabric is brought up to 10 us once, and copied for what follows:
    /// ```
    /// use margay::kernel::{Duration, Parallel, Time};
    /// use margay::model::presets::ieee_802_3dj_2026::ethernet;
    /// use margay::model::open_loop::{Config, OpenLoop};
    /// use margay::model::{Flow, Input, Network, Queue, cable};
    ///
    /// let mut network = Network::new(1);
    /// let switch = network.switch(Duration::from_ns(250));
    /// let queues = [Queue::new(1 << 24)];
    /// let hosts = [(); 3].map(|()| {
    ///     let nic = OpenLoop::new(Config { mss: 4_096, header: 64, class: 0, spray: false });
    ///     let link = ethernet(800, cable(2));
    ///     network.host(switch, link, (&queues, &queues), nic, ()).unwrap()
    /// });
    /// let flow = |id| Flow::new(hosts[0], id, 4_000_000);
    /// network.start(Time::ZERO, hosts[1], flow(1)).unwrap();
    /// let (inputs, nodes) = network.build().unwrap();
    /// let mut alone = Parallel::new(inputs, 1);
    /// let now = Time::ZERO + Duration::from_us(10);
    /// alone.run(now, &mut ()).unwrap();
    ///
    /// let mut both = alone.clone();
    /// let node = nodes.hosts[hosts[2].0 as usize];
    /// both.event(now + Duration::from_ns(1), node, Input::App(flow(2))).unwrap();
    /// alone.run(Time::MAX, &mut ()).unwrap();
    /// both.run(Time::MAX, &mut ()).unwrap();
    /// assert!(both.now() > alone.now());
    /// ```
    pub fn event(&mut self, time: Time, node: NodeId, input: N::Input) -> Result<(), InputError> {
        let parts = own_parts(&self.first, self.placement.len(), node)?;
        let parts = meant(parts, node, self.node(node).part(&input))?;
        if self.events() > 0 && time <= self.now() {
            return Err(InputError::Past(time));
        }
        let time = instant(time)?;
        for part in parts {
            let (thread, place) = self.placement[part];
            if self.workers[thread as usize]
                .out
                .mailboxes
                .is_early(place, time)
            {
                self.rebuild(time);
            }
            let worker = &mut self.workers[thread as usize];
            worker.states[place as usize].expect(time, input.clone());
            worker.out.mailboxes.expect_input(place, time);
        }
        self.done_before = self.done_before.min(time);
        Ok(())
    }

    /// the passes of all threads begin with that of `first` again
    fn rebuild(&mut self, first: u64) {
        for worker in &mut self.workers {
            worker.out.mailboxes.rebuild(first, &mut worker.out.edges);
        }
    }

    /// time of the last event
    pub fn now(&self) -> Time {
        let latest = self.workers.iter().map(|worker| worker.out.last).max();
        Time::from_ps(latest.unwrap_or(0))
    }

    /// time of the next event
    pub fn next_event(&self) -> Option<Time> {
        let least = self.workers.iter().filter_map(Worker::next_time).min();
        least.map(Time::from_ps)
    }

    /// inputs and messages that nodes were given, and what they did beside that
    pub fn events(&self) -> u64 {
        self.workers.iter().map(|worker| worker.out.events).sum()
    }

    pub fn node(&self, id: NodeId) -> &N {
        let (thread, place) = self.placement[self.first[id.0 as usize] as usize];
        let worker = &self.workers[thread as usize];
        &worker.nodes[worker.states[place as usize].node as usize]
    }

    /// in the order added
    pub fn nodes(&self) -> impl Iterator<Item = &N> {
        (0..self.first.len() as u32).map(|id| self.node(NodeId(id)))
    }

    /// `None` unless made by `with_checksum`
    pub fn checksum(&self) -> Option<Checksum> {
        let chain = |(thread, place): &(u32, u32)| {
            let checksums = self.workers[*thread as usize].checksums.as_ref()?;
            Some(checksums.chains()[*place as usize])
        };
        let chains = self
            .placement
            .iter()
            .map(chain)
            .collect::<Option<Vec<u64>>>()?;
        self.workers[0].checksums.as_ref()?;
        Some(Checksums::total(chains))
    }

    pub fn threads(&self) -> usize {
        self.threads
    }

    /// parts of a pass. threads meet at the beginning of each
    pub fn phases(&self) -> usize {
        self.phases
    }

    /// the simulated time that a pass takes every part further
    pub fn lookahead(&self) -> Duration {
        Duration::from_ps(self.step)
    }
}

impl<N: Node> Parallel<N>
where
    N: Send,
    N::Message: Send,
    N::Body: Send,
    N::Input: Send,
    N::Record: Send,
{
    /// does all that is due up to and including `until`
    pub fn run(&mut self, until: Time, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        if let Some(violation) = self.stopped {
            return Err(violation);
        }
        let until = until.as_ps().min(END - 1);
        if until < self.done_before {
            return Ok(());
        }
        let done_before = std::mem::replace(&mut self.done_before, until + 1);
        let mut next_pass = None;
        for worker in &mut self.workers {
            let out = &mut worker.out;
            out.recording = sink.keeps();
            let pass = out.mailboxes.resume(done_before);
            next_pass = next_pass.into_iter().chain(pass).min();
        }
        let progress = Progress::new(
            next_pass,
            until,
            self.workers[0].out.mailboxes.calendar.bounds,
        );
        if progress.pass.is_none() {
            return Ok(());
        }
        let mut report = Report::new();
        match &mut self.workers[..] {
            [worker] => worker.run_alone(progress, self.phases, &mut report, sink),
            workers => run_threads(
                workers,
                self.threads,
                progress,
                self.phases,
                &mut report,
                sink,
            ),
        }
        let mut first = None;
        for worker in &mut self.workers {
            report.records.append(&mut worker.out.records);
            let least = worker.out.mailboxes.suspend(&mut worker.out.bodies);
            first = first.into_iter().chain(least).min();
        }
        if let Some(first) = first {
            self.rebuild(first);
        }
        report.write(sink);
        self.stopped = report.violation.map(|(time, part, rule)| Violation {
            time: Time::from_ps(time),
            node: part.node,
            rule,
        });
        self.stopped.map_or(Ok(()), Err)
    }
}

/// a copy goes on as the run would
impl<N: Node + Clone> Clone for Parallel<N>
where
    N::Body: Clone,
    N::Input: Clone,
{
    fn clone(&self) -> Parallel<N> {
        let state = |state: &PartState<N>| PartState {
            inputs: state.inputs.clone(),
            ..*state
        };
        let worker = |worker: &Worker<N>| Worker {
            nodes: worker.nodes.clone(),
            states: worker.states.iter().map(state).collect(),
            remote: worker.remote.clone(),
            out: worker.out.copy(),
            checksums: worker.checksums.clone(),
            order: InOrder::default(),
            violation: worker.violation,
        };
        Parallel {
            threads: self.threads,
            workers: self.workers.iter().map(worker).collect(),
            placement: self.placement.clone(),
            first: self.first.clone(),
            phases: self.phases,
            step: self.step,
            done_before: self.done_before,
            stopped: self.stopped,
        }
    }
}

impl<N: Node> Worker<N> {
    fn next_time(&self) -> Option<u64> {
        self.out.mailboxes.next_time()
    }

    /// every node on this thread
    fn run_alone(
        &mut self,
        mut progress: Progress,
        phases: usize,
        report: &mut Report<N>,
        sink: &mut impl Sink<N::Record>,
    ) {
        let mut clocks = Clocks::new();
        while let Some(pass) = progress.pass {
            clocks.passes += 1;
            self.out.mailboxes.begin_pass(pass);
            for phase in 0..phases as u32 {
                self.visit_all(phase, progress.until);
                clocks.work[(phase as usize).min(7)] += clocks.lap();
            }
            self.report(pass + 1, report);
            progress = progress.next(self.out.mailboxes.calendar.bounds, report);
            report.write(sink);
        }
        clocks.print(0, phases);
    }

    /// hands over what other threads need for this phase. `mail`: empty, one for each of them
    fn post(
        &mut self,
        (round, phase): (usize, u32),
        thread: usize,
        shared: &Shared<'_, N>,
        mail: &mut [MailOf<N>],
    ) {
        let mut from = 0;
        let Outbox {
            mailboxes, bodies, ..
        } = &mut self.out;
        while let Some(place) = mailboxes.next_remote(phase, from) {
            from = place + 1;
            let (to, there) = self.remote[place as usize - self.states.len()];
            mailboxes.hand_over((place, there), &mut mail[to as usize], bodies);
        }
        for (to, mail) in mail.iter_mut().enumerate() {
            // what is there has been read, and leaves its memory
            std::mem::swap(mail, &mut lock(shared.mail(round, (thread, to))));
        }
    }

    /// takes in what other threads have posted for this one
    fn collect(&mut self, round: usize, thread: usize, shared: &Shared<'_, N>) {
        let Outbox {
            mailboxes, bodies, ..
        } = &mut self.out;
        for from in 0..shared.domains {
            mailboxes.take_over(&mut lock(shared.mail(round, (from, thread))), bodies);
        }
    }

    fn visit_all(&mut self, phase: u32, until: u64) {
        let mut from = 0;
        while let Some(place) = self.out.mailboxes.calendar.next_place(phase, from) {
            from = place + 1;
            self.visit(place, until);
        }
    }

    /// has a part do all that is due in the pass in progress, up to and including `until`
    #[inline(always)]
    fn visit(&mut self, place: u32, until: u64) {
        let Worker {
            nodes,
            states,
            out,
            checksums,
            order,
            violation,
            ..
        } = self;
        let at = place as usize;
        let state = &mut states[at];
        let Some(visit) = out.mailboxes.begin_visit(place, until, &mut out.bodies) else {
            return;
        };
        let Visit {
            times: (from, limit),
            base,
            mut list,
        } = visit;
        let given = (base, list.items_mut(), state.fan_in);
        let (part, times, inputs) = (state.at.part.number, (from, limit), &mut state.inputs);
        let order = (Codes::new(state.fan_in), order);
        let mut inbox = Inbox::new(part, times, (inputs, state.input), given, order);
        if let Some(checksums) = checksums {
            inbox.hash(checksums, at, &out.bodies);
        }
        out.begin(from, state.at);
        let next = nodes[state.node as usize].visit(&mut inbox, out).as_ps();
        out.came(inbox.came());
        if let Some((time, rule)) = out.violation.take() {
            *violation = earlier(*violation, Some((time, state.at.part, rule)));
            out.mailboxes.clear_part(place);
            state.inputs.clear();
            state.input = NEVER;
            return;
        }
        assert!(
            inbox.is_empty() && next > limit,
            "a node does all that is due"
        );
        if state.input <= limit {
            state.input = state.inputs.front().map_or(NEVER, |(time, _)| *time);
        }
        out.mailboxes.end_visit(place, next.min(state.input), list);
    }

    /// adds what this thread found in the passes before `pass`, and the first that it has
    /// something to do in from there on
    fn report(&mut self, pass: u64, report: &mut Report<N>) {
        let mailboxes = &self.out.mailboxes;
        let next_pass = mailboxes.next_pass(pass);
        report.next_pass = report.next_pass.into_iter().chain(next_pass).min();
        report.violation = earlier(report.violation, self.violation);
        let bounds = mailboxes.calendar.bounds;
        if let Some(covered) = pass.checked_sub(1).and_then(|last| bounds.covered(last)) {
            let passed = |entry: &mut Entry<N::Record>| entry.0 <= covered;
            (report.records).extend(self.out.records.extract_if(.., passed));
        }
    }
}

/// the one `Sequential` meets first
fn earlier(a: Option<PartViolation>, b: Option<PartViolation>) -> Option<PartViolation> {
    a.into_iter()
        .chain(b)
        .min_by_key(|(time, part, _)| (*time, *part))
}

impl<N: Node> Report<N> {
    fn new() -> Report<N> {
        Report {
            next_pass: None,
            violation: None,
            records: Vec::new(),
        }
    }

    /// hands the records to `sink` in the order of `Sequential`, those before the violation
    fn write(&mut self, sink: &mut impl Sink<N::Record>) {
        // stable: the records of a part are from one thread, those of a lane in order
        self.records
            .sort_by_key(|(time, part, lane, _)| (*time, *part, *lane));
        let end = self.violation.map(|(time, part, _)| (time, part));
        for (time, part, _, record) in self.records.drain(..) {
            if end.is_none_or(|end| (time, part) < end) {
                sink.record(Time::from_ps(time), part.node, record);
            }
        }
    }
}

type MailOf<N> = Mail<<N as Node>::Message, <N as Node>::Body>;

struct Shared<'a, N: Node> {
    domains: usize,
    workers: Vec<Mutex<&'a mut Worker<N>>>,
    /// by domain: the thread that had it last, the last round it was done in, and what it had
    /// to do in the last pass, by phase
    homes: Vec<AtomicUsize>,
    rounds: Vec<AtomicUsize>,
    costs: Vec<Vec<AtomicU64>>,
    steals: AtomicUsize,
    barrier: Barrier,
    /// for rounds with an even number and the others: a thread may post for the next while
    /// another collects
    mail: [Vec<Mutex<MailOf<N>>>; 2],
    /// `Progress`, with `u64::MAX` for none
    pass: AtomicU64,
    until: AtomicU64,
    /// of the passes done by all, and by some
    ready: Mutex<Report<N>>,
    report: Mutex<Report<N>>,
}

impl<N: Node> Shared<'_, N> {
    fn mail(&self, round: usize, (from, to): (usize, usize)) -> &Mutex<MailOf<N>> {
        &self.mail[round % 2][to * self.domains + from]
    }

    /// a thread takes `domain` for this round, unless another has
    fn claim(&self, domain: usize, round: usize) -> bool {
        let last = &self.rounds[domain];
        last.compare_exchange(round - 1, round, Ordering::AcqRel, Ordering::Relaxed)
            .is_ok()
    }

    /// `work` for every domain, by whichever thread comes first. each has its own, and takes
    /// those of others once these are done
    fn each(
        &self,
        thread: usize,
        (round, phase): (usize, usize),
        mut work: impl FnMut(usize, &mut Worker<N>),
    ) {
        let mut run = |domain: usize| {
            let worker = &mut **lock(&self.workers[domain]);
            let before = worker.out.events;
            work(domain, worker);
            self.costs[phase][domain].store(worker.out.events - before, Ordering::Relaxed);
        };
        for domain in 0..self.domains {
            let is_own = self.homes[domain].load(Ordering::Relaxed) == thread;
            if is_own && self.claim(domain, round) {
                run(domain);
            }
        }
        loop {
            let is_left = |domain: &usize| self.rounds[*domain].load(Ordering::Relaxed) < round;
            let cost = |domain: &usize| self.costs[phase][*domain].load(Ordering::Relaxed);
            let Some(domain) = (0..self.domains).filter(is_left).max_by_key(cost) else {
                return;
            };
            if self.claim(domain, round) {
                self.homes[domain].store(thread, Ordering::Relaxed);
                self.steals.fetch_add(1, Ordering::Relaxed);
                run(domain);
            }
        }
    }

    /// one of several threads. they meet at the beginning of each phase. `ready`: called when
    /// all have done a pass
    fn execute(
        &self,
        thread: usize,
        phases: usize,
        bounds: Bounds,
        mut ready: impl FnMut(&mut Report<N>),
        clocks: &mut Clocks,
    ) {
        let _guard = PanicGuard(&self.barrier);
        clocks.lap();
        let mut pass = self.progress().pass.unwrap_or(0);
        let mut round = 1;
        let mut mail: Vec<_> = (0..self.domains).map(|_| Mail::default()).collect();
        let first = |pass, round, mail: &mut [MailOf<N>]| {
            self.each(thread, (round, 0), |domain, worker| {
                worker.out.mailboxes.begin_pass(pass);
                worker.report(pass, &mut lock(&self.report));
                worker.post((round, 0), domain, self, mail);
            });
        };
        first(pass, round, &mut mail);
        clocks.work[0] += clocks.lap();
        loop {
            if !self.barrier.wait(|| self.decide(bounds)) {
                return;
            }
            clocks.wait[0] += clocks.lap();
            if thread == 0 {
                ready(&mut lock(&self.ready));
            }
            let progress = self.progress();
            match progress.pass {
                Some(next) if next == pass => (),
                // nothing is due before, and nobody has posted anything
                Some(next) => {
                    pass = next;
                    round += 1;
                    first(pass, round, &mut mail);
                    clocks.work[0] += clocks.lap();
                    continue;
                }
                // what was posted is for a later run
                None => {
                    round += 1;
                    self.each(thread, (round, 0), |domain, worker| {
                        worker.collect(round - 1, domain, self);
                    });
                    return;
                }
            }
            clocks.passes += 1;
            for phase in 0..phases {
                if phase > 0 {
                    if !self.barrier.wait(|| ()) {
                        return;
                    }
                    clocks.wait[phase.min(7)] += clocks.lap();
                }
                round += 1;
                self.each(thread, (round, phase), |domain, worker| {
                    worker.collect(round - 1, domain, self);
                    worker.visit_all(phase as u32, progress.until);
                    let next = match phase + 1 < phases {
                        true => phase as u32 + 1,
                        false => {
                            worker.out.mailboxes.begin_pass(pass + 1);
                            worker.report(pass + 1, &mut lock(&self.report));
                            0
                        }
                    };
                    worker.post((round, next), domain, self, &mut mail);
                });
                clocks.work[phase.min(7)] += clocks.lap();
            }
            pass += 1;
        }
    }

    fn progress(&self) -> Progress {
        let pass = self.pass.load(Ordering::Relaxed);
        Progress {
            pass: (pass < u64::MAX).then_some(pass),
            until: self.until.load(Ordering::Relaxed),
        }
    }

    /// every thread has reported and waits
    fn decide(&self, bounds: Bounds) {
        let report = &mut *lock(&self.report);
        let progress = self.progress().next(bounds, report);
        (self.pass).store(progress.pass.unwrap_or(u64::MAX), Ordering::Relaxed);
        self.until.store(progress.until, Ordering::Relaxed);
        let mut ready = lock(&self.ready);
        ready.violation = report.violation;
        ready.records.append(&mut report.records);
    }
}

/// goes through the domains on so many threads, of which this is the first
fn run_threads<N>(
    workers: &mut [Worker<N>],
    threads: usize,
    progress: Progress,
    phases: usize,
    report: &mut Report<N>,
    sink: &mut impl Sink<N::Record>,
) where
    N: Node + Send,
    N::Message: Send,
    N::Body: Send,
    N::Input: Send,
    N::Record: Send,
{
    let domains = workers.len();
    let bounds = workers[0].out.mailboxes.calendar.bounds;
    let mail = |_| Mutex::new(Mail::default());
    let shared = Shared {
        domains,
        homes: (0..domains)
            .map(|domain| AtomicUsize::new(domain * threads / domains))
            .collect(),
        rounds: (0..domains).map(|_| AtomicUsize::new(0)).collect(),
        costs: (0..phases)
            .map(|_| (0..domains).map(|_| AtomicU64::new(0)).collect())
            .collect(),
        steals: AtomicUsize::new(0),
        workers: workers.iter_mut().map(Mutex::new).collect(),
        barrier: Barrier::new(threads),
        mail: std::array::from_fn(|_| (0..domains * domains).map(mail).collect()),
        pass: AtomicU64::new(progress.pass.unwrap_or(u64::MAX)),
        until: AtomicU64::new(progress.until),
        ready: Mutex::new(Report::new()),
        report: Mutex::new(Report::new()),
    };
    thread::scope(|scope| {
        for thread in 1..threads {
            let shared = &shared;
            scope.spawn(move || {
                let mut clocks = Clocks::new();
                shared.execute(thread, phases, bounds, |_| (), &mut clocks);
                clocks.print(thread, phases);
            });
        }
        let mut clocks = Clocks::new();
        shared.execute(0, phases, bounds, |ready| ready.write(sink), &mut clocks);
        clocks.print(0, phases);
    });
    eprintln!(
        "domains {domains} steals {} in {} rounds",
        shared.steals.load(Ordering::Relaxed),
        shared.rounds[0].load(Ordering::Relaxed)
    );
    let ready = shared.ready.into_inner();
    *report = ready.unwrap_or_else(PoisonError::into_inner);
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// where threads wait for each other. a phase takes microseconds, so they do not sleep
struct Barrier {
    threads: usize,
    here: AtomicUsize,
    round: AtomicUsize,
    /// a thread panicked and will not come
    poisoned: AtomicBool,
}

impl Barrier {
    fn new(threads: usize) -> Barrier {
        Barrier {
            threads,
            here: AtomicUsize::new(0),
            round: AtomicUsize::new(0),
            poisoned: AtomicBool::new(false),
        }
    }

    /// returns once every thread has called it. the last runs `meanwhile` before any goes on.
    /// false if one will not come
    fn wait(&self, meanwhile: impl FnOnce()) -> bool {
        let round = self.round.load(Ordering::Acquire);
        if self.here.fetch_add(1, Ordering::AcqRel) + 1 == self.threads {
            meanwhile();
            self.here.store(0, Ordering::Relaxed);
            self.round.store(round.wrapping_add(1), Ordering::Release);
        }
        let mut spins = 0u32;
        while self.round.load(Ordering::Acquire) == round {
            if self.poisoned.load(Ordering::Relaxed) {
                return false;
            }
            // more threads than cores: let another run
            spins = spins.saturating_add(1);
            match spins < 64 {
                true => std::hint::spin_loop(),
                false => thread::yield_now(),
            }
        }
        !self.poisoned.load(Ordering::Relaxed)
    }
}

/// releases the others when its thread panics
struct PanicGuard<'a>(&'a Barrier);

impl Drop for PanicGuard<'_> {
    fn drop(&mut self) {
        if thread::panicking() {
            self.0.poisoned.store(true, Ordering::Relaxed);
        }
    }
}

/// where a thread spends its time, in ns
#[derive(Debug)]
struct Clocks {
    at: std::time::Instant,
    passes: u64,
    work: [u64; 8],
    wait: [u64; 8],
}

#[allow(clippy::disallowed_methods)]
impl Clocks {
    fn new() -> Clocks {
        Clocks {
            at: std::time::Instant::now(),
            passes: 0,
            work: [0; 8],
            wait: [0; 8],
        }
    }

    fn lap(&mut self) -> u64 {
        let now = std::time::Instant::now();
        let took = (now - self.at).as_nanos() as u64;
        self.at = now;
        took
    }

    fn print(&self, thread: usize, phases: usize) {
        let ms = |ns: &u64| format!("{:.1}", *ns as f64 / 1e6);
        let all = |of: &[u64]| of.iter().take(phases).map(ms).collect::<Vec<_>>().join("/");
        eprintln!(
            "thread {thread} passes {} work {} wait {}",
            self.passes,
            all(&self.work),
            all(&self.wait),
        );
    }
}
