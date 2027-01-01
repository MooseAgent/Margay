//! what PFC does to flows without congestion control, and with DCQCN (Zhu et al., SIGCOMM
//! 2015, Figures 3, 4, 8 and 9):
//!   cargo run --release --features mimalloc --example dcqcn_2015 [-- ways threads]
//! four racks of five hosts under a Clos network of three tiers, all at 40 Gb/s. each flow
//! has all the data it can send. ECMP maps the flows in `ways` ways, one per seed, and a
//! flow has one throughput in each.
//! unfairness: a host in each rack sends to a host of the fourth. PFC pauses the ports of
//! its ToR alike, and the sender in the same rack has a port to itself.
//! victim: four hosts of the first rack, and 0, 1 or 2 of the third, send to a host of the
//! fourth, and a fifth host of the first sends to one of the second, where nothing is full

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::dcqcn_2015::{BUFFER, DCQCN, MARKING, ROCE, SPEED};
use margay::model::roce::dcqcn::Dcqcn;
use margay::model::roce::{CongestionControl, FixedRate};
use margay::model::{Flow, HostId, Link, Network, NetworkError, Queue, Rate, Roce, SwitchId};
use options::numbers;
use std::error::Error;

/// throughput is taken from here on, for as long again
const WARM: Duration = Duration::from_ms(50);

/// a network, and its hosts rack by rack
type Testbed<C> = (Network<Roce<C>, ()>, Vec<HostId>);

/// racks T1 and T2 under leaves L1 and L2, T3 and T4 under L3 and L4, and two spines over
/// all leaves, with five hosts in each rack
fn clos<C: CongestionControl>(seed: u64, control: &C) -> Result<Testbed<C>, NetworkError> {
    let link = Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(SPEED, Duration::from_ns(500))
    };
    let queues = [
        Queue::new(u64::MAX),
        Queue {
            marking: Some(MARKING),
            ..Queue::new(u64::MAX)
        },
    ];
    let mut network = Network::new(seed);
    network.buffer(BUFFER);
    let mut switches = |count: usize| -> Vec<SwitchId> {
        (0..count).map(|_| network.switch(Duration::ZERO)).collect()
    };
    let (spines, leaves, tors) = (switches(2), switches(4), switches(4));
    for leaf in &leaves {
        for spine in &spines {
            network.link(*leaf, *spine, link, &queues)?;
        }
    }
    let mut hosts = Vec::new();
    for (rack, tor) in tors.iter().enumerate() {
        let above = rack / 2 * 2;
        for leaf in &leaves[above..above + 2] {
            network.link(*tor, *leaf, link, &queues)?;
        }
        for _ in 0..5 {
            let roce = Roce::new(ROCE, control.clone());
            hosts.push(network.host(*tor, link, (&queues, &queues), roce, ())?);
        }
    }
    Ok((network, hosts))
}

/// throughputs in Gb/s of each of `flows`, sorted: one for every way
fn run<C: CongestionControl + Send>(
    control: &C,
    flows: &[(usize, usize)],
    (ways, threads): (u64, usize),
) -> Result<Vec<Vec<f64>>, Box<dyn Error>>
where
    C::Telemetry: Send,
{
    let mut rates = vec![Vec::new(); flows.len()];
    for seed in 1..=ways {
        let (mut network, hosts) = clos(seed, control)?;
        for (id, (from, to)) in (0..).zip(flows) {
            let flow = Flow::new(hosts[*to], id, 1 << 40);
            network.start(Time::ZERO, hosts[*from], flow)?;
        }
        let (inputs, nodes) = network.build()?;
        let mut run = Parallel::new(inputs, threads);
        let mut before = vec![0; flows.len()];
        for end in [WARM, WARM * 2] {
            run.run(Time::ZERO + end, &mut ())?;
            for (id, (from, _)) in flows.iter().enumerate() {
                let host = run.node(nodes.hosts[*from]).host().ok_or("a host")?;
                let done = host.transport().snd_una(id as u32).ok_or("a flow")?;
                if end > WARM {
                    let bits = (done - before[id]) as f64 * 8.0;
                    rates[id].push(bits * 1e3 / WARM.as_ps() as f64);
                }
                before[id] = done;
            }
        }
    }
    for rates in &mut rates {
        rates.sort_by(f64::total_cmp);
    }
    Ok(rates)
}

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ways, threads] = numbers(&words, [20, 1])?;
    let threads = threads as usize;
    let both = |flows: &[(usize, usize)]| -> Result<_, Box<dyn Error>> {
        let pfc = run(&FixedRate(Rate::of(SPEED)), flows, (ways, threads))?;
        Ok((pfc, run(&Dcqcn::new(DCQCN), flows, (ways, threads))?))
    };
    let three = |rates: &[f64]| {
        let at = |part: usize| rates[(rates.len() - 1) * part / 4];
        format!("{:>5.1} {:>5.1} {:>5.1}", at(0), at(2), at(4))
    };
    println!("unfairness: min, median and max throughput in Gb/s");
    println!("      PFC alone           with DCQCN");
    let (pfc, dcqcn) = both(&[(0, 19), (5, 19), (10, 19), (15, 19)])?;
    for (n, (pfc, dcqcn)) in pfc.iter().zip(&dcqcn).enumerate() {
        println!("  H{}  {}   {}", n + 1, three(pfc), three(dcqcn));
    }
    println!("victim flow: the same, by the number of senders in rack 3");
    for senders in 0..=2 {
        let mut flows = vec![(4, 5)];
        flows.extend((0..4).map(|host| (host, 19)));
        flows.extend((10..10 + senders).map(|host| (host, 19)));
        let (pfc, dcqcn) = both(&flows)?;
        println!("  {senders}   {}   {}", three(&pfc[0]), three(&dcqcn[0]));
    }
    Ok(())
}
