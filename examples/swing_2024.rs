//! all-reduce on a torus, as De Sensi et al. compare Swing with 4 others (NSDI 2024): a switch at each
//! host, with a link of 400 Gb/s to each of its neighbors:
//!   cargo run --release --features mimalloc --example swing_2024 -- 8x8 swing [bytes=32,8192] [variant=bandwidth] [gbps=400] [threads=1]
//! prints for each size of the vector when the last host has it, and the goodput: the size over that
//! time. algorithms: swing, doubling (recursive doubling), mirrored (the same with all ports, by a
//! mirror image for each dimension), bucket, and rings (2 Hamiltonian ones, on 2 dimensions). the
//! first 3 have a variant for latency and one for bandwidth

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

/// what a lane does in one stage: so many messages of so many elements of 4 bytes, each sent once the
/// one before has left and one has come in its place
#[derive(Clone)]
struct Stage {
    to: To,
    steps: u32,
    elements: u64,
}

#[derive(Clone)]
enum To {
    /// the host `distance` further along a dimension, or as far back if this bit of the own
    /// coordinate is set
    Along {
        dimension: usize,
        distance: i64,
        turns: Option<u32>,
    },
    /// by host
    Next(Arc<[u32]>),
}

/// an all-reduce: by lane, its stages. there is a lane for each port of a host, and a host begins a
/// stage once all its lanes have ended the one before
struct Plan {
    shape: Vec<u32>,
    lanes: Vec<Vec<Stage>>,
}

impl Plan {
    /// `is_short`: the variant of least latency, whose every step sends the whole vector. the other
    /// has a reduce-scatter and an allgather that goes back the same way. swing, doubling and
    /// mirrored take it too for a vector with less than an element for each host, as the authors do
    fn new(shape: &[u32], algorithm: &str, is_short: bool, bytes: u64) -> Result<Plan, String> {
        let hosts: u32 = shape.iter().product();
        let count = 2 * shape.len();
        let share = bytes / 4 / count as u64;
        if share == 0 {
            return Err(format!(
                "{bytes} bytes are not an element for each of {count} ports"
            ));
        }
        let lanes = 0..count;
        let there_and_back = |mut stages: Vec<Stage>| {
            let back: Vec<_> = stages.iter().rev().cloned().collect();
            stages.extend(back);
            stages
        };
        let lanes = match algorithm {
            "rings" => hamiltonian(shape)?
                .map(|next| {
                    vec![Stage {
                        to: To::Next(next.into()),
                        steps: 2 * (hosts - 1),
                        elements: block(share, hosts),
                    }]
                })
                .collect(),
            "bucket" => lanes
                .map(|lane| there_and_back(bucket(shape, lane, share)))
                .collect(),
            "swing" | "doubling" | "mirrored" => {
                if !shape.iter().all(|size| size.is_power_of_two()) {
                    return Err("this algorithm takes rings of 2, 4, 8 and so on".into());
                }
                // one all-reduce that all lanes share, or one for each
                let whole = if algorithm == "doubling" {
                    bytes / 4
                } else {
                    share
                };
                let is_short = is_short || whole < hosts.into();
                let stages = |lane| {
                    let mut stages = pairwise(shape, algorithm, lane, share);
                    if is_short {
                        return stages;
                    }
                    for (step, stage) in (1..).zip(&mut stages) {
                        stage.elements >>= step;
                    }
                    there_and_back(stages)
                };
                lanes.map(stages).collect()
            }
            other => return Err(format!("no algorithm {other}")),
        };
        Ok(Plan {
            shape: shape.to_vec(),
            lanes,
        })
    }

    /// what `host` sends in each step of a stage: to whom, and how many bytes
    fn message(&self, host: u32, lane: usize, stage: usize) -> (u32, u64) {
        let Stage { to, elements, .. } = &self.lanes[lane][stage];
        let to = match to {
            To::Next(next) => next[host as usize],
            To::Along {
                dimension,
                distance,
                turns,
            } => {
                let stride: u32 = self.shape[dimension + 1..].iter().product();
                let size = self.shape[*dimension];
                let at = host / stride % size;
                let turns = turns.is_some_and(|bit| at >> bit & 1 == 1);
                let distance = if turns { -distance } else { *distance };
                let to = (i64::from(at) + distance).rem_euclid(size.into()) as u32;
                host - at * stride + to * stride
            }
        };
        (to, 4 * elements)
    }
}

/// of a vector that `hosts` divide among them. one with less than an element for each stays whole
fn block(elements: u64, hosts: u32) -> u64 {
    match elements / u64::from(hosts) {
        0 => elements,
        block => block,
    }
}

/// a reduce-scatter around a ring of each dimension, one after the other
fn bucket(shape: &[u32], lane: usize, share: u64) -> Vec<Stage> {
    let mut left = share;
    let dimensions = (0..shape.len()).map(|stage| (lane / 2 + stage) % shape.len());
    let stage = |dimension: usize| {
        let elements = block(left, shape[dimension]);
        left /= u64::from(shape[dimension]);
        Stage {
            to: To::Along {
                dimension,
                distance: if lane.is_multiple_of(2) { 1 } else { -1 },
                turns: None,
            },
            steps: shape[dimension] - 1,
            elements,
        }
    };
    dimensions.map(stage).collect()
}

/// two hosts exchange in each stage, one dimension after the other as long as they are not done
fn pairwise(shape: &[u32], algorithm: &str, lane: usize, elements: u64) -> Vec<Stage> {
    let dimensions = shape.len();
    // the second half of the lanes is the mirror image of the first
    let (first, sign) = match algorithm {
        "doubling" => (0, 1),
        _ => (lane % dimensions, if lane < dimensions { 1 } else { -1 }),
    };
    let mut done = vec![0; dimensions];
    let stage = |step: u32| {
        let mut candidates =
            (0..dimensions).map(|skip| (first + step as usize + skip) % dimensions);
        let left = candidates.find(|along| done[*along] < shape[*along].ilog2());
        let dimension = left.expect("a dimension is left");
        let before = done[dimension];
        done[dimension] += 1;
        let (distance, turns) = match algorithm {
            "swing" => ((1 - (-2i64).pow(before + 1)) / 3, 0),
            _ => (1 << before, before),
        };
        Stage {
            to: To::Along {
                dimension,
                distance: sign * distance,
                turns: Some(turns),
            },
            steps: 1,
            elements,
        }
    };
    (0..shape.iter().map(|size| size.ilog2()).sum())
        .map(stage)
        .collect()
}

/// each host's successor on 2 rings through all hosts that share no link, in both directions, as in
/// HammingMesh (Hoefler et al., SC 2022)
fn hamiltonian(shape: &[u32]) -> Result<impl Iterator<Item = Vec<u32>>, String> {
    let &[rows, columns] = shape else {
        return Err("rings take 2 dimensions".into());
    };
    if !rows.is_multiple_of(columns) {
        return Err(format!("rings take rows of a size that divides {rows}"));
    }
    let turns = move |at: u32| at % columns + (columns - 1) * (at / columns);
    let along_rows = move |at: u32| at / columns * columns + turns(at) % columns;
    let along_columns = move |at: u32| turns(at) % rows * columns + at / columns % columns;
    let ring = move |lane: u32| -> Vec<u32> {
        let at = |place| {
            if lane < 2 {
                along_rows(place)
            } else {
                along_columns(place)
            }
        };
        (0..rows * columns).map(at).collect()
    };
    let next = move |lane: u32| {
        let mut ring = ring(lane);
        if lane % 2 == 1 {
            ring.reverse();
        }
        let mut next = vec![0; ring.len()];
        for (host, after) in ring.iter().zip(ring.iter().cycle().skip(1)) {
            next[*host as usize] = *after;
        }
        next
    };
    Ok((0..4).map(next))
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
            lanes: vec![Lane::default(); plan.lanes.len()],
            flows: 0,
            plan,
        }
    }

    fn begin<H: Host<Member>>(&mut self, host: &mut H) {
        self.open = self.lanes.len();
        for lane in 0..self.lanes.len() {
            self.lanes[lane].left = self.plan.lanes[lane][self.stage].steps;
            self.send(lane, host);
        }
    }

    fn send<H: Host<Member>>(&mut self, lane: usize, host: &mut H) {
        let (to, bytes) = self.plan.message(host.id().0, lane, self.stage);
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
        match self.stage < self.plan.lanes[0].len() {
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

fn run(plan: Plan, options: &Options) -> Result<Duration, Box<dyn Error>> {
    let plan = Arc::new(plan);
    let link = Link {
        speed: Speed::gbps(options.number("gbps", 400)?),
        ..swing_2024::LINK
    };
    let fabric_ports = plan.lanes.len() as u32;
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
    let threads = options.number("threads", 1)? as usize;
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
    let options = Options::new(rest, "bytes variant gbps threads")?;
    let is_short = match options.word("variant").unwrap_or("bandwidth") {
        "latency" => true,
        "bandwidth" => false,
        other => return Err(format!("no variant {other}").into()),
    };
    for bytes in options.word("bytes").unwrap_or("32").split(',') {
        let bytes: u64 = bytes.parse()?;
        let time = run(Plan::new(&shape, algorithm, is_short, bytes)?, &options)?;
        let ps = time.as_ps() as f64;
        let goodput = bytes as f64 * 8e3 / ps;
        println!("{bytes} bytes: {:.3} us, {goodput:.2} Gb/s", ps / 1e6);
    }
    Ok(())
}
