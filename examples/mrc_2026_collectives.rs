//! collectives of 64 hosts with 400 Gb/s each, over MRC and over RoCEv2, as in Figures 16 and 17
//! of the MRC paper (arXiv 2605.04333):
//!   cargo run --release --features mimalloc --example mrc_2026_collectives -- ring|all-to-all [transport=roce] [mb=64] [permille=0]
//!
//! NICs drop `permille` in a thousand of the packets that come in, data and ACKs. transport is
//! mrc, on 4 planes of 100 Gb/s, or roce, on one of 400 Gb/s with ECMP, PFC, DCQCN, go-back-N
//! and an RTO of 7 ms, or of rto=.. us. there two hosts have qps=1 queue pairs, which take
//! messages of 1 MB in turn. prints the bytes that a host sends over the time until the last host has all it
//! needs. seed=1, threads=1

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::mrc_2026::{
    self, EVS, FABRIC_LINK_DELAY, HOST_LINK_DELAY, LATENCY, roce, spraying,
};
use margay::model::roce::dcqcn::Dcqcn;
use margay::model::uet::Nscc;
use margay::model::{
    Application, Flow, Host, HostId, LeafSpine, LeafSpineIds, Link, LossModel, Multipath, Network,
    Queue, Random, ReceivedFlow, Record, Roce, Speed, Transport, Uet,
};
use options::Options;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;

const T0S: u32 = 4;
/// of a plane
const T1S: u32 = 64;
const HOSTS_PER_T0: u32 = 16;
const HOSTS: u32 = T0S * HOSTS_PER_T0;

/// what one queue pair sends before the next has its turn
const MESSAGE: u64 = 1 << 20;

/// what a host does: in each round it sends a transfer to each of `to`, and as many come in. the
/// next round begins once all of them have arrived, at both ends
#[derive(Clone)]
struct Member {
    to: Vec<HostId>,
    rounds: u32,
    /// payload of a transfer
    bytes: u64,
    /// the T1 of each queue pair, those to one host together
    t1s: Vec<u32>,
    /// queue pairs that share a transfer, each time the next ones
    pairs: usize,
    round: u32,
    /// flows of all rounds
    sent: u32,
    arrived: u32,
}

/// all rounds are over
struct Completion;

impl Member {
    /// flows of a round
    fn flows(&self) -> u32 {
        (self.to.len() * self.pairs) as u32
    }

    fn begin<H: Host<Member>>(&mut self, host: &mut H) {
        let first = self.round as usize * self.pairs;
        let mut number = self.round * self.flows();
        let t1s = self.t1s.chunks(self.t1s.len() / self.to.len());
        for (dst, t1s) in self.to.iter().zip(t1s) {
            for pair in first..first + self.pairs {
                // the id modulo the number of T1s gives the T1
                let id = number * T1S + t1s[pair % t1s.len()];
                host.start(Flow::new(*dst, id, self.bytes / self.pairs as u64));
                number += 1;
            }
        }
    }

    fn advance<H: Host<Member>>(&mut self, host: &mut H) {
        let ended = (self.round + 1) * self.flows();
        if self.sent < ended || self.arrived < ended {
            return;
        }
        self.round += 1;
        if self.round == self.rounds {
            return host.record(|| Completion);
        }
        self.begin(host);
    }
}

impl Application for Member {
    type Timer = Infallible;
    type Input = ();
    type Record = Completion;

    fn input<H: Host<Member>>(&mut self, (): (), host: &mut H) {
        self.begin(host);
    }
    fn timer<H: Host<Member>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }
    fn sent<H: Host<Member>>(&mut self, _: Flow, host: &mut H) {
        self.sent += 1;
        self.advance(host);
    }
    fn received<H: Host<Member>>(&mut self, _: ReceivedFlow, host: &mut H) {
        self.arrived += 1;
        self.advance(host);
    }
}

fn link(speed: Speed, delay: Duration) -> Link {
    Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(speed, delay)
    }
}

/// one plane with ports of `speed`, and no queues yet
fn fabric(speed: Speed) -> LeafSpine<'static> {
    LeafSpine {
        leaves: T0S,
        spines: T1S,
        hosts_per_leaf: HOSTS_PER_T0,
        planes: 1,
        latency: LATENCY,
        host_link: link(speed, HOST_LINK_DELAY),
        fabric_link: link(speed, FABRIC_LINK_DELAY),
        switch_queues: &[],
        host_queues: &[],
    }
}

/// starts the collective, and returns when the last host is done
fn run<T>(
    (mut network, fabric): (Network<T, Member>, LeafSpineIds),
    planes: u32,
    loss: LossModel,
    threads: usize,
) -> Result<Duration, Fail>
where
    T: Transport,
{
    for host in &fabric.hosts {
        // what comes in at the NIC, so a packet meets it once, and its ACK once
        for port in 0..planes {
            let leaf = network.address(*host, port).ok_or("no such port")?;
            network.link_from(leaf)?.loss = loss;
        }
        network.start(Time::ZERO, *host, ())?;
    }
    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    Parallel::new(inputs, threads).run(Time::MAX, &mut trace)?;
    let done = trace.iter().filter_map(|(time, _, record)| match record {
        Record::App(Completion) => Some(*time),
        _ => None,
    });
    let done: Vec<Time> = done.collect();
    if done.len() != HOSTS as usize {
        return Err(format!("{} of {HOSTS} hosts are done", done.len()).into());
    }
    Ok(done.into_iter().max().ok_or("no hosts")? - Time::ZERO)
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (what, rest) = words.split_first().ok_or("ring or all-to-all")?;
    let names = "transport mb permille qps rto seed threads";
    let options = Options::new(rest, names)?;
    let number = |name, default| options.number(name, default);
    let (bytes, permille) = (number("mb", 64)? << 20, number("permille", 0)?);
    let loss = LossModel::Bernoulli(((permille << 32) / 1_000) as u32);
    let (seed, threads) = (number("seed", 1)?, number("threads", 1)? as usize);
    let mrc = match options.word("transport") {
        None | Some("roce") => false,
        Some("mrc") => true,
        Some(other) => return Err(format!("no transport={other}").into()),
    };
    let qps = if mrc { 1 } else { number("qps", 1)? };
    let transfer = bytes / u64::from(HOSTS);
    let (to, rounds): (fn(u32) -> Vec<HostId>, u32) = match what.as_str() {
        // the next one is under the next T0, so that every transfer crosses a T1
        "ring" => {
            let next = |host| match host + HOSTS_PER_T0 {
                next if next < HOSTS => vec![HostId(next)],
                last => vec![HostId((last - HOSTS + 1) % HOSTS_PER_T0)],
            };
            (next, 2 * (HOSTS - 1))
        }
        "all-to-all" => {
            let others = |host| (1..HOSTS).map(|by| HostId((host + by) % HOSTS)).collect();
            (others, 1)
        }
        _ => return Err("mrc_2026_collectives ring or all-to-all".into()),
    };
    let member = |host| {
        let (to, mut random) = (to(host), Random::new(seed, host, 7));
        let t1 = |_| random.below(T1S.into()) as u32;
        Member {
            t1s: (0..to.len() * qps as usize).map(t1).collect(),
            to,
            rounds,
            bytes: transfer,
            pairs: transfer.div_ceil(MESSAGE).min(qps) as usize,
            round: 0,
            sent: 0,
            arrived: 0,
        }
    };
    let took = if mrc {
        let port = Speed::gbps(100);
        let base_rtt = mrc_2026::base_rtt(port);
        let config = mrc_2026::mrc(base_rtt);
        let control = Nscc::new(mrc_2026::nscc(4, port, base_rtt));
        let mut network = Network::new(seed);
        network.multipath(Multipath::SourceRouting);
        let fabric = LeafSpine {
            planes: 4,
            switch_queues: &mrc_2026::queues(port),
            host_queues: &[Queue::new(u64::MAX); 3],
            ..fabric(port)
        };
        let fabric = fabric.build(&mut network, |host| {
            let random = Random::new(seed, host, 0);
            let spray = Spray::new(spraying(base_rtt), EVS / 4, random);
            (Uet::new(config, control.clone(), spray), member(host))
        })?;
        run((network, fabric), 4, loss, threads)?
    } else {
        let mut config = roce::ROCE;
        if options.word("rto").is_some() {
            config.rto = Some(Duration::from_us(number("rto", 0)?));
        }
        let speed = Speed::gbps(400);
        let control = Queue::new(u64::MAX);
        let data = Queue {
            marking: Some(roce::MARKING),
            ..control
        };
        let mut network = Network::new(seed);
        network.buffer(roce::BUFFER);
        // ECMP: a queue pair has a path at random, and keeps it
        network.multipath(Multipath::SourceRouting);
        let fabric = LeafSpine {
            switch_queues: &[control, data],
            host_queues: &[control; 2],
            ..fabric(speed)
        };
        let fabric = fabric.build(&mut network, |host| {
            (Roce::new(config, Dcqcn::new(roce::DCQCN)), member(host))
        })?;
        run((network, fabric), 1, loss, threads)?
    };
    let sent = transfer * u64::from(rounds) * to(0).len() as u64;
    println!(
        "{} MB, {permille} in 1,000 lost: {:.1} Gb/s, {:.3} ms",
        bytes >> 20,
        sent as f64 * 8_000.0 / took.as_ps() as f64,
        took.as_ps() as f64 / 1e9
    );
    Ok(())
}
