//! all-reduce on a torus, as De Sensi et al. compare Swing with others (NSDI 2024): a switch at each
//! host, with a link of 400 Gb/s to each of its neighbors:
//!   cargo run --release --features mimalloc --example swing_2024 -- 8x8 swing [kb=2,8192] [variant=bandwidth] [gbps=400] [threads=1]
//! prints for each size of the vector when the last host has it, and the goodput: its size over that
//! time. algorithms: swing, doubling (recursive doubling), mirrored (with a mirror image of itself, to
//! use all ports), bucket, and rings (2 Hamiltonian ones, in 2 dimensions). swing and those that double
//! have variants of least latency and of most bandwidth

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::swing_2024;
use margay::model::{
    Address, Application, Asic, Descriptor, Events, Flow, Host, HostId, Link, Network, Nic, Packet,
    Program, Queue, ReceivedFlow, Record, RoundRobin, Speed, Torus, Transport,
};
use options::Options;
use std::convert::Infallible;
use std::error::Error;
use std::sync::Arc;

const USAGE: &str =
    "usage: swing_2024 <shape> <algorithm> [bytes=32] [variant=] [gbps=] [threads=1]";

/// for links that lose nothing and keep packets in order: a flow is there once its last packet is. no
/// ACK and no window. a port sends one flow at a time
#[derive(Clone, Default)]
struct InOrder {
    /// by port
    sending: Vec<Option<Sending>>,
}

#[derive(Clone, Copy)]
struct Sending {
    flow: Flow,
    to: Address,
    /// bytes
    left: u64,
}

#[derive(Clone, Hash)]
struct Header {
    /// the flow whose last packet this is: its sender, id and tag
    ends: Option<(HostId, u32, u64)>,
}

impl Transport for InOrder {
    type Header = Header;
    type Timer = Infallible;
    type Record = Infallible;

    const FLOW_PORTS: bool = true;
    const USES_ALL_PORTS: bool = true;

    fn start<N: Nic<InOrder>>(&mut self, flow: Flow, nic: &mut N) {
        let port = flow.port.expect("every flow names its port");
        let to = nic.remote_address(port, flow.dst);
        let to = to.expect("a torus is one network");
        self.sending.resize(nic.ports() as usize, None);
        let left = flow.size;
        let before = self.sending[port as usize].replace(Sending { flow, to, left });
        assert!(before.is_none(), "a port sends one flow at a time");
        match nic.queue_length(port) {
            0 => self.port_idle(port, nic),
            // the last packet of the flow before
            _ => nic.notify_idle(port),
        }
    }

    fn port_idle<N: Nic<InOrder>>(&mut self, port: u32, nic: &mut N) {
        let sending = &mut self.sending[port as usize];
        let Some(Sending { flow, to, left }) = sending else {
            return;
        };
        let payload = (*left).min(swing_2024::PACKET.into()) as u32;
        *left -= u64::from(payload);
        let (flow, is_last) = (*flow, *left == 0);
        let ends = is_last.then_some((nic.host(), flow.id, flow.tag));
        let bytes = payload.next_multiple_of(swing_2024::FLIT);
        let packet = Packet::new(*to, nic.address(port), bytes, Header { ends });
        // half a ring may be more than 64 hops
        nic.send(port, Packet { ttl: 127, ..packet });
        match is_last {
            false => nic.notify_idle(port),
            true => {
                *sending = None;
                nic.sent(flow);
            }
        }
    }

    fn receive<N: Nic<InOrder>>(&mut self, _: u32, packet: Packet<Header>, nic: &mut N) {
        if let Some((src, id, tag)) = packet.header.ends {
            nic.received(ReceivedFlow::new(src, id, tag));
        }
    }

    fn timer<N: Nic<InOrder>>(&mut self, timer: Infallible, _: &mut N) {
        match timer {}
    }
}

/// every packet goes in the class of the port it came in at, and those of the hosts are one. where these
/// take turns a switch is as one with a queue at each input, and what a host sends gets no more of a
/// link than what comes through
#[derive(Clone)]
struct ByInput {
    /// ports of a switch that lead to others
    fabric_ports: u32,
}

impl<H> Program<H> for ByInput {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    const EVENTS: Events = Events::NONE.ingress();
    const PICKS_NEXT_HOPS: bool = false;

    fn ingress<X: Asic<H, ByInput>>(&mut self, from: u32, mut packet: Descriptor, asic: &mut X) {
        packet.set_class(from.min(self.fabric_ports) as u8);
        asic.forward(packet);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Algorithm {
    Swing,
    Doubling { mirrored: bool },
    Bucket,
    Rings,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Variant {
    /// every step sends the whole vector
    Latency,
    /// a reduce-scatter and an allgather
    Bandwidth,
}

/// who sends what to whom. a vector is divided among lanes, one for each port of a host. each lane
/// does a stage after the other, and a host begins a stage once all its lanes have ended the one before
struct Plan {
    shape: Vec<u32>,
    algorithm: Algorithm,
    variant: Variant,
    /// of 4 bytes, in the share of one lane
    elements: u64,
    /// by lane and step, the dimension along which two hosts exchange, and how often they have done
    /// so along it before
    exchanges: Vec<Vec<(usize, u32)>>,
    /// by lane of the rings, each host's successor there
    next: Vec<Vec<u32>>,
}

impl Plan {
    fn new(
        shape: &[u32],
        algorithm: Algorithm,
        variant: Variant,
        bytes: u64,
    ) -> Result<Plan, String> {
        let (dimensions, hosts) = (shape.len(), shape.iter().product::<u32>());
        let lanes = 2 * dimensions;
        let mut plan = Plan {
            shape: shape.to_vec(),
            algorithm,
            variant,
            elements: bytes / 4 / lanes as u64,
            exchanges: Vec::new(),
            next: Vec::new(),
        };
        if plan.elements == 0 {
            return Err(format!(
                "{bytes} bytes are less than an element for each of {lanes} ports"
            ));
        }
        match algorithm {
            Algorithm::Bucket => {}
            Algorithm::Rings => plan.next = plan.hamiltonian()?,
            Algorithm::Swing | Algorithm::Doubling { .. } => {
                if !shape.iter().all(|size| size.is_power_of_two()) {
                    return Err("this algorithm takes rings of 2, 4, 8 and so on".into());
                }
                // one all-reduce, of which each lane sends its share, or one for each lane
                let is_one = algorithm == Algorithm::Doubling { mirrored: false };
                let first = |lane| if is_one { 0 } else { lane % dimensions };
                plan.exchanges = (0..lanes)
                    .map(|lane| plan.exchanges_from(first(lane)))
                    .collect();
                let whole = if is_one { bytes / 4 } else { plan.elements };
                if whole < hosts.into() {
                    plan.variant = Variant::Latency;
                }
            }
        }
        Ok(plan)
    }

    /// one dimension after the other, from `first` on, without those that are done
    fn exchanges_from(&self, first: usize) -> Vec<(usize, u32)> {
        let dimensions = self.shape.len();
        let mut done = vec![0; dimensions];
        let steps: u32 = self.shape.iter().map(|size| size.ilog2()).sum();
        let mut exchanges = Vec::new();
        for step in 0..steps as usize {
            let mut candidates = (0..dimensions).map(|skip| (first + step + skip) % dimensions);
            let open = candidates.find(|along| done[*along] < self.shape[*along].ilog2());
            let along = open.expect("some dimension is left");
            exchanges.push((along, done[along]));
            done[along] += 1;
        }
        exchanges
    }

    /// 2 rings through all hosts that share no link, each in both directions, as in HammingMesh
    /// (Hoefler et al., SC 2022)
    fn hamiltonian(&self) -> Result<Vec<Vec<u32>>, String> {
        let &[rows, columns] = &self.shape[..] else {
            return Err("rings take 2 dimensions".into());
        };
        if !rows.is_multiple_of(columns) {
            return Err(format!("rings take rows of a size that divides {rows}"));
        }
        let hosts = rows * columns;
        let turns = |at: u32| at % columns + (columns - 1) * (at / columns);
        let along_rows = |at: u32| (at / columns) * columns + turns(at) % columns;
        let along_columns = |at: u32| turns(at) % rows * columns + at / columns % columns;
        let rings: [Vec<u32>; 2] = [
            (0..hosts).map(along_rows).collect(),
            (0..hosts).map(along_columns).collect(),
        ];
        let mut next = Vec::new();
        for mut ring in rings {
            for _ in 0..2 {
                let mut after = vec![0; hosts as usize];
                for (at, host) in ring.iter().enumerate() {
                    after[*host as usize] = ring[(at + 1) % ring.len()];
                }
                next.push(after);
                ring.reverse();
            }
        }
        Ok(next)
    }

    fn hosts(&self) -> u32 {
        self.shape.iter().product()
    }

    fn lanes(&self) -> usize {
        2 * self.shape.len()
    }

    fn stages(&self) -> usize {
        match (self.algorithm, self.variant) {
            (Algorithm::Bucket, _) => 2 * self.shape.len(),
            (Algorithm::Rings, _) => 1,
            (_, Variant::Latency) => self.exchanges[0].len(),
            (_, Variant::Bandwidth) => 2 * self.exchanges[0].len(),
        }
    }

    /// messages of `lane` in `stage`
    fn steps(&self, stage: usize, lane: usize) -> u32 {
        match self.algorithm {
            Algorithm::Bucket => self.shape[self.bucket(stage, lane).0] - 1,
            Algorithm::Rings => 2 * (self.hosts() - 1),
            _ => 1,
        }
    }

    /// the dimension of `lane` in `stage`, and how many elements it reduces or gathers there
    fn bucket(&self, stage: usize, lane: usize) -> (usize, u64) {
        let dimensions = self.shape.len();
        let along = |stage: usize| (lane / 2 + stage) % dimensions;
        // an allgather goes back the way of the reduce-scatter
        let stage = stage.min(2 * dimensions - 1 - stage);
        let before = (0..stage).map(|stage| u64::from(self.shape[along(stage)]));
        (
            along(stage),
            before.fold(self.elements, |left, size| left / size),
        )
    }

    /// what a host sends in a step of a stage: to whom, and how many bytes
    fn message(&self, from: u32, stage: usize, lane: usize) -> (u32, u64) {
        let blocks = |elements: u64, hosts: u32| match elements / u64::from(hosts) {
            0 => elements,
            block => block,
        };
        let mirror = lane >= self.shape.len();
        let (to, elements) = match self.algorithm {
            Algorithm::Rings => {
                let to = self.next[lane][from as usize];
                (to, blocks(self.elements, self.hosts()))
            }
            Algorithm::Bucket => {
                let (along, elements) = self.bucket(stage, lane);
                let by = if lane.is_multiple_of(2) { 1 } else { -1 };
                let to = self.neighbor(from, along, |_| by);
                (to, blocks(elements, self.shape[along]))
            }
            Algorithm::Swing => {
                let ((along, before), elements) = self.exchange(stage, lane);
                let distance = (1 - (-2i64).pow(before + 1)) / 3;
                let forward = |at: i64| (at % 2 == 0) != mirror;
                let by = |at| if forward(at) { distance } else { -distance };
                (self.neighbor(from, along, by), elements)
            }
            Algorithm::Doubling { mirrored } => {
                let ((along, before), elements) = self.exchange(stage, lane);
                let by = |at: i64| match mirror && mirrored {
                    false => (at ^ 1 << before) - at,
                    true => at - (at ^ 1 << before),
                };
                (self.neighbor(from, along, by), elements)
            }
        };
        (to, 4 * elements)
    }

    /// with whom two hosts exchange in `stage`, and how many elements
    fn exchange(&self, stage: usize, lane: usize) -> ((usize, u32), u64) {
        let exchanges = &self.exchanges[lane];
        // an allgather goes back the way of the reduce-scatter
        let step = stage.min(self.stages() - 1 - stage);
        match self.variant {
            Variant::Latency => (exchanges[stage], self.elements),
            Variant::Bandwidth => (exchanges[step], self.elements >> (step + 1)),
        }
    }

    /// the host `by(at)` further along a dimension, where `at` is the coordinate of `host`
    fn neighbor(&self, host: u32, along: usize, by: impl Fn(i64) -> i64) -> u32 {
        let stride: u32 = self.shape[along + 1..].iter().product();
        let size = self.shape[along];
        let at = host / stride % size;
        let to = (i64::from(at) + by(at.into())).rem_euclid(size.into()) as u32;
        host - at * stride + to * stride
    }
}

/// one host of an all-reduce
#[derive(Clone)]
struct Member {
    plan: Arc<Plan>,
    stage: usize,
    /// lanes that have not ended the stage
    open: usize,
    lanes: Vec<Lane>,
    flows: u32,
}

#[derive(Clone, Copy, Default)]
struct Lane {
    /// the messages before the one that it sends and the one that it waits for
    before: u64,
    /// steps of the stage
    left: u32,
    has_sent: bool,
    /// bit `n`: message `before + n` has come
    arrived: u64,
}

impl Member {
    fn new(plan: Arc<Plan>) -> Member {
        Member {
            stage: 0,
            open: 0,
            lanes: vec![Lane::default(); plan.lanes()],
            flows: 0,
            plan,
        }
    }

    fn begin<H: Host<Member>>(&mut self, host: &mut H) {
        self.open = self.lanes.len();
        for lane in 0..self.lanes.len() {
            self.lanes[lane].left = self.plan.steps(self.stage, lane);
            self.send(lane, host);
        }
    }

    fn send<H: Host<Member>>(&mut self, lane: usize, host: &mut H) {
        let (to, bytes) = self.plan.message(host.id().0, self.stage, lane);
        let number = self.lanes[lane].before;
        host.start(Flow {
            port: Some(lane as u32),
            tag: number * self.lanes.len() as u64 + lane as u64,
            ..Flow::new(HostId(to), self.flows, bytes.max(1))
        });
        self.flows += 1;
    }

    /// goes on with `lane` if its step has ended
    fn advance<H: Host<Member>>(&mut self, lane: usize, host: &mut H) {
        let Lane {
            before,
            left,
            has_sent,
            arrived,
        } = &mut self.lanes[lane];
        if !*has_sent || *arrived & 1 == 0 {
            return;
        }
        *before += 1;
        *left -= 1;
        *has_sent = false;
        *arrived >>= 1;
        if *left > 0 {
            return self.send(lane, host);
        }
        self.open -= 1;
        if self.open > 0 {
            return;
        }
        self.stage += 1;
        match self.stage < self.plan.stages() {
            true => self.begin(host),
            false => host.record(|| ()),
        }
    }
}

impl Application for Member {
    type Timer = Infallible;
    type Input = ();
    type Record = ();

    fn input<H: Host<Member>>(&mut self, (): (), host: &mut H) {
        self.begin(host);
    }

    fn timer<H: Host<Member>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn sent<H: Host<Member>>(&mut self, flow: Flow, host: &mut H) {
        let lane = flow.tag as usize % self.lanes.len();
        self.lanes[lane].has_sent = true;
        self.advance(lane, host);
    }

    fn received<H: Host<Member>>(&mut self, flow: ReceivedFlow, host: &mut H) {
        let lane = flow.tag as usize % self.lanes.len();
        let ahead = flow.tag / self.lanes.len() as u64 - self.lanes[lane].before;
        assert!(ahead < 64, "a neighbor is {ahead} steps ahead");
        self.lanes[lane].arrived |= 1 << ahead;
        self.advance(lane, host);
    }
}

fn run(plan: Plan, gbps: u64, threads: usize) -> Result<Duration, Box<dyn Error>> {
    let plan = Arc::new(plan);
    let link = Link {
        speed: Speed::gbps(gbps),
        ..swing_2024::LINK
    };
    let fabric_ports = plan.lanes() as u32;
    let in_turn = Queue {
        round_robin: Some(RoundRobin::Packet),
        ..Queue::new(u64::MAX)
    };
    let fabric = Torus {
        shape: &plan.shape,
        links_per_host: fabric_ports,
        host_link: link,
        fabric_link: link,
        switch_queues: &vec![in_turn; fabric_ports as usize + 1],
        ..swing_2024::FABRIC
    };
    let mut network = Network::with_program(1, ByInput { fabric_ports });
    network.cut_through(swing_2024::FLIT);
    network.multipath(swing_2024::MULTIPATH);
    let member = |_| (InOrder::default(), Member::new(plan.clone()));
    let ids = fabric.build(&mut network, member)?;
    for host in &ids.hosts {
        network.start(Time::ZERO, *host, ())?;
    }
    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    Parallel::new(inputs, threads).run(Time::MAX, &mut trace)?;
    let ends = trace.iter().filter_map(|(time, _, record)| match record {
        Record::App(()) => Some(*time),
        _ => None,
    });
    let ends: Vec<_> = ends.collect();
    match ends.iter().max() {
        Some(last) if ends.len() == ids.hosts.len() => Ok(last.since(Time::ZERO)),
        _ => Err(format!("{} of {} hosts have ended", ends.len(), ids.hosts.len()).into()),
    }
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [shape, algorithm, rest @ ..] = &args[..] else {
        return Err(USAGE.into());
    };
    let shape: Vec<u32> = (shape.split('x').map(str::parse)).collect::<Result<_, _>>()?;
    let algorithm = match algorithm.as_str() {
        "swing" => Algorithm::Swing,
        "doubling" => Algorithm::Doubling { mirrored: false },
        "mirrored" => Algorithm::Doubling { mirrored: true },
        "bucket" => Algorithm::Bucket,
        "rings" => Algorithm::Rings,
        other => return Err(format!("no algorithm {other}").into()),
    };
    let options = Options::new(rest, "bytes variant gbps threads")?;
    let variant = match options.word("variant").unwrap_or("bandwidth") {
        "latency" => Variant::Latency,
        "bandwidth" => Variant::Bandwidth,
        other => return Err(format!("no variant {other}").into()),
    };
    let gbps = options.number("gbps", 400)?;
    let threads = options.number("threads", 1)? as usize;
    for bytes in options.word("bytes").unwrap_or("32").split(',') {
        let bytes: u64 = bytes.parse()?;
        let time = run(Plan::new(&shape, algorithm, variant, bytes)?, gbps, threads)?;
        let ps = time.as_ps() as f64;
        println!(
            "{bytes} bytes: {:.3} us, {:.2} Gb/s",
            ps / 1e6,
            bytes as f64 * 8e3 / ps
        );
    }
    Ok(())
}
