//! a training iteration over optical circuits that change between phases of communication (Ding et
//! al., Opus, 2026, Figure 12):
//!   cargo run --release --features mimalloc --example opus_2026 -- [fabric=circuits] [delay=10000] [provision=on] [lock=0] [speed=50]
//! LLaMA-80B on 128 GPUs: 4 pipeline stages of 4 servers with 8 GPUs, where the servers of a stage
//! have replicas of the same layers. GPU `n` of every server is on rail `n`. the rails do the same,
//! so this is one of them, with 16 GPUs.
//! on `fabric=circuits` a GPU has 2 fibers of `speed` GB/s to the circuit switch of its rail, for a
//! ring of the 4 replicas or for the stages before and after its own. a new circuit is dark for
//! `delay` us and then for `lock`. a controller changes the circuits of a stage once all its GPUs ask
//! for it and none uses them. with `provision=on` they ask when the phase before has ended, and not
//! when they need the circuits. `fabric=both` has all these circuits at all times, with fibers of the
//! same speed, and `fabric=half` with half of it. prints the time of the iteration

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::uet_htsim_65ea315::{nscc, uet};
use margay::model::program::Forwarding;
use margay::model::uet::Nscc;
use margay::model::{
    Application, Connections, DeviceId, Either, Flow, Host, HostId, Link, MessageHandler, Network,
    OcsId, PerPort, Queue, ReceivedFlow, Record, Source, Speed, Uet, WhileDown,
};
use options::Options;
use std::collections::VecDeque;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;

const STAGES: u32 = 4;
/// servers of a stage
const REPLICAS: u32 = 4;
const GPUS: u32 = STAGES * REPLICAS;
const CONTROLLER: HostId = HostId(GPUS);

/// of a fiber: half the way from GPU to GPU in the authors' simulator
const FIBER: Duration = Duration::from_ns(468);
/// of the network that the controller is on
const MANAGEMENT: Link = Link::new(Speed::gbps(100), Duration::from_ns(500));
/// of a stage
const LAYERS: u64 = 24;

/// what a GPU does, one after the other. times and sizes are those of the trace that the authors
/// generate, where a computation and a collective in the server take what their simulator gives
/// them. what follows each other without a choice is one step here
#[derive(Clone, Copy, Debug)]
enum Step {
    Compute(Duration),
    /// a collective within the server
    ScaleUp(Duration),
    /// with the replicas, and the GPU goes on meanwhile
    AllReduce(u64),
    /// until the all-reduces have ended
    Wait,
    /// to a stage
    Send(u32),
    Receive(u32),
}

const ALL_GATHER: Step = Step::ScaleUp(Duration::from_ns(3_940_365));
const REDUCE_SCATTER: Step = Step::ScaleUp(Duration::from_ns(5_089_824));
const ALL_REDUCE: Step = Step::ScaleUp(Duration::from_ns(1_170_716));

const EMBEDDING: Duration = Duration::from_ns(8_685_474);
const UPDATE: Duration = Duration::from_ns(54_613);
const LOSS: Duration = Duration::from_ns(111_848);
/// of a layer, with its collectives
const FORWARD: Duration = Duration::from_ns(46_955_023);

/// gradients of a layer, and of an embedding
const LAYER_BYTES: u64 = 106_954_752;
const EMBEDDING_BYTES: u64 = 262_144_000;
/// between stages
const ACTIVATIONS: u64 = 268_435_456;

/// of a layer
const BACKWARD: [Step; 10] = [
    ALL_GATHER,
    Step::Compute(Duration::from_ns(47_531_970)),
    REDUCE_SCATTER,
    Step::Compute(Duration::from_ns(111_848)),
    ALL_GATHER,
    Step::Compute(Duration::from_ns(7_491_951)),
    Step::AllReduce(LAYER_BYTES),
    Step::Compute(Duration::from_ns(2_779_351)),
    REDUCE_SCATTER,
    Step::Compute(Duration::from_ns(111_848)),
];

fn iteration(stage: u32) -> Vec<Step> {
    let (first, last) = (stage == 0, stage == STAGES - 1);
    let mut steps = vec![match first {
        true => Step::Compute(EMBEDDING),
        false => Step::Receive(stage - 1),
    }];
    steps.push(Step::Compute(FORWARD * LAYERS));
    steps.extend(match last {
        true => [Step::Compute(LOSS), Step::Compute(EMBEDDING * 3)],
        false => [Step::Send(stage + 1), Step::Receive(stage + 1)],
    });
    let backward = steps.len();
    (0..LAYERS).for_each(|_| steps.extend(BACKWARD));
    if last {
        steps.insert(backward + 1, Step::AllReduce(EMBEDDING_BYTES));
    }
    if first {
        steps.push(Step::Compute(EMBEDDING * 2 + UPDATE));
        steps.push(Step::AllReduce(EMBEDDING_BYTES));
        steps.extend([Step::Wait, ALL_REDUCE, Step::Compute(UPDATE)]);
    } else {
        steps.extend([Step::Wait, Step::Send(stage - 1)]);
    }
    steps
}

/// what the circuits of a stage are for
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Phase {
    /// a ring of its GPUs
    DataParallel,
    /// each GPU is joined to those of the stages before and after
    PipelineParallel,
}

/// between a GPU and the controller
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Message {
    /// its next operation needs this of its own stage and of another
    Ask(Phase, u32),
    /// back to the GPU: the circuits are there
    Go,
    /// the operation has ended
    Ended,
    /// the one after that will need this
    Next(Phase),
}

/// of a message
const BYTES: u32 = 64;

/// an Ultra Ethernet NIC at every port
type Nics = PerPort<Uet<Nscc, ()>>;

impl MessageHandler<Message> for Nics {}

#[derive(Clone)]
struct Gpu {
    stage: u32,
    replica: u32,
    /// its ports to the stages before and after
    ports: [u32; 2],
    /// it asks the controller for circuits
    asks: bool,
    provisions: bool,
    steps: Vec<Step>,
    next: usize,
    /// the step before `next` goes on
    is_busy: bool,
    /// steps that communicate. a GPU has one of them under way at a time, the first
    communications: VecDeque<Step>,
    /// chunks of the all-reduce under way that have left, and that are acknowledged
    ring: Option<(u32, u32)>,
    /// that have come, for this all-reduce or the next
    chunks: u32,
    /// stages whose data is here
    arrived: Vec<u32>,
    flows: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Ready {
    Compute,
    ScaleUp,
}

/// the iteration is over
#[derive(Clone, Copy, Debug)]
struct End;

/// port to the next GPU of the ring, which has this one at port 1
const RING: u32 = 2;
/// of a ring all-reduce
const CHUNKS: u32 = 2 * (REPLICAS - 1);
/// `Flow::tag` of one. data from another stage has the number of that stage
const CHUNK: u64 = u64::MAX;

impl Gpu {
    fn run<H: Host<Gpu, Message>>(&mut self, host: &mut H) {
        while !self.is_busy
            && let Some(step) = self.steps.get(self.next).copied()
        {
            match step {
                Step::Compute(time) => host.timer(time, Ready::Compute),
                Step::Wait if self.reduces() => return,
                Step::Receive(from) if !self.arrived.contains(&from) => return,
                Step::Wait | Step::Receive(_) => {}
                _ => {
                    self.communications.push_back(step);
                    if self.communications.len() == 1 {
                        self.communicate(host);
                    }
                }
            }
            self.next += 1;
            self.is_busy = matches!(step, Step::Compute(_) | Step::ScaleUp(_) | Step::Send(_));
            if let Step::Receive(_) = step {
                self.provision(host);
            }
        }
        if !self.is_busy {
            host.record(|| End);
        }
    }

    fn reduces(&self) -> bool {
        let mut steps = self.communications.iter();
        steps.any(|step| matches!(step, Step::AllReduce(_)))
    }

    /// begins with the first communication
    fn communicate<H: Host<Gpu, Message>>(&mut self, host: &mut H) {
        let ask = match self.communications.front() {
            Some(Step::ScaleUp(time)) => return host.timer(*time, Ready::ScaleUp),
            Some(Step::Send(to)) => Message::Ask(Phase::PipelineParallel, *to),
            Some(_) => Message::Ask(Phase::DataParallel, self.stage),
            None => return,
        };
        match self.asks {
            true => host.send_message(CONTROLLER, 0, BYTES, ask),
            false => self.go(host),
        }
    }

    /// its circuits are there
    fn go<H: Host<Gpu, Message>>(&mut self, host: &mut H) {
        if let Some(Step::Send(to)) = self.communications.front().copied() {
            let port = self.ports[usize::from(to > self.stage)];
            let to = HostId(to * REPLICAS + self.replica);
            self.start(to, ACTIVATIONS, (port, self.stage.into()), host);
        } else {
            self.ring = Some((0, 0));
            self.reduce(host);
        }
    }

    fn start<H: Host<Gpu, Message>>(
        &mut self,
        to: HostId,
        bytes: u64,
        (port, tag): (u32, u64),
        host: &mut H,
    ) {
        let (flow, port) = (Flow::new(to, self.flows, bytes), Some(port));
        self.flows += 1;
        host.start(Flow { port, tag, ..flow });
    }

    /// a chunk leaves once the one before has come
    fn reduce<H: Host<Gpu, Message>>(&mut self, host: &mut H) {
        let (Some((sent, acknowledged)), Some(Step::AllReduce(bytes))) =
            (self.ring, self.communications.front().copied())
        else {
            return;
        };
        if sent < CHUNKS && self.chunks >= sent {
            self.ring = Some((sent + 1, acknowledged));
            let next = HostId(self.stage * REPLICAS + (self.replica + 1) % REPLICAS);
            self.start(next, bytes / u64::from(REPLICAS), (RING, CHUNK), host);
        } else if acknowledged == CHUNKS && self.chunks >= CHUNKS {
            self.ring = None;
            self.chunks -= CHUNKS;
            self.ended(host);
        }
    }

    /// the first communication has
    fn ended<H: Host<Gpu, Message>>(&mut self, host: &mut H) {
        let step = self.communications.pop_front();
        self.is_busy &= matches!(step, Some(Step::AllReduce(_)));
        if self.asks && !matches!(step, Some(Step::ScaleUp(_))) {
            host.send_message(CONTROLLER, 0, BYTES, Message::Ended);
            self.provision(host);
        }
        self.communicate(host);
        self.run(host);
    }

    /// says what its next operation between servers needs
    fn provision<H: Host<Gpu, Message>>(&mut self, host: &mut H) {
        let steps = self.communications.iter().chain(&self.steps[self.next..]);
        let mut phases = steps.filter_map(|step| match step {
            Step::AllReduce(_) => Some(Phase::DataParallel),
            Step::Send(_) | Step::Receive(_) => Some(Phase::PipelineParallel),
            _ => None,
        });
        if self.provisions
            && let Some(phase) = phases.next()
        {
            host.send_message(CONTROLLER, 0, BYTES, Message::Next(phase));
        }
    }
}

impl Application<Message> for Gpu {
    type Timer = Ready;
    type Input = ();
    type Record = End;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<Gpu, Message>>(&mut self, (): (), host: &mut H) {
        self.provision(host);
        self.run(host);
    }

    fn timer<H: Host<Gpu, Message>>(&mut self, ready: Ready, host: &mut H) {
        match ready {
            Ready::Compute => {
                self.is_busy = false;
                self.run(host);
            }
            Ready::ScaleUp => self.ended(host),
        }
    }

    fn sent<H: Host<Gpu, Message>>(&mut self, _: Flow, host: &mut H) {
        match &mut self.ring {
            Some((_, acknowledged)) => {
                *acknowledged += 1;
                self.reduce(host);
            }
            None => self.ended(host),
        }
    }

    fn received<H: Host<Gpu, Message>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        if flow.tag == CHUNK {
            self.chunks += 1;
            self.reduce(host);
        } else {
            self.arrived.push(flow.tag as u32);
            self.run(host);
        }
    }

    fn message<H: Host<Gpu, Message>>(&mut self, _: Source, _: Message, host: &mut H) {
        self.go(host);
    }
}

/// a GPU, as the controller knows it
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum State {
    Idle,
    /// it will need this
    Next(Phase),
    /// it waits for this, of its own stage and of another
    Asks(Phase, u32),
    /// it uses the circuits of its own stage and of this one
    Uses(u32),
}

/// it knows the circuits of a rail, and who uses them
#[derive(Clone)]
struct Controller {
    ocs: OcsId,
    /// from a command until the new circuits can be used
    takes: Duration,
    /// by stage: what its circuits are for, and since when
    phases: [(Phase, Time); STAGES as usize],
    gpus: [State; GPUS as usize],
}

/// of some circuits, in one command
#[derive(Clone, Copy, Debug)]
struct Change;

impl Controller {
    fn new(ocs: OcsId, takes: Duration) -> Controller {
        Controller {
            ocs,
            takes,
            phases: [(Phase::DataParallel, Time::ZERO); STAGES as usize],
            gpus: [State::Idle; GPUS as usize],
        }
    }

    /// what each port of the circuit switch is joined to
    fn circuits(&self) -> Vec<Option<u32>> {
        let phase = |stage: u32| Some(self.phases.get(stage as usize)?.0);
        // the one after this GPU
        let next = |gpu: u32| match phase(gpu / REPLICAS)? {
            Phase::DataParallel => Some(in_ring(gpu)),
            both => (phase(gpu / REPLICAS + 1)? == both).then_some(gpu + REPLICAS),
        };
        let mut peers = vec![None; 2 * GPUS as usize];
        for (gpu, next) in (0..GPUS).filter_map(|gpu| Some((gpu, next(gpu)?))) {
            let [out, into] = [2 * gpu + 1, 2 * next];
            peers[out as usize] = Some(into);
            peers[into as usize] = Some(out);
        }
        peers
    }

    fn is_used(&self, stage: u32) -> bool {
        (0..).zip(self.gpus).any(|(gpu, state)| match state {
            State::Uses(with) => with == stage || gpu / REPLICAS == stage,
            _ => false,
        })
    }

    /// that all GPUs of a stage are in
    fn state(&self, stage: u32) -> Option<State> {
        let gpus = &self.gpus[(stage * REPLICAS) as usize..][..REPLICAS as usize];
        gpus.iter().all(|gpu| *gpu == gpus[0]).then_some(gpus[0])
    }

    /// gives a stage other circuits, if nobody uses those it has
    fn change(&mut self, stage: u32, phase: Phase, now: Time) {
        let (before, since) = self.phases[stage as usize];
        if before != phase && since <= now && !self.is_used(stage) {
            self.phases[stage as usize] = (phase, now + self.takes);
        }
    }

    fn advance<H: Host<Controller, Message>>(&mut self, host: &mut H) {
        let (now, before) = (host.now(), self.circuits());
        for stage in 0..STAGES {
            if let Some(State::Asks(phase, with)) = self.state(stage) {
                self.change(stage, phase, now);
                self.change(with, phase, now);
                let is_ready = |stage: u32| {
                    let (there, since) = self.phases[stage as usize];
                    there == phase && since <= now && !self.is_used(stage)
                };
                if is_ready(stage) && is_ready(with) {
                    for gpu in stage * REPLICAS..(stage + 1) * REPLICAS {
                        self.gpus[gpu as usize] = State::Uses(with);
                        host.send_message(HostId(gpu), 0, BYTES, Message::Go);
                    }
                }
            }
        }
        for stage in 0..STAGES {
            if let Some(State::Next(phase)) = self.state(stage) {
                self.change(stage, phase, now);
            }
        }
        let circuits = (0..).zip(self.circuits().into_iter().zip(before));
        let new = circuits.filter(|(_, (peer, before))| peer != before);
        let new: Connections = new.map(|(port, (peer, _))| (port, peer)).collect();
        if !new.is_empty() {
            host.connect(self.ocs, new);
            host.timer(self.takes, ());
            host.record(|| Change);
        }
    }
}

impl Application<Message> for Controller {
    /// new circuits can be used
    type Timer = ();
    type Input = Infallible;
    type Record = Change;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<Controller, Message>>(&mut self, input: Infallible, _: &mut H) {
        match input {}
    }

    fn timer<H: Host<Controller, Message>>(&mut self, (): (), host: &mut H) {
        self.advance(host);
    }

    fn message<H: Host<Controller, Message>>(
        &mut self,
        from: Source,
        message: Message,
        host: &mut H,
    ) {
        let DeviceId::Host(HostId(gpu)) = from.device else {
            unreachable!("only hosts send messages");
        };
        self.gpus[gpu as usize] = match message {
            Message::Ask(phase, with) => State::Asks(phase, with),
            Message::Ended => State::Idle,
            Message::Next(phase) => State::Next(phase),
            Message::Go => unreachable!("the controller says so"),
        };
        self.advance(host);
    }
}

/// the GPU after this one among its replicas
fn in_ring(gpu: u32) -> u32 {
    let replica = gpu % REPLICAS;
    gpu - replica + (replica + 1) % REPLICAS
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let options = Options::new(&words, "fabric delay provision lock speed")?;
    let us = |name| Ok::<_, Fail>(Duration::from_us(options.number(name, 0)?));
    let (delay, lock) = (us("delay")?, us("lock")?);
    let (asks, share) = match options.word("fabric") {
        None | Some("circuits") => (true, 1),
        Some("both") => (false, 1),
        Some("half") => (false, 2),
        Some(other) => return Err(format!("no fabric={other}").into()),
    };
    let provisions = match options.word("provision") {
        None => false,
        Some("on") => true,
        Some(other) => return Err(format!("no provision={other}").into()),
    };
    // of 8 bytes, to the nearest picosecond
    let speed = options.number("speed", 50)? << 30;
    let ps = (8_000_000_000_000 * share + speed / 2) / speed;
    let speed = Speed::per_8_bytes(Duration::from_ps(ps));

    let mut network = Network::with_program(1, Forwarding::<Message>::new());
    let switch = network.switch(Duration::from_ns(500));
    let ocs = network.ocs(delay);
    network.detect_loss_of_signal(ocs, WhileDown::Hold)?;
    let queues = [Queue::new(1 << 30); 2];
    // for one phase at a time, or for each
    let fibers = if asks { 2 } else { 4 };
    let control = Nscc::new(nscc(speed, FIBER * 4, false));
    let nic = Uet::new(uet(speed, 1 << 20), control, ());
    let mut host = |app| {
        let nics = PerPort::new((0..=fibers).map(|_| nic.clone()));
        network.host(switch, MANAGEMENT, (&queues, &queues), nics, app)
    };
    for gpu in 0..GPUS {
        let stage = gpu / REPLICAS;
        host(Either::First(Gpu {
            stage,
            replica: gpu % REPLICAS,
            ports: [fibers - 1, fibers],
            asks,
            provisions,
            steps: iteration(stage),
            next: 0,
            is_busy: false,
            communications: VecDeque::new(),
            ring: None,
            chunks: 0,
            arrived: Vec::new(),
            flows: 0,
        }))?;
    }
    // for the way of the command, and for the light to be seen
    let takes = delay + lock + Duration::from_us(10);
    host(Either::Second(Controller::new(ocs, takes)))?;
    for gpu in 0..GPUS {
        for _ in 0..fibers {
            network.fiber(HostId(gpu), ocs, Link::new(speed, FIBER), &queues, lock)?;
        }
        network.start(Time::ZERO, HostId(gpu), Either::First(()))?;
    }
    network.management_link(switch, ocs, MANAGEMENT)?;
    for gpu in 0..GPUS {
        network.connect(ocs, fibers * gpu + 1, fibers * in_ring(gpu))?;
        if !asks && gpu + REPLICAS < GPUS {
            network.connect(ocs, fibers * gpu + 3, fibers * (gpu + REPLICAS) + 2)?;
        }
    }
    let (inputs, _) = network.build()?;
    let (mut run, mut trace) = (Parallel::new(inputs, 1), Vec::new());
    run.run(Time::MAX, &mut trace)?;

    let (mut ends, mut changes) = (Vec::new(), 0);
    for (time, _, record) in trace {
        match record {
            Record::App(Either::First(End)) => ends.push(time),
            Record::App(Either::Second(Change)) => changes += 1,
            Record::Loss(loss) => return Err(format!("{loss:?}").into()),
            _ => {}
        }
    }
    let end = ends.iter().max().filter(|_| ends.len() == GPUS as usize);
    let end = *end.ok_or("a GPU did not come to its end")? - Time::ZERO;
    let (seconds, events) = (end.as_ps() as f64 / 1e12, run.events());
    println!("{seconds:.6} s, {changes} changes of circuits, {events} events");
    Ok(())
}
