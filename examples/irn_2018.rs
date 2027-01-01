//! IRN beside RoCEv2 with PFC (Mittal et al., SIGCOMM 2018):
//!   cargo run --release --features mimalloc --example irn_2018 -- fat-tree irn [load=70] [ms=100]
//!   cargo run --release --features mimalloc --example irn_2018 -- flows [load=40] [us=2000]
//!   cargo run --release --features mimalloc --example irn_2018 -- leaf-spine irn FLOWS [mib=1]
//! all take [seed=1], and those that simulate [threads=1]. for irn also roce, which is
//! go-back-N with PFC, and in the fat tree irn-pfc.
//!
//! fat-tree: the network and the workload of the paper, for `ms` milliseconds. prints mean
//! slowdown, mean FCT and 99th percentile FCT.
//!
//! flows: writes web search flows for the 128 hosts of conweave-ns3, in the format of the
//! HPCC authors' simulator. leaf-spine: runs them there, each on the path that conweave-ns3
//! gives it, with `mib` MiB of buffer. prints for each flow what that simulator does: source,
//! destination, size, start, FCT and the least FCT there can be, in nanoseconds

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::{conweave_ns3_236a801, hpcc_2019, irn_2018};
use margay::model::roce::FixedRate;
use margay::model::roce::{Config, Record as Told};
use margay::model::workload::{self, Arrival};
use margay::model::{Flow, Link, Multipath, Network, Rate, Record, Roce};
use options::Options;
use std::error::Error;

type Fail = Box<dyn Error>;
type Rocev2 = Roce<FixedRate>;

/// what became of a flow
struct Completion {
    fct: Duration,
    retransmits: u32,
    timeouts: u32,
}

/// by the flow's id, and how many packets were lost
fn run(
    network: Network<Rocev2>,
    (until, options): (Time, &Options),
) -> Result<(Vec<(u32, Completion)>, usize), Fail> {
    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    Parallel::new(inputs, options.number("threads", 1)? as usize).run(until, &mut trace)?;
    let lost = |(.., record): &&(_, _, _)| matches!(record, Record::Loss(_));
    let lost = trace.iter().filter(lost).count();
    let done = trace.into_iter().filter_map(|(.., record)| match record {
        Record::Transport(Told::Completion {
            flow,
            fct,
            retransmits,
            timeouts,
            ..
        }) => Some((
            flow,
            Completion {
                fct,
                retransmits,
                timeouts,
            },
        )),
        _ => None,
    });
    Ok((done.collect(), lost))
}

fn roce(config: Config, link: Link) -> Rocev2 {
    Roce::new(config, FixedRate(Rate::of(link.speed)))
}

/// the round trip of a packet over `hops` links and its ACK, and the time of the other bytes
fn least(config: Config, link: Link, hops: u64, size: u64) -> Duration {
    let (mss, header) = (u64::from(config.mss), u64::from(config.header_size));
    let first = size.min(mss) + header;
    let rest = size + size.div_ceil(mss) * header - first;
    let ack = link.speed.time(config.ack_size.into());
    (link.delay.times(2) + link.speed.time(first) + ack).times(hops) + link.speed.time(rest)
}

fn fat_tree(transport: &str, options: &Options) -> Result<(), Fail> {
    use irn_2018::{FABRIC, FLOW_SIZES, IRN, LINK, LOSSLESS, LOSSY, ROCE};
    let (config, buffer) = match transport {
        "irn" => (IRN, LOSSY),
        "roce" => (ROCE, LOSSLESS),
        // no timeouts: nothing is lost, and packets wait for longer than that
        "irn-pfc" => {
            let day = Duration::from_ms(86_400_000);
            let irn = IRN.irn.map(|irn| margay::model::roce::Irn {
                rto_low: day,
                ..irn
            });
            (
                Config {
                    rto: None,
                    irn,
                    ..IRN
                },
                LOSSLESS,
            )
        }
        other => return Err(format!("{other}: irn, roce or irn-pfc").into()),
    };
    let seed = options.number("seed", 1)?;
    let mut network = Network::new(seed);
    network.buffer(buffer);
    let tree = FABRIC.build(&mut network, |_| (roce(config, LINK), ()))?;
    let hosts = tree.hosts.len() as u32;
    let until = Time::ZERO + Duration::from_ms(options.number("ms", 100)?);
    let offered = Rate(Rate::of(LINK.speed).0 / 100 * options.number("load", 70)?);
    let flows = workload::poisson(seed, hosts, FLOW_SIZES, offered, until);
    for (
        id,
        Arrival {
            start,
            src,
            dst,
            size,
        },
    ) in (0..).zip(flows.iter().copied())
    {
        let dst = tree.hosts[dst as usize];
        network.start(start, tree.hosts[src as usize], Flow::new(dst, id, size))?;
    }
    let (done, lost) = run(network, (Time::MAX, options))?;
    let half = FABRIC.k / 2;
    let slowdown = |(flow, done): &(u32, Completion)| {
        let Arrival { src, dst, size, .. } = flows[*flow as usize];
        let hops = match (
            src / half == dst / half,
            src / half.pow(2) == dst / half.pow(2),
        ) {
            (true, _) => 2,
            (_, true) => 4,
            _ => 6,
        };
        done.fct.as_ps() as f64 / least(config, LINK, hops, size).as_ps() as f64
    };
    let mean = |values: &[f64]| values.iter().sum::<f64>() / values.len() as f64;
    let slowdowns: Vec<f64> = done.iter().map(slowdown).collect();
    let mut fcts: Vec<f64> = done
        .iter()
        .map(|(_, done)| done.fct.as_ps() as f64 / 1e9)
        .collect();
    fcts.sort_by(f64::total_cmp);
    let packets: u64 = flows
        .iter()
        .map(|flow| flow.size.div_ceil(config.mss.into()))
        .sum();
    println!(
        "{} of {} flows: mean slowdown {:.2}, FCT {:.2} ms, 99th percentile {:.1} ms, {:.1}% of the packets lost",
        done.len(),
        flows.len(),
        mean(&slowdowns),
        mean(&fcts),
        fcts.get(fcts.len() * 99 / 100).ok_or("no flows")?,
        100.0 * lost as f64 / packets as f64
    );
    Ok(())
}

/// writes flows in the format that `leaf_spine` reads: how many, then source, destination,
/// priority group, port, bytes and the start in seconds
fn write_flows(options: &Options) -> Result<(), Fail> {
    use conweave_ns3_236a801::{FABRIC, LINK};
    let offered = Rate(Rate::of(LINK.speed).0 / 100 * options.number("load", 40)?);
    let until = Time::ZERO + Duration::from_us(options.number("us", 2_000)?);
    let (seed, sizes) = (options.number("seed", 1)?, hpcc_2019::WEB_SEARCH);
    let hosts = FABRIC.leaves * FABRIC.hosts_per_leaf;
    let flows = workload::poisson(seed, hosts, sizes, offered, until);
    println!("{}", flows.len());
    for Arrival {
        start,
        src,
        dst,
        size,
    } in flows
    {
        let start = start.as_ps() as f64 / 1e12 + 1e-4;
        println!("{src} {dst} 3 100 {size} {start:.9}");
    }
    Ok(())
}

/// what `write_flows` writes, in order of time: source, destination, bytes, and the start in
/// nanoseconds
fn read_flows(text: &str, hosts: u32) -> Result<Vec<(u32, u32, u64, u64)>, Fail> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let count: usize = lines.next().ok_or("no flows")?.trim().parse()?;
    let flow = |line: &str| -> Result<_, Fail> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [src, dst, _, _, size, start] = words[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        let (src, dst): (u32, u32) = (src.parse()?, dst.parse()?);
        if src.max(dst) >= hosts {
            return Err(format!("no such host: {line}").into());
        }
        let start = (start.parse::<f64>()? * 1e9).round() as u64;
        Ok((src, dst, size.parse()?, start))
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

fn leaf_spine(transport: &str, flows: &str, options: &Options) -> Result<(), Fail> {
    use conweave_ns3_236a801::{FABRIC, IRN, LINK, ROCE, lossless, lossy};
    let (config, mib) = match transport {
        "irn" => (IRN, options.number("mib", 1)?),
        "roce" => (ROCE, options.number("mib", 9)?),
        other => return Err(format!("{other}: irn or roce").into()),
    };
    let mut network = Network::new(options.number("seed", 1)?);
    network.buffer(match config.irn {
        Some(_) => lossy(mib << 20),
        None => lossless(mib << 20),
    });
    // the path of a flow is its id modulo their number
    network.multipath(Multipath::SourceRouting);
    let fabric = FABRIC.build(&mut network, |_| (roce(config, LINK), ()))?;
    let spines = FABRIC.spines;
    let hosts = fabric.hosts.len() as u32;
    // it counts the flows from each host and to each for the ports of UDP
    let (mut from, mut to) = (vec![0; hosts as usize], vec![0; hosts as usize]);
    let mut started = Vec::new();
    for (src, dst, size, start) in read_flows(flows, hosts)? {
        let (from, to) = (&mut from[src as usize], &mut to[dst as usize]);
        let ports = (10_000 + *from) | (100 + *to) << 16;
        (*from, *to) = (*from + 1, *to + 1);
        let address = |host: u32| 0x0b00_0001 + (host << 8);
        let leaf = hosts + src / FABRIC.hosts_per_leaf;
        let path = ecmp_hash([address(src), address(dst), ports], leaf) % spines;
        let id = started.len() as u32 * spines + path;
        let dst = fabric.hosts[dst as usize];
        let at = Time::ZERO + Duration::from_ns(start);
        network.start(at, fabric.hosts[src as usize], Flow::new(dst, id, size))?;
        started.push((src, dst.0, size, start));
    }
    let (done, lost) = run(network, (Time::MAX, options))?;
    for (flow, done) in &done {
        let (src, dst, size, start) = started[(flow / spines) as usize];
        let leaf = |host| host / FABRIC.hosts_per_leaf;
        let hops = if leaf(src) == leaf(dst) { 2 } else { 4 };
        // as that simulator has it: a full packet at each hop, and every byte on one link
        let bytes = size + size.div_ceil(config.mss.into()) * u64::from(config.header_size);
        let hop = LINK.delay.times(2) + LINK.speed.time(config.mss.into());
        let least = hop.times(hops) + LINK.speed.time(bytes);
        let ns = |time: Duration| time.as_ps() / 1_000;
        println!("{src} {dst} {size} {start} {} {}", ns(done.fct), ns(least));
    }
    let sum = |of: fn(&Completion) -> u32| {
        done.iter()
            .map(|(_, done)| u64::from(of(done)))
            .sum::<u64>()
    };
    eprintln!(
        "{lost} packets lost, {} sent again, {} timeouts",
        sum(|done| done.retransmits),
        sum(|done| done.timeouts)
    );
    Ok(())
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match &words[..] {
        ["fat-tree", transport, rest @ ..] => {
            fat_tree(transport, &Options::new(rest, "load ms seed threads")?)
        }
        ["flows", rest @ ..] => write_flows(&Options::new(rest, "load us seed")?),
        ["leaf-spine", transport, flows, rest @ ..] => {
            let options = Options::new(rest, "mib seed threads")?;
            leaf_spine(transport, &std::fs::read_to_string(flows)?, &options)
        }
        _ => {
            Err("irn_2018 fat-tree irn|roce|irn-pfc, flows, or leaf-spine irn|roce <flows>".into())
        }
    }
}
