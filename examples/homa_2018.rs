//! message slowdown and queues under Homa (Montazeri et al., SIGCOMM 2018) on the paper's
//! 144 hosts:
//!   cargo run --release --features mimalloc --example homa_2018 -- SIZES [workload=4] [load=800] [ms=100] [warm=20] [scheduled=N] [left=0] [seed=1] [threads=1] [write=FILE] [each=0]
//! SIZES is the directory `sizeDistributions` of github.com/PlatformLab/HomaSimulation, whose
//! files have the sizes of workloads W1 to W5. messages start for `ms` milliseconds as a
//! Poisson process at every host, each to another host, so that data, headers and grants take
//! `load` thousandths of the hosts' links. `scheduled` of the eight classes are for scheduled
//! packets, 1, 3, 4, 7 and 7 where not given, and `left=1` gives a packet its class by the
//! bytes left of its message. prints for each tenth of the messages, by size, the largest, and
//! the median and the 99th percentile of the slowdown, which is the time over that of
//! HomaSimulation for the message alone. then, from `warm` milliseconds on, what was carried
//! and the queues that packets found at each tier. `write` puts the messages into FILE as
//! HomaSimulation reads them, a line `from to bytes seconds` for each with the time since the
//! one before, and `each=1` prints a line `from start bytes ns` for each that arrives

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::homa::{Completion, Homa};
use margay::model::presets::homa_2018::{FABRIC, SCHEDULED_CLASSES, homa};
use margay::model::program::{Asic, Events, Hop, Program};
use margay::model::workload::exponential;
use margay::model::{Application, Descriptor, Device, Flow, Host, HostId, Network, Random, Record};
use options::Options;
use std::convert::Infallible;
use std::error::Error;
use std::fmt::Write;
use std::sync::Arc;

type Fail = Box<dyn Error>;

const HOSTS: u32 = FABRIC.leaves * FABRIC.hosts_per_leaf;
/// after this long what has arrived is taken from the trace
const STEP: Duration = Duration::from_us(100);
/// names of HomaSimulation, and the bytes that one unit of size stands for
const WORKLOADS: [(&str, u64); 5] = [
    ("FacebookKeyValueMsgSizeDist", 1),
    ("Google_SearchRPC", 1),
    ("Google_AllRPC", 1),
    ("Facebook_HadoopDist_All", 1),
    ("DCTCP_MsgSizeDist", 1_442),
];

/// a CDF of message sizes in steps: a size, and the share of messages up to it
struct Sizes {
    steps: Vec<(u64, f64)>,
    /// W1: above the last step sizes have a generalized Pareto distribution
    pareto: bool,
}

impl Sizes {
    fn read(text: &str, unit: u64, pareto: bool) -> Result<Sizes, Fail> {
        // the first line is the mean
        let steps = text
            .lines()
            .skip(1)
            .map(|line| -> Result<(u64, f64), Fail> {
                let (size, share) = line.trim().split_once(char::is_whitespace).ok_or(line)?;
                Ok((size.trim().parse::<u64>()? * unit, share.trim().parse()?))
            });
        let steps = steps.collect::<Result<Vec<_>, Fail>>()?;
        Ok(Sizes { steps, pareto })
    }

    fn quantile(&self, share: f64) -> u64 {
        let (last, below) = *self.steps.last().expect("a file has sizes");
        if self.pareto && share > below {
            let (shape, scale) = (0.348_238, 214.476);
            let more = (((1.0 - below) / (1.0 - share)).powf(shape) - 1.0) * scale / shape;
            return (last as f64 + more).round().min(f64::from(1 << 30)) as u64;
        }
        let step = self.steps.partition_point(|(_, upto)| *upto < share);
        self.steps.get(step).map_or(last, |(size, _)| *size)
    }
}

/// a Poisson source of messages
#[derive(Clone)]
struct Source {
    number: u32,
    sizes: Arc<Sizes>,
    gap: Duration,
    until: Time,
    random: Random,
    /// of the last message
    at: Time,
    messages: u32,
}

impl Source {
    /// the next message, and when it starts
    fn draw(&mut self) -> Option<(Time, Flow)> {
        self.at = self.at + exponential(self.gap, &mut self.random).max(Duration::from_ps(1));
        if self.at >= self.until {
            return None;
        }
        let other = self.random.below(u64::from(HOSTS) - 1) as u32;
        let share = (self.random.next() >> 11) as f64 / (1u64 << 53) as f64;
        let flow = Flow::new(
            HostId(other + u32::from(other >= self.number)),
            self.messages,
            self.sizes.quantile(share),
        );
        self.messages += 1;
        Some((self.at, flow))
    }
}

impl Application for Source {
    type Timer = Flow;
    type Input = ();
    type Record = Infallible;

    fn input<H: Host<Source>>(&mut self, (): (), host: &mut H) {
        if let Some((at, flow)) = self.draw() {
            host.timer(at - host.now(), flow);
        }
    }

    fn timer<H: Host<Source>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
        self.input((), host);
    }
}

/// bytes that the data packets and the GRANTs of a message take of a link
fn wire(size: u64) -> u64 {
    let (mss, header, gap) = (1_442, 76, 8 + 12);
    let last = size - (size.div_ceil(mss) - 1) * mss;
    let full = (size.div_ceil(mss) - 1) * (mss + header + gap);
    let grants = size.saturating_sub(9_328).div_ceil(mss);
    full + (last + header).max(64) + gap + grants * (64 + gap)
}

/// time of a message alone, as `idealMsgEndToEndDelay` of HomaSimulation has it: packets
/// without Homa's header, and in one rack without the 250 ns of the switch
fn alone(size: u64, one_rack: bool) -> f64 {
    let (full, last) = (size / 1_472, size % 1_472);
    let frame = if last > 0 {
        (last + 46).max(64) + 20
    } else {
        0
    };
    let first = if full > 0 { 1_538 } else { frame };
    let (edge, core) = (first as f64 * 0.8, first as f64 * 0.2);
    let sent = (full * 1_538 + frame) as f64 * 0.8;
    match one_rack {
        true => 1_500.0 + sent + edge,
        false => 1_500.0 + sent + edge + 2.0 * core + 750.0,
    }
}

/// a program that sends each packet to a spine at random, and notes the queue it finds as
/// HomaSimulation does: what is queued, and what is left of the packet on the wire
#[derive(Clone)]
struct Watch {
    from: Time,
    until: Time,
    /// rack to spine, spine to rack, rack to host
    tiers: [Queued; 3],
}

#[derive(Clone, Copy, Default)]
struct Queued {
    packets: u64,
    bytes: u64,
    most: u64,
}

impl<H> Program<H> for Watch {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    /// when the packet on the wire will have left
    type Registers = Time;

    const EVENTS: Events = Events::NONE.ingress().egress();
    const DUPLICATES_PACKETS: bool = false;

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let ports = asic.next_hops(packet.dst()).len() as u64;
        let pick = asic.random().below(ports) as usize;
        let number = asic.next_hops(packet.dst())[pick];
        let (here, now) = (asic.switch(), asic.now());
        if now > self.from && now <= self.until {
            let on_wire = asic.registers(number).max(&now).as_ps() - now.as_ps();
            let port = asic.port(number);
            let queued = port.queue_length() + on_wire / port.speed().time(1).as_ps();
            let tier = match (here.0 < FABRIC.spines, port.faces_host()) {
                (true, _) => 1,
                (false, false) => 0,
                (false, true) => 2,
            };
            let tier = &mut self.tiers[tier];
            tier.packets += 1;
            tier.bytes += queued;
            tier.most = tier.most.max(queued);
        }
        asic.send(number, packet);
    }

    fn egress<P: Hop<H, ()>>(until: &mut Time, hop: &mut P) {
        let bytes = u64::from(hop.packet().bytes()) + 20;
        *until = hop.now() + hop.speed().time(bytes);
    }
}

type Run = Parallel<Device<Homa, Source, Watch>>;

/// bytes on the links to all hosts so far, with preambles and gaps
fn carried(run: &Run) -> u64 {
    let ports = run.nodes().flat_map(Device::ports);
    let to_hosts = ports.filter(|port| port.faces_host());
    to_hosts
        .map(|port| port.counters().bytes + port.counters().packets * 20)
        .sum()
}

/// moves what the trace says of messages, size and slowdown, to `slowdowns`. `first` is the
/// node of host 0
fn arrived(
    trace: &mut Vec<(Time, NodeId, Record<Completion, Infallible>)>,
    (first, each): (u32, bool),
    slowdowns: &mut Vec<(u64, f32)>,
) {
    for (time, node, record) in trace.drain(..) {
        if let Record::Transport(done) = record {
            let rack = |host| host / FABRIC.hosts_per_leaf;
            let one_rack = rack(done.src.0) == rack(node.0 - first);
            let fct = done.fct.as_ps() as f64 / 1e3;
            if each {
                let start = (time - Time::ZERO - done.fct).as_ps() as f64 / 1e3;
                println!("{} {start:.3} {} {fct:.3}", done.src.0, done.size);
            }
            slowdowns.push((done.size, (fct / alone(done.size, one_rack)) as f32));
        }
    }
}

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (directory, rest) = words
        .split_first()
        .ok_or("the directory of the size files?")?;
    let names = "workload load ms warm scheduled left seed threads each write";
    let options = Options::new(rest, names)?;
    let workload = options.number("workload", 4)? as usize;
    let (name, unit) =
        *(workload.checked_sub(1).and_then(|at| WORKLOADS.get(at))).ok_or("workload=1 to 5")?;
    let scheduled = options.number("scheduled", SCHEDULED_CLASSES[workload - 1].into())? as u8;
    let (warm, end) = (
        Time::ZERO + Duration::from_ms(options.number("warm", 20)?),
        Time::ZERO + Duration::from_ms(options.number("ms", 100)?),
    );
    let (seed, load) = (
        options.number("seed", 1)?,
        options.number("load", 800)? as f64 / 1e3,
    );
    if !(1..8).contains(&scheduled) || warm >= end || load <= 0.0 {
        return Err("scheduled=1 to 7, warm less than ms, load above 0".into());
    }

    let text = std::fs::read_to_string(format!("{directory}/{name}.txt"))?;
    let sizes = Arc::new(Sizes::read(&text, unit, workload == 1)?);
    let sample: Vec<u64> = (0..1_000_000)
        .map(|at| sizes.quantile((f64::from(at) + 0.5) / 1e6))
        .collect();
    let mean = |of: &dyn Fn(u64) -> u64| {
        sample.iter().map(|size| of(*size) as f64).sum::<f64>() / sample.len() as f64
    };
    let (payload, taken) = (mean(&|size| size), mean(&wire));
    let gap = Duration::from_ps((taken * 800.0 / load) as u64);
    let mut config = homa(scheduled);
    config.by_bytes_left = options.number("left", 0)? > 0;
    config.balance(&sample, 8 - scheduled);
    // nothing is lost, and HomaSimulation has no RESEND
    config.resend_timeout = None;
    println!(
        "W{workload}: mean {payload:.0} bytes, {:.3} of the load is payload, cutoffs {:?}",
        payload / taken,
        config.cutoffs
    );

    let source = |number| Source {
        number,
        sizes: sizes.clone(),
        gap,
        until: end,
        random: Random::new(seed, number, 7),
        at: Time::ZERO,
        messages: 0,
    };
    if let Some(file) = options.word("write") {
        let mut messages = Vec::new();
        for (number, mut source) in (0..HOSTS).map(|number| (number, source(number))) {
            messages
                .extend(std::iter::from_fn(|| source.draw()).map(|(at, flow)| (at, number, flow)));
        }
        messages.sort_by_key(|(at, number, _)| (*at, *number));
        let mut last = Time::ZERO;
        let mut lines = String::new();
        for (at, number, Flow { dst, size, .. }) in messages {
            let gap = (at - last).as_ps() as f64 / 1e12;
            writeln!(lines, "{number} {} {size} {gap:.12}", dst.0)?;
            last = at;
        }
        std::fs::write(file, lines)?;
    }
    let watch = Watch {
        from: warm,
        until: end,
        tiers: Default::default(),
    };
    let mut network = Network::with_program(seed, watch);
    let fabric = FABRIC.build(&mut network, |number| {
        (Homa::new(config.clone()), source(number))
    })?;
    for host in &fabric.hosts {
        network.start(Time::ZERO, *host, ())?;
    }
    let (inputs, nodes) = network.build()?;
    let (first, each) = (nodes.hosts[0].0, options.number("each", 0)? > 0);
    let mut run = Parallel::new(inputs, options.number("threads", 1)? as usize);

    let mut slowdowns: Vec<(u64, f32)> = Vec::new();
    let (mut trace, mut now, mut before) = (Vec::new(), Time::ZERO, 0);
    while now < end {
        now = now + STEP;
        run.run(now, &mut trace)?;
        arrived(&mut trace, (first, each), &mut slowdowns);
        if now <= warm {
            before = carried(&run);
        }
    }
    let could = (end - warm).as_ps() as f64 / 800.0 * f64::from(HOSTS);
    let used = (carried(&run) - before) as f64 / could;
    let (hosts, open) = (|| run.nodes().filter_map(Device::host), slowdowns.len());
    let started: u32 = hosts().map(|host| host.app().messages).sum();
    println!(
        "utilization of the links to hosts {:.1}%, {} of {started} messages in flight",
        100.0 * used,
        started as usize - open,
    );
    // no message starts any more. those on their way get as long again
    let last = end + (end - Time::ZERO);
    while now < last && slowdowns.len() < started as usize {
        now = now + Duration::from_ms(1);
        run.run(now, &mut trace)?;
        arrived(&mut trace, (first, each), &mut slowdowns);
    }
    slowdowns.sort_unstable_by_key(|(size, _)| *size);
    let tenth = slowdowns.len().div_ceil(10).max(1);
    println!("{} of {started} messages completed", slowdowns.len());
    println!("slowdown up to bytes   median     99%");
    for part in slowdowns.chunks(tenth) {
        let mut tail: Vec<f32> = part.iter().map(|(_, slowdown)| *slowdown).collect();
        tail.sort_unstable_by(f32::total_cmp);
        println!(
            "{:20} {:8.2} {:7.2}",
            part[part.len() - 1].0,
            tail[tail.len() / 2],
            tail[tail.len() * 99 / 100]
        );
    }
    println!("queues, KiB       mean     max");
    let programs: Vec<&Watch> = (run.nodes().filter_map(Device::switch))
        .map(|switch| switch.program())
        .collect();
    for (tier, name) in ["rack to spine", "spine to rack", "rack to host "]
        .iter()
        .enumerate()
    {
        let tiers = || programs.iter().map(|watch| watch.tiers[tier]);
        let (packets, bytes): (u64, u64) = (
            tiers().map(|tier| tier.packets).sum(),
            tiers().map(|tier| tier.bytes).sum(),
        );
        let most = tiers().map(|tier| tier.most).max().unwrap_or(0);
        println!(
            "{name}   {:7.1} {:7.1}",
            bytes as f64 / packets as f64 / 1024.0,
            most as f64 / 1024.0
        );
    }
    Ok(())
}
