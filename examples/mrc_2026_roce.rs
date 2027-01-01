//! RoCEv2 where the MRC paper (arXiv 2605.04333) sets it beside MRC: one plane of 16 hosts
//! in 4 racks under 4 spines, all at 400 Gb/s, with ECMP and PFC:
//!   cargo run --release --features mimalloc --example mrc_2026_roce [-- ways ms threads]
//! - balance: the 8 hosts of two racks each send to one of the other two, which fills the
//!   links between switches (Figure 20)
//! - victim: 7 hosts send to one, and an eighth to its neighbour (Figures 18 and 21)
//!
//! each with 1 and with 8 queue pairs per transfer, with PFC alone and with DCQCN. ECMP
//! maps the flows in `ways` ways, one per seed. prints a row for each: the payload throughput
//! of every transfer in Gb/s over `ms` milliseconds, after as many

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::presets::mrc_2026::{FABRIC_LINK_DELAY, HOST_LINK_DELAY, LATENCY, roce};
use margay::model::roce::dcqcn::Dcqcn;
use margay::model::roce::{CongestionControl, FixedRate};
use margay::model::{Flow, LeafSpine, Link, Network, Queue, Rate, Roce, Speed};
use options::numbers;
use std::error::Error;

const SPEED: Speed = Speed::gbps(400);
/// payload in Gb/s of each of `transfers`, one row for every way
fn run<C: CongestionControl + Send>(
    control: &C,
    transfers: &[(usize, usize)],
    queue_pairs: u32,
    (ways, over, threads): (u64, Duration, usize),
) -> Result<Vec<Vec<f64>>, Box<dyn Error>>
where
    C::Telemetry: Send,
{
    let link = |delay| Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(SPEED, delay)
    };
    let data = Queue {
        marking: Some(roce::MARKING),
        ..Queue::new(u64::MAX)
    };
    let queues = [Queue::new(u64::MAX), data];
    let mut rows = Vec::new();
    for seed in 1..=ways {
        let mut network = Network::new(seed);
        network.buffer(roce::BUFFER);
        let fabric = LeafSpine {
            leaves: 4,
            spines: 4,
            hosts_per_leaf: 4,
            planes: 1,
            latency: LATENCY,
            host_link: link(HOST_LINK_DELAY),
            fabric_link: link(FABRIC_LINK_DELAY),
            switch_queues: &queues,
            host_queues: &queues,
        };
        let fabric = fabric.build(&mut network, |_| {
            (Roce::new(roce::ROCE, control.clone()), ())
        })?;
        for (number, (from, to)) in (0..).zip(transfers) {
            for pair in 0..queue_pairs {
                let flow = Flow::new(fabric.hosts[*to], number << 8 | pair, 1 << 40);
                let at = Time::ZERO + Duration::from_us(u64::from(number));
                network.start(at, fabric.hosts[*from], flow)?;
            }
        }
        let (inputs, nodes) = network.build()?;
        let mut run = Parallel::new(inputs, threads);
        let mut before = vec![0; transfers.len()];
        let mut row = Vec::new();
        for end in [over, over * 2] {
            run.run(Time::ZERO + end, &mut ())?;
            row.clear();
            for (number, (from, _)) in transfers.iter().enumerate() {
                let host = run.node(nodes.hosts[*from]).host().ok_or("a host")?;
                let of = |pair| host.transport().snd_una((number as u32) << 8 | pair);
                let done: u64 = (0..queue_pairs).filter_map(of).sum();
                let bits = (done - before[number]) as f64 * 8.0;
                row.push(bits * 1e3 / over.as_ps() as f64);
                before[number] = done;
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [ways, ms, threads] = numbers(&words, [10, 5, 1])?;
    let (over, threads) = (Duration::from_ms(ms), threads as usize);
    let across: Vec<_> = (0..8).map(|host| (host, host + 8)).collect();
    // the victim first
    let mut incast = vec![(7, 13)];
    incast.extend((0..7).map(|host| (host, 12)));
    for (name, transfers) in [("balance", across), ("victim", incast)] {
        for queue_pairs in [1, 8] {
            for dcqcn in [false, true] {
                let over = (ways, over, threads);
                let rows = if dcqcn {
                    run(&Dcqcn::new(roce::DCQCN), &transfers, queue_pairs, over)?
                } else {
                    run(&FixedRate(Rate::of(SPEED)), &transfers, queue_pairs, over)?
                };
                let control = if dcqcn { "DCQCN" } else { "PFC alone" };
                println!("{name}, {queue_pairs} queue pairs, {control}:");
                for row in rows {
                    let row: Vec<String> = row.iter().map(|gbps| format!("{gbps:.0}")).collect();
                    println!("  {}", row.join(" "));
                }
            }
        }
    }
    Ok(())
}
