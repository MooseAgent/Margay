//! how often the flows of a sprayed fabric keep their rates, which is what a simulator that
//! skips steady states waits for (docs/acceleration.md):
//!   cargo run --release --features mimalloc --example ue_1_1_steady [-- windows]
//! 128 hosts at 800 Gb/s under a fat tree, Ultra Ethernet with NSCC as uet-htsim has it.
//! every flow crosses the core and has data all the time, with 1, 2 or 8 flows to a receiver.
//! a flow is steady if its rates in five windows in a row are within some percent of their
//! mean. prints in what share of the windows a flow is, all flows to one receiver are, and
//! all flows are

mod options;

use margay::kernel::{Duration, Parallel, Time};
use margay::model::paths::Spray;
use margay::model::presets::ue_1_1;
use margay::model::presets::uet_htsim_65ea315::{self, DELAY, EVS, HEADER_SIZE, MSS, SPRAYING};
use margay::model::uet::Nscc;
use margay::model::{FatTree, Flow, Link, Marking, Network, Queue, Random, Speed, Trimming, Uet};
use options::numbers;
use std::error::Error;

const SPEED: Speed = Speed::gbps(800);
const HOSTS: u32 = 128;
const PACKET: u64 = (MSS + HEADER_SIZE) as u64;
/// windows in a row
const ROW: usize = 5;

/// bytes that arrive for each flow, window by window
fn arrivals(
    per_receiver: u32,
    window: u64,
    windows: usize,
) -> Result<Vec<Vec<f64>>, Box<dyn Error>> {
    let link = Link::new(SPEED, DELAY);
    // a packet and its ACK over the six links of the longest path
    let base_rtt = (DELAY * 2 + SPEED.time(PACKET) + SPEED.time(HEADER_SIZE.into())) * 6;
    let bdp = ue_1_1::bdp(SPEED, base_rtt).next_multiple_of(PACKET);
    let trimming = Trimming {
        size: HEADER_SIZE,
        class: 0,
        newest: true,
        last_hop: true,
    };
    let data = Queue {
        marking: Some(Marking {
            kmin: bdp / 5,
            kmax: bdp * 4 / 5,
            ..ue_1_1::marking(bdp)
        }),
        trimming: Some(trimming),
        ..Queue::new(bdp)
    };
    let queues = [Queue::new(2 * bdp), data];
    let config = uet_htsim_65ea315::uet(SPEED, bdp);
    let control = Nscc::new(uet_htsim_65ea315::nscc(SPEED, base_rtt, true));
    let mut network = Network::new(1);
    let tree = FatTree {
        k: 8,
        hosts_per_edge: 4,
        latency: Duration::ZERO,
        host_link: link,
        fabric_link: link,
        switch_queues: &queues,
        host_queues: &[Queue::new(u64::MAX); 2],
    };
    let tree = tree.build(&mut network, |host| {
        let spray = Spray::new(SPRAYING, EVS, Random::new(1, host, 0));
        (Uet::new(config, control.clone(), spray), ())
    })?;
    let senders = if per_receiver == 1 { HOSTS } else { HOSTS / 2 };
    let flows: Vec<_> = (0..senders)
        .map(|from| (from, (HOSTS / 2 + from / per_receiver) % HOSTS))
        .collect();
    for (id, (from, to)) in (0..).zip(&flows) {
        let flow = Flow::new(tree.hosts[*to as usize], id, 1 << 32);
        network.start(Time::ZERO, tree.hosts[*from as usize], flow)?;
    }
    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let mut before = vec![0; flows.len()];
    let mut rows = Vec::new();
    for at in 1..=windows as u64 {
        run.run(Time::ZERO + base_rtt * window * at, &mut ())?;
        let mut row = Vec::new();
        for ((from, to), before) in flows.iter().zip(&mut before) {
            let host = run.node(nodes.hosts[*to as usize]).host().ok_or("a host")?;
            let now = host.transport().rcvd_bytes(tree.hosts[*from as usize]);
            row.push((now - std::mem::replace(before, now)) as f64);
        }
        rows.push(row);
    }
    Ok(rows)
}

fn main() -> Result<(), Box<dyn Error>> {
    let words: Vec<String> = std::env::args().skip(1).collect();
    let [windows] = numbers(&words, [100])?.map(|count| count as usize);
    for per_receiver in [1, 2, 8] {
        for window in [1, 4, 10] {
            let rows = arrivals(per_receiver, window, windows)?;
            for percent in [5.0, 10.0] {
                let mut shares = [0.0; 3];
                for row in rows.windows(ROW) {
                    let steady: Vec<bool> = (0..rows[0].len())
                        .map(|flow| {
                            let mean = row.iter().map(|of| of[flow]).sum::<f64>() / ROW as f64;
                            let most = mean * percent / 100.0;
                            row.iter().all(|of| (of[flow] - mean).abs() <= most)
                        })
                        .collect();
                    for (share, flows) in
                        (shares.iter_mut()).zip([1, per_receiver as usize, steady.len()])
                    {
                        let groups = steady.chunks(flows);
                        let count = groups.len() as f64;
                        let whole = groups.filter(|group| group.iter().all(|flow| *flow));
                        *share += whole.count() as f64 / count;
                    }
                }
                let of = |share: f64| 100.0 * share / (windows + 1 - ROW) as f64;
                println!(
                    "{per_receiver} flows per receiver, windows of {window} base RTTs, within {percent}%: \
                     1 flow {:.0}%, all of a receiver {:.0}%, all {:.0}%",
                    of(shares[0]),
                    of(shares[1]),
                    of(shares[2])
                );
            }
        }
    }
    Ok(())
}
