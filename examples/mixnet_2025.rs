//! a training iteration of a mixture of experts over circuits that follow its demand (Liao et al.,
//! MixNet, SIGCOMM 2025, Section 7):
//!   cargo run --release --features mimalloc --example mixnet_2025 -- [fabric=mixnet] [gbps=100] [alpha=6] [delay=25000] [early=none] [layers=7] [expert=100000] [attention=25000] [over=1] [transport=dctcp] [seed=1]
//! a pipeline stage of Mixtral 8x22B on 16 servers with 8 GPUs, as 2 groups with a server for each
//! of 8 experts. in a layer every server sends each expert its tokens and gets them back, and in
//! the backward pass the same with gradients. forward an expert computes for `expert` us, and
//! attention with all else for `attention`. backward takes twice as long.
//! on `fabric=mixnet` a server has 8 NICs of `gbps`: `alpha` with a fiber to the circuit switch of
//! its group, and the others at a fat tree. for each layer the pairs of servers get circuits by
//! their demand, which takes `delay` us, and a pair without one uses the fat tree. they change once
//! the GPUs need them, or during the computation before that with `early=backward`, where the
//! forward pass has shown the demand, and with `early=both`, where it is predicted too.
//! on `fabric=fat-tree` every GPU has a NIC at a fat tree, with links between switches that are
//! `over` times as slow. `transport=ue` sprays the packets of Ultra Ethernet. prints the time of
//! the iteration, the mean of an exchange between the servers, and how long GPUs waited for
//! circuits

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::dctcp_2010;
use margay::model::presets::uet_htsim_65ea315::{HEADER_SIZE, MSS, SPRAYING, nscc, uet};
use margay::model::program::Forwarding;
use margay::model::tcp::{self, Algorithm, EcnMode, Tcp};
use margay::model::uet::Nscc;
use margay::model::{
    Application, Connections, Either, FatTree, Flow, Host, HostId, Link, MarkAt, Marking,
    MessageHandler, Network, OcsId, PerPort, Queue, Random, Record, Source, Speed, Transport,
    Trimming, Uet, WhileDown,
};
use options::Options;
use std::convert::Infallible;
use std::error::Error;
use std::sync::Arc;

type Fail = Box<dyn Error>;

const GROUPS: u32 = 2;
/// one on each server of a group
const EXPERTS: u32 = 8;
const SERVERS: u32 = GROUPS * EXPERTS;
/// of a server. each has a part of the expert, and exchanges data with the GPU that has the same
/// part of another
const GPUS: u32 = 8;

/// of the tokens that a server has, how many go to each expert. from the authors' simulator
const TOKENS: [[u64; EXPERTS as usize]; EXPERTS as usize] = [
    [9810, 5338, 1231, 3042, 4452, 2004, 841, 6050],
    [9278, 6282, 839, 3722, 3821, 2903, 909, 5014],
    [10684, 5165, 1044, 2634, 4344, 3333, 675, 4889],
    [10897, 5629, 1086, 2114, 2762, 3463, 1059, 5758],
    [8684, 5666, 1046, 3955, 4334, 2952, 944, 5187],
    [8361, 5908, 777, 3043, 3984, 3422, 897, 6376],
    [10208, 5507, 1117, 4148, 3967, 3119, 904, 3798],
    [9781, 5211, 902, 3343, 4289, 2839, 1008, 5395],
];
/// bytes of a token at a GPU: 6,144 numbers of 2 bytes, of which it has a part, for 2 experts
const TOKEN: u64 = 6_144 * 2 * 2 / GPUS as u64;

const PROPAGATION: Duration = Duration::from_us(1);

/// packets of 9,000 bytes, and the first window of the authors' simulator
const TCP: tcp::Config = tcp::Config {
    mss: 8_936,
    header_size: 64,
    initial_window: 100,
    ecn: EcnMode::Dctcp(dctcp_2010::DCTCP),
    ..tcp::Config::new(dctcp_2010::MIN_RTO)
};

/// tokens between 2 servers of a group. every layer has the experts at other servers
fn tokens(layer: u32, from: u32, to: u32) -> u64 {
    let place = |server: u32| ((server + layer) % EXPERTS) as usize;
    TOKENS[place(from)][place(to)]
}

/// all members of a group do the same
#[derive(Clone, Copy, Debug)]
enum Step {
    Compute(Duration),
    /// circuits for the demand of a layer, while they go on
    Circuits(u32),
    /// every server sends the experts their tokens, or the other way
    Exchange {
        layer: u32,
        back: bool,
    },
}

/// when the circuits for a layer change
#[derive(Clone, Copy, PartialEq, Eq)]
struct Early {
    /// while the GPUs compute what comes before they need them
    forward: bool,
    backward: bool,
}

fn iteration(layers: u32, expert: Duration, attention: Duration, early: Early) -> Vec<Step> {
    let mut steps = Vec::new();
    for layer in 0..layers {
        let exchange = |back| Step::Exchange { layer, back };
        steps.extend([Step::Compute(attention), Step::Circuits(layer)]);
        if early.forward {
            let last = steps.len() - 1;
            steps.swap(last - 1, last);
        }
        steps.extend([exchange(false), Step::Compute(expert), exchange(true)]);
    }
    for layer in (0..layers).rev() {
        let exchange = |back| Step::Exchange { layer, back };
        steps.extend([exchange(false), Step::Compute(expert * 2), exchange(true)]);
        steps.push(Step::Compute(attention * 2));
        if let Some(next) = layer.checked_sub(1) {
            let place = steps.len() - usize::from(early.backward);
            steps.insert(place, Step::Circuits(next));
        }
    }
    steps
}

/// between a member of a group and its trainer
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
enum Message {
    Exchange {
        layer: u32,
        back: bool,
        /// servers that its fibers lead to
        fibers: Arc<[u32]>,
    },
    /// all it has sent is acknowledged
    Ended,
}

/// of a message
const BYTES: u32 = 64;

/// a server, or one of its GPUs
#[derive(Clone)]
struct Member {
    trainer: HostId,
    server: u32,
    /// of a GPU that are here
    gpus: u32,
    /// where the same GPUs of each server of the group are
    peers: [HostId; EXPERTS as usize],
    flows: u32,
    unfinished: u32,
}

impl Application<Message> for Member {
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<Member, Message>>(&mut self, input: Infallible, _: &mut H) {
        match input {}
    }

    fn timer<H: Host<Member, Message>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn message<H: Host<Member, Message>>(&mut self, _: Source, message: Message, host: &mut H) {
        let Message::Exchange {
            layer,
            back,
            fibers,
        } = message
        else {
            unreachable!("a member says so to its trainer");
        };
        for (peer, to) in (0..).zip(self.peers) {
            if peer == self.server {
                continue;
            }
            let tokens = match back {
                false => tokens(layer, self.server, peer),
                true => tokens(layer, peer, self.server),
            };
            let circuits = (1..).zip(&*fibers).filter(|(_, other)| **other == peer);
            let mut ports: Vec<u32> = circuits.map(|(port, _)| port).collect();
            if ports.is_empty() {
                ports.push(0);
            }
            for port in ports.iter().cycle().take(self.gpus as usize) {
                let flow = Flow::new(to, self.flows, tokens * TOKEN);
                let port = Some(*port);
                host.start(Flow { port, ..flow });
                self.flows += 1;
                self.unfinished += 1;
            }
        }
    }

    fn sent<H: Host<Member, Message>>(&mut self, _: Flow, host: &mut H) {
        self.unfinished -= 1;
        if self.unfinished == 0 {
            host.send_message(self.trainer, 0, BYTES, Message::Ended);
        }
    }
}

/// of a group
#[derive(Clone)]
struct Circuits {
    ocs: OcsId,
    /// of a server
    fibers: u32,
    /// from a command until they can be used
    takes: Duration,
    /// those there are for this layer, since this time
    layer: Option<u32>,
    since: Time,
}

/// leads a group through its steps
#[derive(Clone)]
struct Trainer {
    /// by server
    members: Vec<HostId>,
    steps: Vec<Step>,
    next: usize,
    circuits: Option<Circuits>,
    /// by server: where its fibers lead to
    fibers: Vec<Arc<[u32]>>,
    /// members that still send
    senders: u32,
    start: Time,
}

#[derive(Clone, Copy, Debug)]
enum Took {
    Exchange(Duration),
    /// until it had its circuits
    Wait(Duration),
    Iteration(Duration),
}

impl Trainer {
    fn advance<H: Host<Trainer, Message>>(&mut self, host: &mut H) {
        let now = host.now();
        while let Some(step) = self.steps.get(self.next).copied() {
            let lit = self.circuits.as_ref().map_or(now, |there| there.since);
            if matches!(step, Step::Exchange { .. }) && now < lit {
                host.record(|| Took::Wait(lit - now));
                return host.timer(lit - now, ());
            }
            self.next += 1;
            match step {
                Step::Compute(time) => return host.timer(time, ()),
                Step::Circuits(layer) => self.connect(layer, host),
                Step::Exchange { layer, back } => return self.exchange(layer, back, host),
            }
        }
        host.record(|| Took::Iteration(now - Time::ZERO));
    }

    fn exchange<H: Host<Trainer, Message>>(&mut self, layer: u32, back: bool, host: &mut H) {
        (self.senders, self.start) = (self.members.len() as u32, host.now());
        let of_server = self.members.len() / EXPERTS as usize;
        for (members, fibers) in self.members.chunks(of_server).zip(&self.fibers) {
            for member in members {
                let fibers = fibers.clone();
                let message = Message::Exchange {
                    layer,
                    back,
                    fibers,
                };
                host.send_message(*member, 0, BYTES, message);
            }
        }
    }

    /// each pair of servers has a circuit before one has 2, and most demand goes first
    fn connect<H: Host<Trainer, Message>>(&mut self, layer: u32, host: &mut H) {
        let circuits = self.circuits.as_mut();
        let Some(circuits) = circuits.filter(|there| there.layer != Some(layer)) else {
            return;
        };
        let of_server = circuits.fibers as usize;
        let mut fibers = vec![Vec::new(); EXPERTS as usize];
        let mut connections = vec![None; EXPERTS as usize * of_server];
        loop {
            let is_free = |server: u32| fibers[server as usize].len() < of_server;
            let pairs = (0..EXPERTS).flat_map(|a| (a + 1..EXPERTS).map(move |b| (a, b)));
            let pairs = pairs.filter(|(a, b)| is_free(*a) && is_free(*b));
            let Some((a, b)) = pairs.max_by_key(|(a, b)| {
                let demand = tokens(layer, *a, *b) + tokens(layer, *b, *a);
                let there = fibers[*a as usize].iter().filter(|peer| *peer == b).count() as u64;
                (there == 0, (demand << 16) / there.max(1))
            }) else {
                break;
            };
            let next = |server: u32| server as usize * of_server + fibers[server as usize].len();
            let (at_a, at_b) = (next(a), next(b));
            connections[at_a] = Some(at_b as u32);
            connections[at_b] = Some(at_a as u32);
            fibers[a as usize].push(b);
            fibers[b as usize].push(a);
        }
        self.fibers = fibers.into_iter().map(Arc::from).collect();
        circuits.layer = Some(layer);
        circuits.since = host.now() + circuits.takes;
        let connections: Connections = (0..).zip(connections).collect();
        host.connect(circuits.ocs, connections);
    }
}

impl Application<Message> for Trainer {
    /// a computation has ended, or the circuits are there
    type Timer = ();
    type Input = ();
    type Record = Took;

    const HANDLES_LINK_CHANGED: bool = false;

    fn input<H: Host<Trainer, Message>>(&mut self, (): (), host: &mut H) {
        self.advance(host);
    }

    fn timer<H: Host<Trainer, Message>>(&mut self, (): (), host: &mut H) {
        self.advance(host);
    }

    fn message<H: Host<Trainer, Message>>(&mut self, _: Source, _: Message, host: &mut H) {
        self.senders -= 1;
        if self.senders == 0 {
            let took = host.now() - self.start;
            host.record(|| Took::Exchange(took));
            self.advance(host);
        }
    }
}

#[derive(Clone, Copy)]
enum Fabric {
    MixNet { alpha: u32, delay: Duration },
    FatTree { over: u64 },
}

struct Scenario {
    fabric: Fabric,
    /// of a NIC
    speed: Speed,
    queues: Vec<Queue>,
    steps: Vec<Step>,
    seed: u64,
}

/// `speed` times `numerator / denominator`
fn scaled(speed: Speed, numerator: u64, denominator: u64) -> Speed {
    let ps = speed.time(8).as_ps() * denominator;
    Speed::per_8_bytes(Duration::from_ps((ps + numerator / 2) / numerator))
}

impl Scenario {
    /// `nic` makes the transport of a NIC from its speed and a number
    fn run<T>(&self, nic: impl Fn(Speed, u32) -> T) -> Result<(), Fail>
    where
        T: Transport,
        PerPort<T>: MessageHandler<Message>,
    {
        let (speed, queues) = (self.speed, &self.queues[..]);
        let link = |speed| Link::new(speed, PROPAGATION);
        // GPUs of a server that have a host of their own
        let apart = match self.fabric {
            Fabric::MixNet { .. } => 1,
            Fabric::FatTree { .. } => GPUS,
        };
        let trainer = |group: u32| HostId(SERVERS * apart + group);
        let member = |host: u32| {
            let (group, place) = (host / (EXPERTS * apart), host % (EXPERTS * apart));
            Either::First(Member {
                trainer: trainer(group),
                server: place / apart,
                gpus: GPUS / apart,
                peers: std::array::from_fn(|peer| {
                    HostId((group * EXPERTS + peer as u32) * apart + host % apart)
                }),
                flows: 0,
                unfinished: 0,
            })
        };
        let tree = |k, speed, over| FatTree {
            k,
            hosts_per_edge: k / 2,
            latency: Duration::ZERO,
            host_link: link(speed),
            fabric_link: link(scaled(speed, 1, over)),
            switch_queues: queues,
            host_queues: queues,
        };

        let mut network = Network::with_program(self.seed, Forwarding::<Message>::new());
        // a switch for what the trainers say
        let management = match self.fabric {
            Fabric::MixNet { alpha, .. } => {
                // what the NICs at the fat tree have together
                let electrical = scaled(speed, u64::from(GPUS - alpha), 1);
                let host = |host| {
                    let optical = (0..alpha).map(|_| nic(speed, host));
                    let nics = std::iter::once(nic(electrical, host)).chain(optical);
                    (PerPort::new(nics), member(host))
                };
                tree(4, electrical, 1).build(&mut network, host)?.edges[0]
            }
            Fabric::FatTree { over } => {
                let host = |host| (PerPort::new([nic(speed, host)]), member(host));
                tree(8, speed, over).build(&mut network, host)?.edges[0]
            }
        };
        for group in 0..GROUPS {
            let servers = group * EXPERTS..(group + 1) * EXPERTS;
            let circuits = match self.fabric {
                Fabric::MixNet { alpha, delay } => {
                    let ocs = network.ocs(delay);
                    network.detect_loss_of_signal(ocs, WhileDown::Hold)?;
                    let fiber = Link::new(speed, Duration::from_ns(500));
                    for server in servers.clone() {
                        for _ in 0..alpha {
                            network.fiber(HostId(server), ocs, fiber, queues, Duration::ZERO)?;
                        }
                    }
                    network.management_link(management, ocs, link(speed))?;
                    Some(Circuits {
                        ocs,
                        fibers: alpha,
                        // for the way of the command, and for the light to be seen
                        takes: delay + Duration::from_us(10),
                        layer: None,
                        since: Time::ZERO,
                    })
                }
                Fabric::FatTree { .. } => None,
            };
            let app = Trainer {
                members: (servers.start * apart..servers.end * apart)
                    .map(HostId)
                    .collect(),
                steps: self.steps.clone(),
                next: 0,
                circuits,
                fibers: vec![Arc::from([]); EXPERTS as usize],
                senders: 0,
                start: Time::ZERO,
            };
            let (nics, app) = (
                PerPort::new([nic(speed, trainer(group).0)]),
                Either::Second(app),
            );
            network.host(management, link(speed), (queues, queues), nics, app)?;
            network.start(Time::ZERO, trainer(group), Either::Second(()))?;
        }

        let (inputs, _) = network.build()?;
        let (mut run, mut trace) = (Parallel::new(inputs, 1), Vec::new());
        run.run(Time::MAX, &mut trace)?;
        let (mut iterations, mut exchanges, mut waits) = (Vec::new(), Vec::new(), Vec::new());
        for (_, _, record) in trace {
            match record {
                Record::App(Either::Second(Took::Iteration(time))) => iterations.push(time),
                Record::App(Either::Second(Took::Exchange(time))) => exchanges.push(time),
                Record::App(Either::Second(Took::Wait(time))) => waits.push(time),
                _ => {}
            }
        }
        if iterations.len() != GROUPS as usize {
            return Err("a group did not come to its end".into());
        }
        let ms = |time: &Duration| time.as_ps() as f64 / 1e9;
        let sum = |times: &[Duration]| times.iter().map(ms).fold(0.0, |sum, ms| sum + ms);
        println!(
            "{:.3} ms, {:.3} ms for an exchange, {:.3} ms without circuits, {} events",
            iterations.iter().map(ms).fold(0.0, f64::max),
            sum(&exchanges) / exchanges.len() as f64,
            sum(&waits) / f64::from(GROUPS),
            run.events()
        );
        Ok(())
    }
}

impl MessageHandler<Message> for PerPort<Tcp> {}
impl MessageHandler<Message> for PerPort<Uet> {}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let names = "fabric gbps alpha delay early layers expert attention over transport seed";
    let options = Options::new(&words, names)?;
    let us = |name, default| Ok::<_, Fail>(Duration::from_us(options.number(name, default)?));
    let layers = options.number("layers", 7)?.try_into()?;
    let (forward, backward) = match options.word("early") {
        None | Some("none") => (false, false),
        Some("backward") => (false, true),
        Some("both") => (true, true),
        Some(other) => return Err(format!("no early={other}").into()),
    };
    let (expert, attention) = (us("expert", 100_000)?, us("attention", 25_000)?);
    let steps = iteration(layers, expert, attention, Early { forward, backward });
    let fabric = match options.word("fabric") {
        None | Some("mixnet") => Fabric::MixNet {
            alpha: options.number("alpha", 6)?.try_into()?,
            delay: us("delay", 25_000)?,
        },
        Some("fat-tree") => Fabric::FatTree {
            over: options.number("over", 1)?,
        },
        Some(other) => return Err(format!("no fabric={other}").into()),
    };
    let is_possible = match fabric {
        Fabric::MixNet { alpha, .. } => (1..GPUS).contains(&alpha),
        Fabric::FatTree { over } => over > 0,
    };
    if layers == 0 || !is_possible {
        return Err("layers and over are at least 1, and alpha is from 1 to 7".into());
    }
    let speed = Speed::gbps(options.number("gbps", 100)?);
    let seed = options.number("seed", 1)?;
    let scenario = |queues| Scenario {
        fabric,
        speed,
        queues,
        steps,
        seed,
    };
    match options.word("transport") {
        None | Some("dctcp") => {
            let packets = |packets: u64| packets * u64::from(TCP.mss + TCP.header_size);
            let marking = Marking {
                kmin: packets(50),
                kmax: packets(50),
                pmax: Marking::ALWAYS,
                at: MarkAt::Dequeue,
                last_hop: true,
            };
            let queue = Queue {
                marking: Some(marking),
                ..Queue::new(packets(10_000))
            };
            scenario(vec![queue]).run(|_, _| Tcp::new(TCP, Algorithm::RENO))
        }
        Some("ue") => {
            let (rtt, packet) = (PROPAGATION * 14, u64::from(MSS + HEADER_SIZE));
            let bdp = speed.bytes(rtt);
            let marking = Marking {
                kmin: bdp / 5,
                kmax: bdp * 4 / 5,
                pmax: Marking::ALWAYS,
                at: MarkAt::Dequeue,
                last_hop: true,
            };
            let trimming = Trimming {
                size: HEADER_SIZE,
                class: 0,
                newest: true,
                last_hop: true,
            };
            let queues = vec![
                Queue::new(2 * bdp),
                Queue {
                    marking: Some(marking),
                    trimming: Some(trimming),
                    ..Queue::new(bdp.max(4 * packet))
                },
            ];
            scenario(queues).run(|speed, host| {
                let paths = Spray::new(SPRAYING, 64, Random::new(seed, host, 0));
                let control = Nscc::new(nscc(speed, rtt, true));
                Uet::new(uet(speed, bdp), control, paths)
            })
        }
        Some(other) => Err(format!("no transport={other}").into()),
    }
}
