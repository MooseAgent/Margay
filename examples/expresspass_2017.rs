//! ExpressPass (Cho, Jang and Han, SIGCOMM 2017) as the authors' ns-2 has it:
//!   cargo run --release --features mimalloc --example expresspass_2017 -- dumbbell FLOWS [ms=20]
//!   cargo run --release --features mimalloc --example expresspass_2017 -- parking-lot LINKS [ms=20]
//!   cargo run --release --features mimalloc --example expresspass_2017 -- convergence
//!   cargo run --release --features mimalloc --example expresspass_2017 -- flows [load=60] [us=5000] [sizes=FILE]
//!   cargo run --release --features mimalloc --example expresspass_2017 -- fat-tree FLOWS
//! all take [seed=1]. all but flows take [alpha=2] and [w=16], the inverse of `alpha` and
//! `w_init`, [credits=8], which a queue holds, [bytes=84], of a credit on average, and
//! [spread=8], by how many bytes one may be shorter or longer. the first three take [delay=16],
//! the propagation delay of a link in microseconds: 16 make an RTT of 100 over three links.
//!
//! dumbbell: FLOWS flows from as many hosts to as many others, over one link of 10 Gb/s.
//! parking-lot: one flow over LINKS links, and one over each. both print for the second half
//! of `ms` milliseconds how much of a link data took, the longest queue, sampled every
//! microsecond, and Jain's index of the flows' goodput.
//! convergence: after 10 ms a second flow joins a first. prints the goodput of both every
//! 100 us from then on.
//!
//! flows: writes flows of a Poisson process that load the links up from the ToRs to `load`
//! percent. their sizes are those of web search, or of a FILE of ns-2. fat-tree: runs them
//! between the 192 hosts of the paper, and prints source, destination, size, start and FCT of
//! each, in microseconds. with [queues=1] it samples the queues of switches every microsecond,
//! and prints the mean and the longest

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::expresspass::Config;
use margay::model::presets::hpcc_2019::WEB_SEARCH;
use margay::model::presets::ns2_xpass_f4e38bc::{
    AGGREGATIONS, CORES, HOSTS_PER_TOR, LINK, PODS, TORS, expresspass, queues,
};
use margay::model::workload::{self, Arrival, FlowSizeCdf};
use margay::model::{
    Address, Device, ExpressPass, Flow, HostId, Link, Loss, LossReason, Multipath, Network,
    NodeMap, Queue, Random, Rate, Record, SwitchId,
};
use options::Options;
use std::error::Error;

type Fail = Box<dyn Error>;

const EXPRESSPASS: Config = expresspass(LINK.speed);

fn config(options: &Options) -> Result<Config, Fail> {
    Ok(Config {
        alpha: 1.0 / options.number("alpha", 2)? as f64,
        w_init: 1.0 / options.number("w", 16)? as f64,
        credit_size: options.number("bytes", 84)? as u32,
        credit_spread: options.number("spread", 8)? as u32,
        ..EXPRESSPASS
    })
}

fn queues_with(options: &Options) -> Result<[Queue; 2], Fail> {
    let [mut credits, data] = queues(LINK.speed);
    credits.size = options.number("credits", 8)? * u64::from(EXPRESSPASS.credit_size);
    Ok([credits, data])
}

/// switches in a row, and flows that have no end, each between two hosts of its own
struct Row {
    network: Network<ExpressPass>,
    config: Config,
    link: Link,
    queues: [Queue; 2],
    seed: u64,
    switches: Vec<SwitchId>,
    /// source and destination of each flow
    flows: Vec<(Address, HostId)>,
}

impl Row {
    fn new(switches: u32, options: &Options) -> Result<Row, Fail> {
        let (seed, queues) = (options.number("seed", 1)?, queues_with(options)?);
        let link = Link {
            delay: Duration::from_us(options.number("delay", 16)?),
            ..LINK
        };
        let mut network = Network::new(seed);
        let switches: Vec<_> = (0..switches)
            .map(|_| network.switch(Duration::ZERO))
            .collect();
        for pair in switches.windows(2) {
            network.link(pair[0], pair[1], link, &queues)?;
        }
        Ok(Row {
            network,
            config: config(options)?,
            link,
            queues,
            seed,
            switches,
            flows: Vec::new(),
        })
    }

    fn flow(&mut self, (from, to): (usize, usize), start: Duration) -> Result<(), Fail> {
        let id = self.flows.len() as u32;
        let mut host = |switch: usize, number| {
            let transport = ExpressPass::new(self.config, Random::new(self.seed, number, 9));
            let switch = self.switches[switch];
            let queues = (&self.queues[..], &self.queues[..]);
            (self.network).host(switch, self.link, queues, transport, ())
        };
        let (src, dst) = (host(from, 2 * id)?, host(to, 2 * id + 1)?);
        let size = 1 << 50;
        self.network
            .start(Time::ZERO + start, src, Flow::new(dst, id, size))?;
        let src = self.network.address(src, 0).ok_or("no such host")?;
        self.flows.push((src, dst));
        Ok(())
    }
}

/// bytes of each flow that have arrived
fn arrived(
    run: &Parallel<Device<ExpressPass>>,
    nodes: &NodeMap,
    flows: &[(Address, HostId)],
) -> Vec<u64> {
    let of = |(id, (src, dst)): (u32, &(Address, HostId))| {
        let host = run.node(nodes.hosts[dst.0 as usize]).host()?;
        host.transport().rcv_nxt(*src, id)
    };
    (0..).zip(flows).map(|flow| of(flow).unwrap_or(0)).collect()
}

/// of the second half of a run
fn steady(row: Row, options: &Options) -> Result<(), Fail> {
    let us = options.number("ms", 20)? * 1_000;
    let links = row.switches.len() - 1;
    let (inputs, nodes) = row.network.build()?;
    let mut run = Parallel::new(inputs, 1);
    // the port of each switch toward the next
    let port = |link: usize| (nodes.switches[link], u32::from(link > 0));
    let (mut before, mut sent, mut longest) = (Vec::new(), vec![0; links], 0);
    for us in us / 2..=us {
        run.run(Time::ZERO + Duration::from_us(us), &mut ())?;
        for (link, sent) in sent.iter_mut().enumerate() {
            let (node, number) = port(link);
            let port = run.node(node).port(number);
            longest = longest.max(port.queue_length());
            if before.is_empty() {
                *sent = port.counters().bytes;
            }
        }
        if before.is_empty() {
            before = arrived(&run, &nodes, &row.flows);
        }
    }
    let whole = Rate::of(LINK.speed).bytes(Duration::from_us(us - us / 2));
    let used = |(link, before): (usize, &u64)| {
        let (node, number) = port(link);
        let sent = run.node(node).port(number).counters().bytes - before;
        100.0 * sent as f64 / whole as f64
    };
    let used: Vec<String> = (sent.iter().enumerate())
        .map(|link| format!("{:.1}", used(link)))
        .collect();
    let goodput: Vec<f64> = arrived(&run, &nodes, &row.flows)
        .iter()
        .zip(&before)
        .map(|(after, before)| (after - before) as f64)
        .collect();
    let (sum, squares) = goodput
        .iter()
        .fold((0.0, 0.0), |(sum, squares), x| (sum + x, squares + x * x));
    println!(
        "{} flows: data take {}% of the link, queue {:.2} KB at most, sampled every us, Jain's index {:.3}",
        goodput.len(),
        used.join("% "),
        longest as f64 / 1e3,
        sum * sum / (goodput.len() as f64 * squares)
    );
    Ok(())
}

fn dumbbell(flows: u32, options: &Options) -> Result<(), Fail> {
    let mut row = Row::new(2, options)?;
    for _ in 0..flows {
        row.flow((0, 1), Duration::ZERO)?;
    }
    steady(row, options)
}

fn parking_lot(links: usize, options: &Options) -> Result<(), Fail> {
    let mut row = Row::new(links as u32 + 1, options)?;
    row.flow((0, links), Duration::ZERO)?;
    for link in 0..links {
        row.flow((link, link + 1), Duration::ZERO)?;
    }
    steady(row, options)
}

fn convergence(options: &Options) -> Result<(), Fail> {
    let mut row = Row::new(2, options)?;
    row.flow((0, 1), Duration::ZERO)?;
    row.flow((0, 1), Duration::from_ms(10))?;
    let (inputs, nodes) = row.network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let mut before = vec![0; 2];
    println!("us gbps gbps");
    for sample in 0..120 {
        let us = 9_900 + 100 * sample;
        run.run(Time::ZERO + Duration::from_us(us), &mut ())?;
        let after = arrived(&run, &nodes, &row.flows);
        if sample > 0 {
            let gbps = |flow: usize| (after[flow] - before[flow]) as f64 * 8.0 / 1e5;
            println!("{} {:.2} {:.2}", us - 10_000, gbps(0), gbps(1));
        }
        before = after;
    }
    Ok(())
}

/// a distribution in the format of ns-2: bytes, a number that means nothing here, and the
/// share of flows with as many or fewer. where it jumps, it rises within a byte or in 1 of
/// 10,000 flows here
fn read_sizes(text: &str) -> Result<Vec<(u64, u32)>, Fail> {
    let mut points: Vec<(u64, u32)> = Vec::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [bytes, _, share] = words[..] else {
            return Err(format!("not a size and a share: {line}").into());
        };
        let (mut bytes, share) = (bytes.parse::<u64>()?, share.parse::<f64>()?);
        let mut share = (share * 10_000.0).round() as u32;
        if let Some(last) = points.last() {
            (bytes, share) = (bytes.max(last.0 + 1), share.max(last.1 + 1));
        }
        points.push((bytes, share));
    }
    Ok(points)
}

fn write_flows(options: &Options) -> Result<(), Fail> {
    let sizes = match options.word("sizes") {
        Some(file) => read_sizes(&std::fs::read_to_string(file)?)?,
        None => WEB_SEARCH.points().to_vec(),
    };
    let sizes = FlowSizeCdf::new(&sizes).map_err(|error| format!("sizes: {error:?}"))?;
    // 6 hosts share 2 links up, which carry headers too
    let load = options.number("load", 60)? * 10 / 3;
    let packet = u64::from(EXPRESSPASS.mss + EXPRESSPASS.header_size);
    let payload = Rate::of(LINK.speed).0 / packet * u64::from(EXPRESSPASS.mss);
    let offered = Rate(payload * load / 1_000);
    let until = Time::ZERO + Duration::from_us(options.number("us", 5_000)?);
    let (seed, hosts) = (options.number("seed", 1)?, PODS * TORS * HOSTS_PER_TOR);
    for Arrival {
        start,
        src,
        dst,
        size,
    } in workload::poisson(seed, hosts, sizes, offered, until)
    {
        println!("{src} {dst} {size} {:.6}", start.as_ps() as f64 / 1e6);
    }
    Ok(())
}

fn fat_tree(flows: &str, options: &Options) -> Result<(), Fail> {
    let (config, seed) = (config(options)?, options.number("seed", 1)?);
    let queues = &queues_with(options)?;
    let mut network = Network::new(seed);
    // half of the cores are linked to the first aggregation switch of each pod, and half to
    // the second. bit 0 of a flow's id picks one, and the next 2 the core
    network.multipath(Multipath::SourceRouting);
    let cores: Vec<_> = (0..CORES).map(|_| network.switch(Duration::ZERO)).collect();
    let from_host = Link {
        delay: Duration::from_us(5),
        ..LINK
    };
    let mut hosts = Vec::new();
    for _pod in 0..PODS {
        let above: Vec<_> = (0..AGGREGATIONS)
            .map(|_| network.switch(Duration::ZERO))
            .collect();
        for (at, up) in above.iter().enumerate() {
            for core in cores.iter().skip(at).step_by(AGGREGATIONS as usize) {
                network.link(*up, *core, LINK, queues)?;
            }
        }
        for _tor in 0..TORS {
            let tor = network.switch(Duration::ZERO);
            for up in &above {
                network.link(tor, *up, LINK, queues)?;
            }
            for _ in 0..HOSTS_PER_TOR {
                let random = Random::new(seed, hosts.len() as u32, 9);
                let transport = ExpressPass::new(config, random);
                let links = [from_host, LINK];
                hosts.push(network.host(tor, links, (queues, queues), transport, ())?);
            }
        }
    }
    let flow = |line: &&str| -> Result<_, Fail> {
        let words: Vec<&str> = line.split_whitespace().collect();
        let [src, dst, size, start] = words[..] else {
            return Err(format!("not a flow: {line}").into());
        };
        let host = |word: &str| -> Result<_, Fail> {
            let host = hosts.get(word.parse::<usize>()?).copied();
            Ok(host.ok_or_else(|| format!("no such host: {line}"))?)
        };
        let ps = (start.parse::<f64>()? * 1e6).round() as u64;
        Ok((Time::from_ps(ps), host(src)?, host(dst)?, size.parse()?))
    };
    // the ids of a host go up with time
    let mut started: Vec<_> = (flows.lines())
        .map(|line| Ok((flow(&line)?, line)))
        .collect::<Result<_, Fail>>()?;
    started.sort_by_key(|((at, ..), _)| *at);
    for (id, ((at, src, dst, size), _)) in (0..).zip(started.iter().copied()) {
        network.start(at, src, Flow::new(dst, id, size))?;
    }
    let (inputs, nodes) = network.build()?;
    let mut trace = Vec::new();
    let mut run = Parallel::new(inputs, 1);
    let (mut now, mut samples, mut queued, mut longest) = (Time::ZERO, 0u64, 0, 0);
    let sampled = options.number("queues", 0)? > 0;
    let mut done = 0;
    // while flows arrive and end
    while sampled && done < started.len() && run.next_event().is_some() {
        now = now + Duration::from_us(1);
        let seen = trace.len();
        run.run(now, &mut trace)?;
        let transport =
            |record: &&(_, _, Record<_, _, _>)| matches!(record.2, Record::Transport(_));
        done += trace[seen..].iter().filter(transport).count();
        for port in (nodes.switches.iter()).flat_map(|switch| run.node(*switch).ports()) {
            queued += port.queue_length();
            longest = longest.max(port.queue_length());
            samples += 1;
        }
    }
    run.run(Time::MAX, &mut trace)?;
    let (mut lost, mut arrived) = (0, 0);
    for (.., record) in &trace {
        match record {
            Record::Transport(done) => {
                arrived += 1;
                let fct = done.fct.as_ps() as f64 / 1e6;
                println!("{} {fct:.3}", started[done.flow as usize].1);
            }
            Record::Loss(Loss {
                reason: LossReason::QueueFull,
                bytes,
                ..
            }) if *bytes >= 1_000 => lost += 1,
            _ => {}
        }
    }
    let wasted = |node: &NodeId| Some(run.node(*node).host()?.transport().wasted_credits());
    let wasted: u64 = nodes.hosts.iter().filter_map(wasted).sum();
    eprintln!("{lost} packets of data lost, {wasted} credits found nothing to send");
    if sampled {
        eprintln!(
            "queues of switches, sampled every us, hold {:.2} KB on average and {:.2} KB at most",
            queued as f64 / samples as f64 / 1e3,
            longest as f64 / 1e3
        );
    }
    match started.len() - arrived {
        0 => Ok(()),
        missing => Err(format!("{missing} flows did not arrive").into()),
    }
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let row = "ms delay alpha w credits bytes spread seed";
    match &words[..] {
        ["dumbbell", flows, rest @ ..] => dumbbell(flows.parse()?, &Options::new(rest, row)?),
        ["parking-lot", links, rest @ ..] => parking_lot(links.parse()?, &Options::new(rest, row)?),
        ["convergence", rest @ ..] => {
            let names = "delay alpha w credits bytes spread seed";
            convergence(&Options::new(rest, names)?)
        }
        ["flows", rest @ ..] => write_flows(&Options::new(rest, "load us sizes seed")?),
        ["fat-tree", flows, rest @ ..] => {
            let options = Options::new(rest, "alpha w credits bytes spread queues seed")?;
            fat_tree(&std::fs::read_to_string(flows)?, &options)
        }
        _ => Err("expresspass_2017 dumbbell <flows>, parking-lot <links>, convergence, flows, or fat-tree <flows>".into()),
    }
}
