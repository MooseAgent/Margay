//! load balancing for RDMA: ConWeave (Song et al., SIGCOMM 2023), and ECMP, LetFlow, CONGA and
//! DRILL beside it, under DCQCN, as conweave-ns3 has them:
//!   cargo run --release --features mimalloc --example conweave_2023 -- flows [load=50] [us=5000]
//!   cargo run --release --features mimalloc --example conweave_2023 -- fabric FLOWS [lb=conweave] [loss=irn] [ns=0]
//!   cargo run --release --features mimalloc --example conweave_2023 -- table FILE...
//!
//! the fabric has 128 hosts at 100 Gb/s on 8 leaves and 8 spines. seed=1.
//! flows: writes Poisson flows with sizes of a storage cluster at Alibaba, which load the links
//! between leaves and spines to `load` percent, in the format of the HPCC authors' simulator.
//! fabric: runs them. lb is ecmp, letflow, conga, drill or conweave. loss is irn, without PFC, or
//! roce, go-back-N with PFC. prints for each flow what that simulator does: source, destination,
//! bytes, start, FCT and the least FCT there can be, in ns. threads=1. `ns=1` has links as fast
//! as there, where time is in whole ns: 1,048 bytes take 83.
//! table: prints the FCT slowdown from such files together

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::conweave_ns3_236a801::{self as preset, FABRIC, LINK};
use margay::model::program::Program;
use margay::model::program::conga::Conga;
use margay::model::program::conweave::{ConWeave, Counters};
use margay::model::program::drill::Drill;
use margay::model::program::flowlet::{FlowletTable, LetFlow};
use margay::model::roce::dcqcn::Dcqcn;
use margay::model::roce::{self, Config};
use margay::model::workload::{self, Arrival};
use margay::model::{
    Device, Flow, LeafSpine, Link, MessageHandler, Multipath, Network, Queue, Rate, Record, Roce,
    Speed,
};
use options::Options;
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::error::Error;

type Fail = Box<dyn Error>;
type Header = roce::Header<()>;

/// how many, then source, destination, priority group, port, bytes and the start in seconds
fn write_flows(options: &Options) -> Result<(), Fail> {
    // of the uplinks of a leaf
    let uplinks = Rate::of(LINK.speed).0 / 100 * options.number("load", 50)? * FABRIC.spines as u64;
    let offered = Rate(uplinks / u64::from(FABRIC.hosts_per_leaf));
    let until = Time::ZERO + Duration::from_us(options.number("us", 5_000)?);
    let (seed, hosts) = (
        options.number("seed", 1)?,
        FABRIC.leaves * FABRIC.hosts_per_leaf,
    );
    let flows = workload::poisson(seed, hosts, preset::ALI_STORAGE, offered, until);
    println!("{}", flows.len());
    for Arrival {
        start,
        src,
        dst,
        size,
    } in flows
    {
        // that simulator needs time zero to be longer ago than `CONWEAVE.inactive`
        let start = start.as_ps() as f64 / 1e12 + 1e-3;
        println!("{src} {dst} 3 100 {size} {start:.9}");
    }
    Ok(())
}

/// source, destination, bytes, and the start in ns, in order of time
fn read_flows(text: &str) -> Result<Vec<(u32, u32, u64, u64)>, Fail> {
    let mut lines = text.lines();
    let count: usize = lines.next().ok_or("no flows")?.trim().parse()?;
    let flow = |line: &str| -> Result<_, Fail> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [src, dst, _, _, size, start] = words[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        let start = (start.parse::<f64>()? * 1e9).round() as u64;
        Ok((src.parse()?, dst.parse()?, size.parse()?, start))
    };
    let mut flows = lines.map(flow).collect::<Result<Vec<_>, _>>()?;
    if flows.len() != count {
        return Err(format!("{} flows, and the first line says {count}", flows.len()).into());
    }
    flows.sort_by_key(|(.., start)| *start);
    Ok(flows)
}

/// `EcmpHash` in its `switch-node.cc`, which is MurmurHash3
fn ecmp_hash(words: [u32; 3], seed: u32) -> u32 {
    let mut hash = seed;
    for word in words {
        let word = word.wrapping_mul(0xcc9e_2d51).rotate_left(15);
        hash ^= word.wrapping_mul(0x1b87_3593);
        hash = hash
            .rotate_left(13)
            .wrapping_mul(5)
            .wrapping_add(0xe654_6b64);
    }
    hash ^= 12;
    hash = (hash ^ (hash >> 16)).wrapping_mul(0x85eb_ca6b);
    hash = (hash ^ (hash >> 13)).wrapping_mul(0xc2b2_ae35);
    hash ^ (hash >> 16)
}

struct Fabric<'a> {
    flows: Vec<(u32, u32, u64, u64)>,
    config: Config,
    options: &'a Options,
}

impl Fabric<'_> {
    /// `look`: at the program of each leaf, every 10 us while flows start and at the end
    fn run<S>(&self, program: S, mut look: impl FnMut(usize, &S)) -> Result<(), Fail>
    where
        S: Program<Header>,
        S: Program<Header>,
        Roce<Dcqcn>: MessageHandler<S::Message>,
    {
        let Fabric {
            config, options, ..
        } = *self;
        let mut network = Network::with_program(options.number("seed", 1)?, program);
        network.buffer(match config.irn {
            Some(_) => preset::lossy(9 << 20),
            None => preset::lossless(9 << 20),
        });
        // ECMP gives a flow the path that is its id modulo their number
        if !S::SELECTS_NEXT_HOPS {
            network.multipath(Multipath::SourceRouting);
        }
        let line = Queue::new(u64::MAX);
        let marking = Some(preset::MARKING);
        let queues = [line, Queue { marking, ..line }];
        let link = match options.number("ns", 0)? {
            0 => LINK,
            _ => {
                let bytes = u64::from(config.mss + config.header_size);
                let ns = LINK.speed.time(bytes).as_ps() / 1_000;
                let byte = Duration::from_ps((ns * 1_000 + bytes / 2) / bytes);
                Link::new(Speed::per_byte(byte), LINK.delay)
            }
        };
        let fabric = LeafSpine {
            host_link: link,
            fabric_link: link,
            switch_queues: &queues,
            ..FABRIC
        };
        let fabric = fabric.build(&mut network, |_| {
            (Roce::new(config, Dcqcn::new(preset::DCQCN)), ())
        })?;
        let (spines, per_leaf) = (FABRIC.spines, FABRIC.hosts_per_leaf);
        let hosts = FABRIC.leaves * per_leaf;
        // it counters the flows from each host and to each for the ports of UDP
        let (mut from, mut to) = (vec![0; hosts as usize], vec![0; hosts as usize]);
        for (place, (src, dst, size, start)) in (0..).zip(self.flows.iter().copied()) {
            let (from, to) = (&mut from[src as usize], &mut to[dst as usize]);
            let ports = (10_000 + *from) | (100 + *to) << 16;
            (*from, *to) = (*from + 1, *to + 1);
            let address = |host: u32| 0x0b00_0001 + (host << 8);
            let leaf = hosts + src / per_leaf;
            let path = ecmp_hash([address(src), address(dst), ports], leaf) % spines;
            let (id, dst) = (place * spines + path, fabric.hosts[dst as usize]);
            let at = Time::ZERO + Duration::from_ns(start);
            network.start(at, fabric.hosts[src as usize], Flow::new(dst, id, size))?;
        }
        let (inputs, nodes) = network.build()?;
        let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);
        let mut trace = Vec::new();
        let last = self.flows.last().map_or(0, |flow| flow.3);
        let looks = (10..last / 1_000).step_by(10);
        let looks = looks.map(|us| Time::ZERO + Duration::from_us(us));
        for until in looks.chain([Time::MAX]) {
            run.run(until, &mut trace)?;
            for (leaf, at) in fabric.leaves.iter().enumerate() {
                let node = nodes.switches[at.0 as usize];
                let node: &Device<Roce<Dcqcn>, (), S> = run.node(node);
                look(leaf, node.switch().ok_or("not a switch")?.program());
            }
        }
        self.report(&trace);
        Ok(())
    }

    fn report<P>(&self, trace: &[(Time, NodeId, Record<roce::Record, Infallible, P>)]) {
        let (spines, per_leaf) = (FABRIC.spines, FABRIC.hosts_per_leaf);
        let (mut lost, mut again, mut timed_out) = (0, 0, 0);
        for (.., record) in trace {
            let &Record::Transport(roce::Record::Completion {
                flow,
                fct,
                retransmits,
                timeouts,
                ..
            }) = record
            else {
                lost += u32::from(matches!(record, Record::Loss(_)));
                continue;
            };
            (again, timed_out) = (again + retransmits, timed_out + timeouts);
            let (src, dst, size, start) = self.flows[(flow / spines) as usize];
            let links = if src / per_leaf == dst / per_leaf {
                2
            } else {
                4
            };
            // as that simulator has it: a full packet at each hop, and every byte on one link
            let (mss, header) = (
                u64::from(self.config.mss),
                u64::from(self.config.header_size),
            );
            let hop = LINK.delay * 2 + LINK.speed.time(mss);
            let least = hop * links + LINK.speed.time(size + size.div_ceil(mss) * header);
            let ns = |time: Duration| time.as_ps() / 1_000;
            println!("{src} {dst} {size} {start} {} {}", ns(fct), ns(least));
        }
        eprintln!("{lost} packets lost, {again} sent again, {timed_out} timeouts");
    }
}

/// `percent` of the values are no higher
fn percentile(of: &mut [f64], percent: f64) -> f64 {
    of.sort_by(f64::total_cmp);
    let place = of.len().saturating_sub(1) as f64 * percent / 100.0;
    of.get(place as usize).copied().unwrap_or(f64::NAN)
}

fn fabric(file: &str, options: &Options) -> Result<(), Fail> {
    let fabric = Fabric {
        flows: read_flows(&std::fs::read_to_string(file)?)?,
        config: match options.word("loss") {
            None | Some("irn") => preset::IRN,
            Some("roce") => preset::ROCE,
            Some(other) => return Err(format!("no loss={other}").into()),
        },
        options,
    };
    let flowlets = || FlowletTable::new(preset::FLOWLET_GAP, 1 << 16);
    match options.word("lb") {
        Some("ecmp") => fabric.run((), |_, _| {}),
        Some("letflow") => fabric.run(LetFlow(flowlets()), |_, _| {}),
        Some("conga") => fabric.run(Conga::new(preset::CONGA, flowlets()), |_, _| {}),
        Some("drill") => fabric.run(Drill::new(2, 1), |_, _| {}),
        None | Some("conweave") => {
            // of a port to a host the flows held there, and of a leaf the bytes
            let (mut flows, mut bytes) = (Vec::new(), Vec::new());
            let mut counters = [Counters::default(); FABRIC.leaves as usize];
            fabric.run(ConWeave::new(preset::CONWEAVE), |leaf, program| {
                let (mut ports, mut held) = (BTreeMap::new(), 0);
                for (to, _, bytes) in program.held() {
                    *ports.entry(to).or_insert(0.0) += 1.0;
                    held += bytes;
                }
                flows.extend(ports.into_values());
                bytes.push(held as f64 / 1e3);
                counters[leaf] = program.counters();
            })?;
            let sum = |of: fn(&Counters) -> u64| counters.iter().map(of).sum::<u64>();
            eprintln!(
                "{} times on another path, {} packets held, until the TAIL {} times and too long {} times",
                sum(|counters| counters.rerouted),
                sum(|counters| counters.held),
                sum(|counters| counters.cleared),
                sum(|counters| counters.timeouts)
            );
            let [median, high, most] =
                [50.0, 99.0, 100.0].map(|percent| percentile(&mut flows, percent));
            eprintln!("flows held at a port with any: median {median}, 99% {high}, most {most}");
            let [high, higher, most] =
                [99.0, 99.9, 100.0].map(|percent| percentile(&mut bytes, percent));
            eprintln!("kB held at a leaf: 99% {high:.0}, 99.9% {higher:.0}, most {most:.0}");
            Ok(())
        }
        Some(other) => Err(format!("no lb={other}").into()),
    }
}

/// what `fabric` prints, from several files, as the FCT slowdown
fn table(files: &[&str], options: &Options) -> Result<(), Fail> {
    let warm = options.number("warm", 1_000)? * 1_000;
    let mut flows = Vec::new();
    for file in files {
        for line in std::fs::read_to_string(file)?.lines() {
            let words = line.split_whitespace().map(str::parse);
            let words = words.collect::<Result<Vec<u64>, _>>()?;
            let [_, _, size, start, fct, least] = words[..] else {
                return Err(format!("not a flow: {line}").into());
            };
            if start >= warm {
                flows.push((size, (fct as f64 / least as f64).max(1.0)));
            }
        }
    }
    // the BDP between leaves
    const BDP: u64 = 104_000;
    for (name, sizes) in [
        ("all", 0..=u64::MAX),
        ("up to 1 BDP", 0..=BDP),
        ("above", BDP + 1..=u64::MAX),
    ] {
        let of = flows.iter().filter(|flow| sizes.contains(&flow.0));
        let mut of: Vec<f64> = of.map(|flow| flow.1).collect();
        let mean = of.iter().sum::<f64>() / of.len() as f64;
        let [p50, p95, p99] = [50.0, 95.0, 99.0].map(|percent| percentile(&mut of, percent));
        println!(
            "{name:>11} {:7} flows: slowdown {mean:6.2} on average, 50% {p50:6.2}, 95% {p95:6.2}, 99% {p99:6.2}",
            of.len()
        );
    }
    Ok(())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match &words[..] {
        ["flows", rest @ ..] => write_flows(&Options::new(rest, "load us seed")?),
        ["fabric", file, rest @ ..] => {
            fabric(file, &Options::new(rest, "lb loss ns seed threads")?)
        }
        ["table", rest @ ..] => {
            let (files, rest): (Vec<_>, Vec<_>) = rest.iter().partition(|word| !word.contains('='));
            table(&files, &Options::new(&rest, "warm")?)
        }
        _ => Err("conweave_2023 flows, fabric FLOWS or table FILE...".into()),
    }
}
