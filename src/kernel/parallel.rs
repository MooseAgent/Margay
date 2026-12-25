//! the run of `Sequential`, in parts. no event reaches another part sooner than
//! the least delay between parts, so each part runs that far on its own

use super::checksum::{Checksum, Checksums};
use super::error::Violation;
use super::inputs::Inputs;
use super::node::{Node, NodeId};
use super::part::Part;
use super::parts;
use super::queue::Key;
use super::time::{Duration, Time};
use super::trace::Sink;
use std::mem;
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

/// delivers to each node the events `Sequential` does, in the same order, on several threads
pub struct Parallel<N: Node> {
    /// parts of thread `t`: `engines[first[t]..first[t + 1]]`
    engines: Vec<Part<N>>,
    first: Vec<usize>,
    /// per part: time of its next event
    next: Vec<Option<u64>>,
    /// per node: its part and its place there
    home: Vec<(u32, u32)>,
    window: u64,
    stopped: Option<Violation>,
}

type Record<N> = (u64, NodeId, <N as Node>::Record);
type Sent<N> = (u32, Key, <N as Node>::Message);

/// the parts of one thread, for one call of `run`
struct Crew<'a, N: Node> {
    engines: &'a mut [Part<N>],
    next: &'a mut [Option<u64>],
    /// number of its first part
    base: usize,
    /// per part, its thread
    thread_of: &'a [u32],
    recording: bool,
    /// of the window
    records: Vec<Record<N>>,
    /// per thread: sent to its parts in the window
    out: Vec<Vec<Sent<N>>>,
    /// least time in `out`
    sent: Option<u64>,
    /// an empty buffer to leave where mail is taken: the sender fills it next
    spare: Vec<Sent<N>>,
    violation: Option<Violation>,
}

struct Shared<N: Node> {
    state: Mutex<State<N>>,
    turn: Condvar,
    /// from thread `f` to thread `t`: `mail[t * threads + f]`
    mail: Vec<Mutex<Vec<Sent<N>>>>,
}

struct State<N: Node> {
    /// windows started
    round: u64,
    limit: u64,
    over: bool,
    /// threads that finished the window
    done: usize,
    /// a thread panicked
    lost: bool,
    report: Report<N>,
}

/// what the threads found in a window
struct Report<N: Node> {
    /// least time of an event still to come
    least: Option<u64>,
    records: Vec<Record<N>>,
    violation: Option<Violation>,
}

impl<N: Node> Parallel<N>
where
    N: Send,
    N::Message: Send,
    N::Record: Send,
{
    /// a run at time zero, on at most `threads` threads
    pub fn new(inputs: Inputs<N>, threads: usize) -> Parallel<N> {
        Parallel::start(inputs, threads, false)
    }

    /// the same run, hashing every event it delivers
    pub fn with_checksum(inputs: Inputs<N>, threads: usize) -> Parallel<N> {
        Parallel::start(inputs, threads, true)
    }

    fn start(inputs: Inputs<N>, threads: usize, checksum: bool) -> Parallel<N> {
        let sealed = inputs.seal();
        let plan = parts::plan(&sealed, threads);
        let parts = plan.first.last().copied().unwrap_or(0);
        let engines = Part::split(sealed, &plan.part_of, parts, checksum);
        let mut home = vec![(0, 0); plan.part_of.len()];
        for (part, engine) in (0..).zip(&engines) {
            for (place, id) in (0..).zip(&engine.ids) {
                home[*id as usize] = (part, place);
            }
        }
        Parallel {
            next: engines.iter().map(Part::next).collect(),
            engines,
            first: plan.first,
            home,
            window: plan.window,
            stopped: None,
        }
    }

    /// delivers every event up to and including `until`
    pub fn run(&mut self, until: Time, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        if let Some(violation) = self.stopped {
            return Err(violation);
        }
        let outcome = match (self.engines.len(), self.first.len()) {
            (0, _) => Ok(()),
            (1, _) => {
                let keeps = sink.keeps();
                let record =
                    |key: Key, node, record| sink.record(Time::from_ps(key.time), node, record);
                let outcome = self.engines[0].advance(until.as_ps(), keeps, record);
                self.next[0] = self.engines[0].next();
                outcome
            }
            (_, 2) => self.alone(until.as_ps(), sink),
            _ => self.together(until.as_ps(), sink),
        };
        self.stopped = outcome.err();
        outcome
    }

    /// every part on this thread
    fn alone(&mut self, until: u64, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        let thread_of = vec![0; self.engines.len()];
        let mut crew = Crew::new(
            &mut self.engines,
            &mut self.next,
            0,
            &thread_of,
            sink.keeps(),
            1,
        );
        let mut report = Report::new();
        loop {
            let Some(least) = crew
                .next
                .iter()
                .flatten()
                .min()
                .filter(|least| **least <= until)
            else {
                return Ok(());
            };
            crew.advance(least.saturating_add(self.window - 1).min(until));
            crew.report(&mut report);
            report.close(sink)?;
        }
    }

    /// a thread per group of parts. this one runs the first and keeps the windows
    fn together(&mut self, until: u64, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        let threads = self.first.len() - 1;
        let parts = |thread| self.first[thread + 1] - self.first[thread];
        let thread_of =
            (0..threads).flat_map(|thread| std::iter::repeat_n(thread as u32, parts(thread)));
        let thread_of: Vec<u32> = thread_of.collect();
        let shared = Shared {
            state: Mutex::new(State {
                round: 0,
                limit: 0,
                over: false,
                done: 0,
                lost: false,
                report: Report::new(),
            }),
            turn: Condvar::new(),
            mail: (0..threads * threads)
                .map(|_| Mutex::new(Vec::new()))
                .collect(),
        };
        let mut least = self.next.iter().flatten().min().copied();
        let (window, recording) = (self.window, sink.keeps());
        let (mut engines, mut next) = (&mut self.engines[..], &mut self.next[..]);
        let mut crews = Vec::new();
        for thread in 0..threads {
            let count = self.first[thread + 1] - self.first[thread];
            let (mine, rest) = engines.split_at_mut(count);
            let (soon, later) = next.split_at_mut(count);
            (engines, next) = (rest, later);
            crews.push(Crew::new(
                mine,
                soon,
                self.first[thread],
                &thread_of,
                recording,
                threads,
            ));
        }
        let outcome = thread::scope(|scope| {
            let _over = Over(&shared);
            let mut crews = crews.into_iter();
            let mut mine = crews.next().expect("two threads or more");
            for (thread, crew) in (1..).zip(crews) {
                let shared = &shared;
                scope.spawn(move || shared.follow(crew, thread));
            }
            let mut report = Report::new();
            loop {
                let Some(first) = least.filter(|least| *least <= until) else {
                    return Ok(());
                };
                let limit = first.saturating_add(window - 1).min(until);
                let mut state = shared.lock();
                (state.round, state.limit, state.done) = (state.round + 1, limit, 0);
                drop(state);
                shared.turn.notify_all();
                mine.work(&shared, 0, limit);
                let mut state = shared.lock();
                while state.done < threads - 1 && !state.lost {
                    state = shared
                        .turn
                        .wait(state)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                if state.lost {
                    // the scope repeats the panic of the thread once all have ended
                    return Ok(());
                }
                mine.report(&mut state.report);
                mem::swap(&mut report, &mut state.report);
                drop(state);
                least = report.least;
                report.close(sink)?;
            }
        });
        // what the last window sent between threads waits for the next call in its part
        for mail in shared.mail {
            for (part, key, message) in mail.into_inner().unwrap_or_else(PoisonError::into_inner) {
                self.next[part as usize] = sooner(self.next[part as usize], Some(key.time));
                self.engines[part as usize].accept(key, message);
            }
        }
        outcome
    }

    /// time of the last event delivered
    pub fn now(&self) -> Time {
        Time::from_ps(
            self.engines
                .iter()
                .map(|engine| engine.now)
                .max()
                .unwrap_or(0),
        )
    }

    /// time of the next event, if one is pending
    pub fn next(&self) -> Option<Time> {
        self.next.iter().flatten().min().copied().map(Time::from_ps)
    }

    /// events delivered so far
    pub fn delivered(&self) -> u64 {
        self.engines.iter().map(|engine| engine.delivered).sum()
    }

    /// a node
    pub fn node(&self, id: NodeId) -> &N {
        let (part, place) = self.home[id.0 as usize];
        &self.engines[part as usize].nodes[place as usize]
    }

    /// nodes, in the order they were added
    pub fn nodes(&self) -> impl Iterator<Item = &N> {
        (0..self.home.len() as u32).map(|id| self.node(NodeId(id)))
    }

    /// checksum of the events delivered so far, if the run hashes them
    pub fn checksum(&self) -> Option<Checksum> {
        let chains = self.home.iter().map(|(part, place)| {
            let checksums = self.engines[*part as usize].checksums.as_ref()?;
            Some(checksums.chains()[*place as usize])
        });
        Some(Checksums::total(chains.collect::<Option<Vec<u64>>>()?))
    }

    /// parts the nodes are in
    pub fn parts(&self) -> usize {
        self.engines.len()
    }

    /// how far a part runs before it hears from the others: the least delay between parts
    pub fn window(&self) -> Duration {
        Duration::from_ps(self.window)
    }
}

impl<'a, N: Node> Crew<'a, N> {
    fn new(
        engines: &'a mut [Part<N>],
        next: &'a mut [Option<u64>],
        base: usize,
        thread_of: &'a [u32],
        recording: bool,
        threads: usize,
    ) -> Crew<'a, N> {
        let out = (0..threads).map(|_| Vec::new()).collect();
        Crew {
            engines,
            next,
            base,
            thread_of,
            recording,
            records: Vec::new(),
            out,
            sent: None,
            spare: Vec::new(),
            violation: None,
        }
    }

    /// delivers, in each part that has one, every event up to and including `limit`
    fn advance(&mut self, limit: u64) {
        for part in 0..self.engines.len() {
            if self.next[part].is_none_or(|next| next > limit) {
                continue;
            }
            let (engine, records) = (&mut self.engines[part], &mut self.records);
            let record = |key: Key, node, record| records.push((key.time, node, record));
            if let Err(violation) = engine.advance(limit, self.recording, record) {
                let first = self
                    .violation
                    .is_none_or(|first| before(&violation, &first));
                self.violation = if first {
                    Some(violation)
                } else {
                    self.violation
                };
            }
            self.next[part] = engine.next();
            let mut away = mem::take(&mut engine.away);
            for sent in away.drain(..) {
                self.pass(sent);
            }
            self.engines[part].away = away;
        }
    }

    /// to a part of this thread, or toward another thread
    fn pass(&mut self, (part, key, message): Sent<N>) {
        match (part as usize).checked_sub(self.base) {
            Some(mine) if mine < self.engines.len() => {
                self.next[mine] = sooner(self.next[mine], Some(key.time));
                self.engines[mine].accept(key, message);
            }
            _ => {
                self.sent = sooner(self.sent, Some(key.time));
                self.out[self.thread_of[part as usize] as usize].push((part, key, message));
            }
        }
    }

    /// adds what it found in the window
    fn report(&mut self, report: &mut Report<N>) {
        let next = self.next.iter().flatten().min().copied();
        report.least = sooner(report.least, sooner(next, self.sent.take()));
        report.records.append(&mut self.records);
        if let Some(violation) = self.violation.take() {
            let first = report
                .violation
                .is_none_or(|first| before(&violation, &first));
            report.violation = if first {
                Some(violation)
            } else {
                report.violation
            };
        }
    }
}

impl<N: Node> Crew<'_, N> {
    /// one window: takes what other threads sent, advances, hands over what it sent
    fn work(&mut self, shared: &Shared<N>, thread: usize, limit: u64) {
        let threads = self.out.len();
        for from in (0..threads).filter(|from| *from != thread) {
            let mut mail = mem::take(&mut self.spare);
            mem::swap(&mut mail, &mut *lock(&shared.mail[thread * threads + from]));
            for sent in mail.drain(..) {
                self.pass(sent);
            }
            self.spare = mail;
        }
        self.advance(limit);
        for to in (0..threads).filter(|to| *to != thread) {
            let mut mail = lock(&shared.mail[to * threads + thread]);
            match mail.is_empty() {
                true => mem::swap(&mut *mail, &mut self.out[to]),
                false => mail.append(&mut self.out[to]),
            }
        }
    }
}

impl<N: Node> Shared<N> {
    fn lock(&self) -> MutexGuard<'_, State<N>> {
        lock(&self.state)
    }

    /// works each window the first thread starts
    fn follow(&self, mut crew: Crew<'_, N>, thread: usize) {
        let _lost = Lost(self);
        let mut seen = 0;
        loop {
            let mut state = self.lock();
            while state.round == seen && !state.over {
                state = self
                    .turn
                    .wait(state)
                    .unwrap_or_else(PoisonError::into_inner);
            }
            if state.over {
                return;
            }
            let limit = state.limit;
            seen = state.round;
            drop(state);
            crew.work(self, thread, limit);
            let mut state = self.lock();
            crew.report(&mut state.report);
            state.done += 1;
            drop(state);
            self.turn.notify_all();
        }
    }
}

impl<N: Node> Report<N> {
    fn new() -> Report<N> {
        Report {
            least: None,
            records: Vec::new(),
            violation: None,
        }
    }

    /// hands the records to `sink` in the order of `Sequential`, up to a violation
    fn close(&mut self, sink: &mut impl Sink<N::Record>) -> Result<(), Violation> {
        // stable: a node's records are in one part, already in order
        self.records.sort_by_key(|(time, node, _)| (*time, *node));
        let stop = self.violation.take();
        self.least = None;
        for (time, node, record) in self.records.drain(..) {
            if stop.is_none_or(|stop| (time, node) <= (stop.time.as_ps(), stop.node)) {
                sink.record(Time::from_ps(time), node, record);
            }
        }
        stop.map_or(Ok(()), Err)
    }
}

/// the earlier of two times, where `None` is no time
fn sooner(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    a.into_iter().chain(b).min()
}

/// `Sequential` meets `a` first
fn before(a: &Violation, b: &Violation) -> bool {
    (a.time, a.node) < (b.time, b.node)
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// ends the other threads when the first leaves, however it leaves
struct Over<'a, N: Node>(&'a Shared<N>);

impl<N: Node> Drop for Over<'_, N> {
    fn drop(&mut self) {
        lock(&self.0.state).over = true;
        self.0.turn.notify_all();
    }
}

/// tells the first thread that this one panicked
struct Lost<'a, N: Node>(&'a Shared<N>);

impl<N: Node> Drop for Lost<'_, N> {
    fn drop(&mut self) {
        if thread::panicking() {
            lock(&self.0.state).lost = true;
            self.0.turn.notify_all();
        }
    }
}
