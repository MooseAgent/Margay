//! how fast connections find a way around paths that lose everything (Wetherall et al.,
//! "Improving Network Availability with Protective ReRoute", SIGCOMM 2023, Section 3):
//!   cargo run --release --features mimalloc --example protective_reroute_2023 -- [forward=50] [reverse=0]
//!
//! connections=20000 start within the first second (jitter=1000, in ms), when `forward` percent
//! of 64 paths fail one way and `reverse` percent the other, for 40 s (until=40). the first RTO
//! of each is from a lognormal distribution with a median of rto=500 ms and a sigma of
//! spread=60 percent. a connection has failed once its first segment is 2 s (timeout=2000 ms)
//! without an ACK, until it has one. prints the share that has failed over time. seed=1

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::tcp::{Algorithm, Config, Record as Told, Tcp};
use margay::model::workload::lognormal;
use margay::model::{Flow, Link, Network, Queue, Random, Record, Speed, WhileDown};
use options::Options;
use std::collections::BTreeMap;
use std::error::Error;

type Fail = Box<dyn Error>;

const PATHS: u32 = 64;
/// long enough beside the RTOs to be nothing
const LINK: Link = Link::new(Speed::gbps(400), Duration::from_us(1));

fn main() -> Result<(), Fail> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let names = "seed connections rto spread jitter timeout until forward reverse threads";
    let options = Options::new(&words, names)?;
    let number = |name, default| options.number(name, default);
    let ms = |name, default| Ok::<_, Fail>(Duration::from_ms(number(name, default)?));
    let (seed, count) = (number("seed", 1)?, number("connections", 20_000)? as u32);
    let (rto, sigma) = (ms("rto", 500)?, number("spread", 60)? as f64 / 100.0);
    let (jitter, timeout) = (ms("jitter", 1_000)?, ms("timeout", 2_000)?);
    let over = Time::ZERO + Duration::from_s(number("until", 40)?);

    let mut network = Network::new(seed);
    let mut random = Random::new(seed, 0, 0);
    let queue = [Queue::new(u64::MAX)];
    let leaves = [(); 2].map(|()| network.switch(Duration::ZERO));
    let mut paths: Vec<u32> = (0..PATHS).collect();
    for _ in 0..PATHS {
        let spine = network.switch(Duration::ZERO);
        for leaf in leaves {
            network.link(leaf, spine, LINK, &queue)?;
        }
    }
    for (leaf, percent) in leaves
        .into_iter()
        .zip([number("forward", 50)?, number("reverse", 0)?])
    {
        // the first ones of a random order fail
        for place in (1..paths.len()).rev() {
            paths.swap(place, random.below(place as u64 + 1) as usize);
        }
        for path in &paths[..(u64::from(PATHS) * percent / 100) as usize] {
            network.link_down(Time::ZERO, (leaf, *path), over, WhileDown::Drop)?;
        }
    }
    let tcp = |rto| {
        let config = Config {
            protective_reroute: true,
            ..Config::new(rto)
        };
        Tcp::new(config, Algorithm::RENO)
    };
    let queues = (&queue[..], &queue[..]);
    let dst = network.host(leaves[1], LINK, queues, tcp(rto), ())?;
    // the median of `lognormal` is e^(-sigma^2 / 2)
    let median = rto.as_ps() as f64 * (0..10).fold(1.0 + sigma * sigma / 2_048.0, |e, _| e * e);
    let mut starts = Vec::new();
    for _ in 0..count {
        let rto = Duration::from_ps((median * lognormal(sigma, &mut random)) as u64);
        let src = network.host(leaves[0], LINK, queues, tcp(rto), ())?;
        let start = Time::ZERO + Duration::from_ps(random.below(jitter.as_ps().max(1)));
        // one segment, so that what fails is this alone
        network.start(start, src, Flow::new(dst, 0, 100))?;
        starts.push(start);
    }
    let (inputs, nodes) = network.build()?;
    let mut trace = Vec::new();
    let end = Time::ZERO + Duration::from_s(400);
    Parallel::new(inputs, number("threads", 1)? as usize).run(end, &mut trace)?;
    let places: BTreeMap<_, _> = nodes.hosts[1..].iter().copied().zip(0..).collect();
    let mut acknowledged = vec![Time::MAX; starts.len()];
    for (time, node, record) in &trace {
        if let (Record::Transport(Told::Completion { .. }), Some(place)) =
            (record, places.get(node))
        {
            acknowledged[*place] = *time;
        }
    }
    for second in [2, 5, 10, 20, 39, 60, 80, 100, 200, 400] {
        let now = Time::ZERO + Duration::from_s(second);
        let failed = |(start, end): &(&Time, &Time)| **start + timeout <= now && **end > now;
        let failed = starts.iter().zip(&acknowledged).filter(failed).count();
        println!(
            "{second:3} s: {:5.2}%",
            100.0 * failed as f64 / f64::from(count)
        );
    }
    Ok(())
}
