//! DCTCP over two bottlenecks (Alizadeh et al., SIGCOMM 2010, Section 4.1, Figure 17):
//!   cargo run --release --features mimalloc --example dctcp_2010_bottlenecks
//! two switches with a 10 Gb/s link between them, every host on 1 Gb/s. 10 senders at the first
//! switch (S1) and 10 at the second (S3) send to one receiver at the second (R1). 20 more at the
//! first (S2) each send to a receiver of their own at the second (R2). the link between the
//! switches and the link to R1 are both asked for more than they carry, and the flows of S1 cross
//! both. the paper measured 46 Mb/s for a sender of S1, 54 for one of S3 and about 475 for one of
//! S2, on a testbed.
//! with two arguments receivers acknowledge every second segment, as the testbed's did:
//!   cargo run --release --features mimalloc --example dctcp_2010_bottlenecks -- 1 10
//! is a wait of 1 ms for a lone segment, and a RTO of 10 ms at least

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::{dctcp_2010, linux_6_18};
use margay::model::tcp::{Algorithm, Config, Dctcp, EcnMode, Increase, Reno, Tcp};
use margay::model::{Device, Flow, HostId, Link, Marking, Network, Queue, Speed};
use std::error::Error;

/// the paper's switches have 4 MB
const BUFFER: u64 = 4_000_000;
/// 10 us, as in the example of ns-3 for this figure. the paper does not give its cables
const CABLE: Duration = Duration::from_us(10);
const HOST: Link = Link::new(Speed::gbps(1), CABLE);
const TRUNK: Link = Link {
    speed: Speed::gbps(10),
    ..HOST
};
const ROOMY: [Queue; 1] = [Queue::new(u64::MAX)];

/// a queue that marks as `mark` says
fn marking(mark: Marking) -> [Queue; 1] {
    [Queue {
        marking: Some(mark),
        ..Queue::new(BUFFER)
    }]
}

type Rates = Result<[Vec<f64>; 3], Box<dyn Error>>;

/// megabits a second on the wire from each sender of S1, S2 and S3, over the fifth second
fn run(
    (preset, growth): (Config, Algorithm),
    (delayed_ack, min_rto): (Option<Duration>, Duration),
) -> Rates {
    // the timers are the scenario's
    let config = Config {
        delayed_ack,
        min_rto,
        ..preset
    };
    // the paper's thresholds: 20 packets at 1 Gb/s, 65 at 10 Gb/s
    let (slow, fast) = (
        marking(dctcp_2010::MARKING_1G),
        marking(dctcp_2010::MARKING_10G),
    );
    let mut network = Network::new(1);
    let first = network.switch(Duration::ZERO);
    let second = network.switch(Duration::ZERO);
    network.link(first, second, TRUNK, &fast)?;
    let mut hosts = |switch, count: u32| -> Result<Vec<HostId>, Box<dyn Error>> {
        let host = |_| network.host(switch, HOST, (&slow, &ROOMY), Tcp::new(config, growth), ());
        Ok((0..count).map(host).collect::<Result<_, _>>()?)
    };
    let (s1, s2) = (hosts(first, 10)?, hosts(first, 20)?);
    let (s3, r1, r2) = (hosts(second, 10)?, hosts(second, 1)?, hosts(second, 20)?);
    // 40 flows start over the first second
    let mut starts = (0..).map(|flow| Time::ZERO + Duration::from_ms(25 * flow));
    let mut start = |from: &HostId, to: &HostId| {
        let flow = Flow::new(*to, 0, 1 << 50);
        network.start(starts.next().unwrap_or(Time::ZERO), *from, flow)
    };
    for (near, far) in s1.iter().zip(&s3) {
        start(near, &r1[0])?;
        start(far, &r1[0])?;
    }
    for (from, to) in s2.iter().zip(&r2) {
        start(from, to)?;
    }
    let (inputs, nodes) = network.build()?;
    // hosts are numbered as they were made
    let groups: [&[NodeId]; 3] = [
        &nodes.hosts[..10],
        &nodes.hosts[10..30],
        &nodes.hosts[30..40],
    ];
    let mut run = Parallel::new(inputs, 1);
    let sent = |run: &Parallel<Device<Tcp>>, host: &NodeId| {
        let host = run.node(*host).host().ok_or("a host")?;
        Ok::<u64, Box<dyn Error>>(host.port(0).counters().bytes)
    };
    run.run(Time::ZERO + Duration::from_s(4), &mut ())?;
    let mut before = Vec::new();
    for group in groups {
        before.push(
            group
                .iter()
                .map(|host| sent(&run, host))
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    run.run(Time::ZERO + Duration::from_s(5), &mut ())?;
    let mut rates: [Vec<f64>; 3] = Default::default();
    for ((group, before), rates) in groups.iter().zip(before).zip(&mut rates) {
        for (host, before) in group.iter().zip(before) {
            rates.push((sent(&run, host)? - before) as f64 * 8.0 / 1e6);
        }
    }
    Ok(rates)
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().collect();
    let timers = match &args[1..] {
        [] => (None, dctcp_2010::MIN_RTO),
        [delayed_ack, min_rto] => (
            Some(Duration::from_ms(delayed_ack.parse()?)),
            Duration::from_ms(min_rto.parse()?),
        ),
        _ => return Err("usage: dctcp_2010_bottlenecks [delayed_ack_ms min_rto_ms]".into()),
    };
    // the paper's sender, an acknowledgement counted for the two segments it may cover
    let pairs = Algorithm::Reno(Reno::new(Increase::PerAck, 2));
    let paper = |min_cwnd| {
        let dctcp = Dctcp {
            min_cwnd,
            ..dctcp_2010::DCTCP
        };
        Config {
            ecn: EcnMode::Dctcp(dctcp),
            ..Config::new(timers.1)
        }
    };
    let senders = [
        ((paper(1), pairs), "dctcp-2010"),
        ((paper(2), pairs), "dctcp-2010, minimum window of 2"),
        ((linux_6_18::TCP_DCTCP, linux_6_18::RENO), "linux-6.18"),
    ];
    println!(
        "Mb/s per sender: mean (min to max)         S1 (paper 46)     S3 (paper 54)    S2 (paper 475)"
    );
    for (sender, name) in senders {
        let [s1, s2, s3] = run(sender, timers)?;
        let show = |rates: &[f64]| {
            let mean = rates.iter().sum::<f64>() / rates.len() as f64;
            let least = rates.iter().copied().fold(f64::INFINITY, f64::min);
            let most = rates.iter().copied().fold(0.0, f64::max);
            format!("{mean:>5.1} ({least:.1} to {most:.1})")
        };
        println!(
            "{name:<40} {:>17} {:>17} {:>17}",
            show(&s1),
            show(&s3),
            show(&s2)
        );
    }
    Ok(())
}
