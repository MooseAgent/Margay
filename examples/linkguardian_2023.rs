//! LinkGuardian on the testbed of its authors (Joshi et al., SIGCOMM 2023): a host, two switches
//! and a host in a row. the link between the switches corrupts packets on their way to the second:
//!   cargo run --release --features mimalloc --example linkguardian_2023 -- speed [packets=3000000 round=1110]
//! at 100 Gb/s and nearly full load in packets of 1,518 bytes: how fast packets come out of the
//! second switch, and the most bytes in the buffers of LinkGuardian (Figures 8 and 14). `round`:
//! what the way round the loopback port takes, in ns
//!   ... --example linkguardian_2023 -- loss [packets=3000000]
//! packets in a million that are still lost, at higher loss rates than the paper has
//!   ... --example linkguardian_2023 -- goodput [ms=4000 rtt=125]
//! that of a CUBIC flow over links of 10 Gb/s, with an RTT of so many us (Table 3)
//!   ... --example linkguardian_2023 -- flows [transport=dctcp size=24387 flows=300000]
//! FCT of flows of `size` bytes, one after another over links of 100 Gb/s, with the parts of
//! LinkGuardian one by one (Table 2). `dctcp`: with an RTT of 30 us. `roce`: RoCEv2 with
//! go-back-N and 16 us. `seed=1`: of the random numbers

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::linkguardian_2023::{
    DELAY, LINKGUARDIAN, LOOPBACK, REORDERING_10G, REORDERING_100G,
};
use margay::model::presets::{hpcc_2019, linux_6_18};
use margay::model::program::linkguardian::{Config, Counters, LinkGuardian};
use margay::model::roce::{self, FixedRate};
use margay::model::tcp::{self, Recovery, Tcp};
use margay::model::{
    Device, Flow, HostId, Link, LossModel, MarkAt, Marking, Network, NodeMap, OpenLoop, Queue,
    Rate, Record, Roce, Speed, Transport, open_loop,
};
use options::Options;
use std::error::Error;

type Fallible<T> = Result<T, Box<dyn Error>>;
type Node<T> = Device<T, (), LinkGuardian>;

/// for the pairs of a loss rate, one packet in so many, and the copies that the paper has for it
const COPIES: [(u64, u32); 4] = [(100_000, 1), (10_000, 1), (1_000, 2), (100, 3)];
/// NB: LinkGuardianNB
const NB: Config = Config {
    reordering: None,
    ..LINKGUARDIAN
};

/// for DCTCP
const MARKING: Marking = Marking {
    kmin: 100_000,
    kmax: 100_000,
    pmax: Marking::ALWAYS,
    at: MarkAt::Enqueue,
    last_hop: true,
};

struct Testbed {
    gbps: u64,
    /// a packet in so many is corrupted, or none
    one_in: Option<u64>,
    protection: Option<Config>,
    seed: u64,
}

struct Run<T: Transport<Header: Clone>> {
    run: Parallel<Node<T>>,
    nodes: NodeMap,
}

impl Testbed {
    /// `access`: the link of a host, its second end at the host. `start`: from the first host to
    /// the second
    fn build<T>(
        &self,
        transport: impl Fn() -> T,
        access: [Link; 2],
        start: impl Fn(&mut Network<T, (), LinkGuardian>, [HostId; 2]) -> Fallible<()>,
    ) -> Fallible<Run<T>>
    where
        T: Transport<Header: Clone + Sync>,
    {
        let config = self.protection.unwrap_or(LINKGUARDIAN);
        let mut network = Network::with_program(self.seed, LinkGuardian::new(config, &[]));
        let switches = [(); 2].map(|()| network.switch(Duration::ZERO));
        let ample = [Queue::new(u64::MAX); 3];
        let mut hosts = Vec::new();
        for switch in switches {
            hosts.push(network.host(switch, access, (&ample, &ample), transport(), ())?);
        }
        let loss = self.one_in.map_or(LossModel::None, |one_in| {
            LossModel::Bernoulli(((1 << 32) / one_in) as u32)
        });
        let link = ethernet(self.gbps, DELAY);
        let protected = Queue {
            marking: Some(MARKING),
            // 7,000 cells
            ..Queue::new(560_000)
        };
        let queues = [ample[0], protected, ample[2]];
        network.link(
            switches[0],
            switches[1],
            [Link { loss, ..link }, link],
            &queues,
        )?;
        if self.protection.is_some() {
            network.program(LinkGuardian::new(config, &[(switches[0], 1)]));
        }
        start(&mut network, [hosts[0], hosts[1]])?;
        let (inputs, nodes) = network.build()?;
        let run = Parallel::new(inputs, 1);
        Ok(Run { run, nodes })
    }
}

impl<T: Transport<Header: Clone>> Run<T> {
    /// of the switch before the link, and of that behind it
    fn counters(&self) -> [Counters; 2] {
        [0, 1].map(|at| {
            let switch = self.run.node(self.nodes.switches[at]).switch();
            switch.expect("a switch").program().counters()
        })
    }
}

/// packets of 1,518 bytes, one every 124.56 ns: 98.78 Gb/s with preamble and gap
const PACED: open_loop::Config = open_loop::Config {
    mss: 1_478,
    header_size: 40,
    class: 1,
    spray: false,
};
const PERIOD: Duration = Duration::from_ps(1_557 * 80);

fn paced(options: &Options, one_in: Option<u64>, protection: Config, packets: u64) -> Fallible<()> {
    let testbed = Testbed {
        gbps: 100,
        one_in,
        protection: Some(protection),
        seed: options.number("seed", 1)?,
    };
    let link = ethernet(100, Duration::from_ns(10));
    let slow = Link { ifg: 31, ..link };
    let mut run = testbed.build(
        || OpenLoop::new(PACED),
        [link, slow],
        |network, [a, b]| {
            let flow = Flow::new(b, 0, packets * u64::from(PACED.mss));
            Ok(network.start(Time::ZERO, a, flow)?)
        },
    )?;
    let out = |run: &Run<OpenLoop>| {
        run.run
            .node(run.nodes.switches[1])
            .port(0)
            .counters()
            .packets
    };
    let [half, end] = [50, 99].map(|percent| Time::ZERO + PERIOD * (packets * percent / 100));
    run.run.run(half, &mut ())?;
    let before = out(&run);
    run.run.run(end, &mut ())?;
    let bits = (out(&run) - before) * 1_538 * 8;
    let speed = bits as f64 / (end - half).as_ps() as f64 * 1e3;
    let [near, far] = run.counters();
    println!(
        "{:>7} | {:>6} | {:<14} | {speed:>12.2} | {:>13.1} | {:>11.1} | {:>6} | {:>9} | {:>8}",
        one_in.map_or("none".into(), |one_in| one_in.to_string()),
        protection.copies,
        name(&protection),
        far.max_queued as f64 / 1e3,
        near.max_copied as f64 / 1e3,
        far.lost,
        far.recovered,
        far.timeouts,
    );
    Ok(())
}

fn name(config: &Config) -> &'static str {
    match config.reordering {
        Some(_) => "LinkGuardian",
        None => "LinkGuardianNB",
    }
}

fn speed(options: &Options) -> Fallible<()> {
    let packets = options.number("packets", 3_000_000)?;
    println!(
        "loss of | copies |                | speed (Gb/s) | reordered (KB) | copies (KB) | lost | recovered | timeouts"
    );
    // measured in the paper, and in the README of its artifact
    let rates = [
        (None, 1),
        (Some(69_930), 1),
        (Some(10_917), 1),
        (Some(1_003), 2),
        (Some(862), 2),
    ];
    let round = options.number("round", LOOPBACK.delay.as_ps() / 1_000)?;
    let loopback = Link {
        delay: Duration::from_ns(round),
        ..LOOPBACK
    };
    for reordering in [LINKGUARDIAN.reordering, None] {
        for (one_in, copies) in rates {
            let config = Config {
                copies,
                loopback,
                reordering,
                ..LINKGUARDIAN
            };
            paced(options, one_in, config, packets)?;
        }
    }
    Ok(())
}

const TCP: tcp::Config = tcp::Config {
    // with that of Ethernet
    header_size: 58,
    min_rto: Duration::from_ms(1),
    recovery: Recovery::Rack,
    // half of the 6 MB of net.ipv4.tcp_rmem
    receive_window: Some(2_154),
    class: 1,
    ack_class: 1,
    ..linux_6_18::TCP
};

const DCTCP: tcp::Config = tcp::Config {
    ecn: linux_6_18::TCP_DCTCP.ecn,
    // Linux acknowledges the first segments of a connection at once
    delayed_ack: None,
    ..TCP
};

/// go-back-N at line rate, with packets of 1,082 bytes
const ROCE: roce::Config = roce::Config {
    mss: 1_024,
    class: 1,
    ack_class: 1,
    rto: Some(Duration::from_ms(1)),
    ..hpcc_2019::roce(58, 84, false, false)
};

/// of a host, for an RTT that leaves out the time packets take on the links
fn access(gbps: u64, rtt: Duration) -> [Link; 2] {
    let quarter = Duration::from_ps((rtt - DELAY.times(2)).as_ps() / 4);
    [ethernet(gbps, quarter); 2]
}

fn goodput(options: &Options) -> Fallible<()> {
    let window = Duration::from_ms(options.number("ms", 4_000)?);
    let rtt = Duration::from_us(options.number("rtt", 125)?);
    let warm = Time::ZERO + Duration::from_ms(200);
    println!("goodput in Gb/s\nloss of | no protection | LinkGuardian | LinkGuardianNB");
    let rates = [(None, 1)]
        .into_iter()
        .chain(COPIES.map(|(one_in, copies)| (Some(one_in), copies)));
    for (one_in, copies) in rates {
        let ordered = Config {
            copies,
            reordering: Some(REORDERING_10G),
            ..LINKGUARDIAN
        };
        let mut row = Vec::new();
        for protection in [None, Some(ordered), Some(Config { copies, ..NB })] {
            let testbed = Testbed {
                gbps: 10,
                one_in,
                protection,
                seed: options.number("seed", 1)?,
            };
            let mut run = testbed.build(
                || Tcp::new(TCP, linux_6_18::CUBIC),
                access(10, rtt),
                |network, [a, b]| Ok(network.start(Time::ZERO, a, Flow::new(b, 0, 1 << 50))?),
            )?;
            let acknowledged = |run: &Run<Tcp>| -> u64 {
                let host = run.run.node(run.nodes.hosts[0]).host();
                host.expect("a host").transport().snd_una(0).unwrap_or(0)
            };
            run.run.run(warm, &mut ())?;
            let before = acknowledged(&run);
            run.run.run(warm + window, &mut ())?;
            let bits = (acknowledged(&run) - before) * 8;
            row.push(bits as f64 / window.as_ps() as f64 * 1e3);
        }
        let one_in = one_in.map_or("none".into(), |one_in| one_in.to_string());
        println!(
            "{one_in:>7} | {:>13.2} | {:>12.2} | {:>14.2}",
            row[0], row[1], row[2]
        );
    }
    Ok(())
}

/// FCTs in us of `count` flows of `size` bytes, one after another, in order
fn fcts<T>(
    testbed: &Testbed,
    transport: impl Fn() -> T,
    rtt: Duration,
    (count, size): (u64, u64),
    done: impl Fn(&T::Record) -> Option<Duration>,
) -> Fallible<Vec<f64>>
where
    T: Transport<Header: Clone + Sync>,
{
    let start = |network: &mut Network<T, (), _>, [a, b]: [HostId; 2]| {
        for flow in 0..count {
            // far longer than an RTO
            let start = Time::ZERO + Duration::from_ms(20) * flow;
            network.start(start, a, Flow::new(b, flow as u32, size))?;
        }
        Ok(())
    };
    let mut run = testbed.build(transport, access(testbed.gbps, rtt), start)?;
    let mut trace = Vec::new();
    run.run.run(Time::MAX, &mut trace)?;
    let fct = |(.., record): &(Time, _, Record<T::Record, _>)| match record {
        Record::Transport(record) => done(record).map(|fct| fct.as_ps() as f64 / 1e6),
        _ => None,
    };
    let mut fcts: Vec<f64> = trace.iter().filter_map(fct).collect();
    if fcts.len() as u64 != count {
        return Err(format!("{} of {count} flows are complete", fcts.len()).into());
    }
    fcts.sort_by(f64::total_cmp);
    Ok(fcts)
}

fn flows(options: &Options) -> Fallible<()> {
    let flows = (
        options.number("flows", 300_000)?,
        options.number("size", 24_387)?,
    );
    let transport = options.word("transport").unwrap_or("dctcp");
    let part = |order: bool, tail: bool| Config {
        copies: 2,
        reordering: order.then_some(REORDERING_100G),
        dummies: if tail { LINKGUARDIAN.dummies } else { 0 },
        ..LINKGUARDIAN
    };
    println!(
        "FCT in us of {} {transport} flows of {} bytes",
        flows.0, flows.1
    );
    println!(
        "                           |     50% |     99% |   99.9% |  99.99% | 99.999% | over 1 ms"
    );
    let lossy = Some(1_000);
    for (name, one_in, protection) in [
        ("no loss", None, None),
        ("loss", lossy, None),
        ("retransmission", lossy, Some(part(false, false))),
        ("... and order", lossy, Some(part(true, false))),
        ("... and tail loss: NB", lossy, Some(part(false, true))),
        ("all: LinkGuardian", lossy, Some(part(true, true))),
    ] {
        let testbed = Testbed {
            gbps: 100,
            one_in,
            protection,
            seed: options.number("seed", 1)?,
        };
        let fcts = match transport {
            "dctcp" => fcts(
                &testbed,
                || Tcp::new(DCTCP, linux_6_18::RENO),
                Duration::from_us(30),
                flows,
                |record| match record {
                    tcp::Record::Completion { fct, .. } => Some(*fct),
                    _ => None,
                },
            ),
            "roce" => fcts(
                &testbed,
                || Roce::new(ROCE, FixedRate(Rate::of(Speed::gbps(100)))),
                Duration::from_us(16),
                flows,
                |record| match record {
                    roce::Record::Completion { fct, .. } => Some(*fct),
                    _ => None,
                },
            ),
            other => return Err(format!("transport={other}: not dctcp or roce").into()),
        }?;
        print!("{name:<26}");
        for parts in [50_000, 99_000, 99_900, 99_990, 99_999] {
            let at = (flows.0 * parts).div_ceil(100_000) as usize - 1;
            print!(" | {:>7.1}", fcts[at]);
        }
        println!(" | {:>9}", fcts.iter().filter(|fct| **fct > 1e3).count());
    }
    Ok(())
}

fn loss(options: &Options) -> Fallible<()> {
    let packets = options.number("packets", 3_000_000)?;
    println!("loss of | copies | lost per million | loss to the power of copies + 1");
    for (one_in, copies) in [(100, 1), (30, 1), (30, 2), (10, 2), (10, 3)] {
        let testbed = Testbed {
            gbps: 100,
            one_in: Some(one_in),
            protection: Some(Config { copies, ..NB }),
            seed: options.number("seed", 1)?,
        };
        let link = ethernet(100, Duration::from_ns(10));
        let mut run = testbed.build(
            || OpenLoop::new(PACED),
            [link, Link { ifg: 1_000, ..link }],
            |network, [a, b]| {
                let flow = Flow::new(b, 0, packets * u64::from(PACED.mss));
                Ok(network.start(Time::ZERO, a, flow)?)
            },
        )?;
        run.run.run(Time::MAX, &mut ())?;
        let [_, far] = run.counters();
        let lost = (far.lost - far.recovered) as f64 / packets as f64 * 1e6;
        let expected = (1.0 / one_in as f64).powi(copies as i32 + 1) * 1e6;
        println!("{one_in:>7} | {copies:>6} | {lost:>16.1} | {expected:>10.1}");
    }
    Ok(())
}

fn main() -> Fallible<()> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let (what, words) = words.split_first().ok_or("speed, loss, goodput or flows")?;
    match what.as_str() {
        "speed" => speed(&Options::new(words, "packets round seed")?),
        "loss" => loss(&Options::new(words, "packets seed")?),
        "goodput" => goodput(&Options::new(words, "ms rtt seed")?),
        "flows" => flows(&Options::new(words, "transport size flows seed")?),
        other => Err(format!("{other}: not speed, loss, goodput or flows").into()),
    }
}
