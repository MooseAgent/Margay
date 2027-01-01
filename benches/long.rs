//! cost per packet-hop beside a long link: two sites, each a switch with 16 hosts, and one
//! flow between them at link speed. a pass goes from host to host within a site, so the
//! packets on the link are up to thousands of passes ahead

// the one place that may read the wall clock
#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{HEADER, HOST, LATENCY, PAYLOAD, SEED, TO_HOST, refuse, sizes, timed};
use margay::kernel::{Parallel, Time};
use margay::model::{Device, Flow, Link, Network, OpenLoop, Queue, cable, open_loop};

const USAGE: &str = "long: want no numbers";
const PACKETS: u64 = 250_000;

fn once(metres: u64) -> (u64, f64) {
    let mut network = Network::new(SEED);
    let sites = [(); 2].map(|()| network.switch(LATENCY));
    let queues = [Queue::new(1 << 30)];
    let long = Link {
        delay: cable(metres),
        ..HOST
    };
    network.link(sites[0], sites[1], long, &queues).unwrap();
    let hosts = sites.map(|site| {
        [(); 16].map(|()| {
            let nic = OpenLoop::new(open_loop::Config {
                mss: PAYLOAD,
                header_size: HEADER,
                class: 0,
                spray: false,
            });
            let host = network.host(site, [TO_HOST, HOST], (&queues, &queues), nic, ());
            host.unwrap()
        })
    });
    let flow = Flow::new(hosts[1][0], 0, PACKETS * u64::from(PAYLOAD));
    network.start(Time::ZERO, hosts[0][0], flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut run = Parallel::new(inputs, 1);
    let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
    let ports = run.nodes().flat_map(Device::ports);
    let hops: u64 = ports.map(|port| port.counters().packets).sum();
    assert_eq!(hops, 3 * PACKETS, "every packet over three links");
    ((run.lookahead()).as_ps(), took / hops as f64)
}

fn main() {
    if !sizes(USAGE).is_empty() {
        refuse(USAGE);
    }
    println!("{:>7} {:>13} {:>7}", "km", "passes ahead", "ns/hop");
    for km in [0, 1, 10, 100, 1_000] {
        // the fastest of three runs: the machine is shared
        let runs = [(); 3].map(|()| once(1_000 * km));
        let (step, took) = (runs.into_iter().min_by(|a, b| a.1.total_cmp(&b.1))).expect("three");
        let ahead = cable(1_000 * km).as_ps() / step;
        println!("{km:>7} {ahead:>13} {took:>7.1}");
    }
}
