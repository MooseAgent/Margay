//! the example of the README: 4 DCTCP flows cross a leaf-spine fabric at 10 Gb/s

use margay::kernel::{Parallel, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::{dctcp_2010, tomahawk_ultra_bcm78920};
use margay::model::tcp::{self, Algorithm, Config, EcnMode, Tcp};
use margay::model::{Flow, LeafSpine, Network, Queue, Record, cable};
use std::error::Error;

fn main() -> Result<(), Box<dyn Error>> {
    let queue = [Queue {
        marking: Some(dctcp_2010::MARKING_10G),
        ..Queue::new(1 << 20)
    }];
    let dctcp = Config {
        ecn: EcnMode::Dctcp(dctcp_2010::DCTCP),
        ..Config::new(dctcp_2010::MIN_RTO)
    };
    let mut network = Network::new(1);
    let fabric = LeafSpine {
        leaves: 2,
        spines: 2,
        hosts_per_leaf: 4,
        planes: 1,
        latency: tomahawk_ultra_bcm78920::LATENCY,
        host_link: ethernet(10, cable(2)),
        fabric_link: ethernet(10, cable(50)),
        switch_queues: &queue,
        host_queues: &queue,
    }
    .build(&mut network, |_| (Tcp::new(dctcp, Algorithm::RENO), ()))?;
    // every host of the first leaf sends 10 MB to a host of the second
    for host in 0..4 {
        let flow = Flow::new(fabric.hosts[4 + host], host as u32, 10_000_000);
        network.start(Time::ZERO, fabric.hosts[host], flow)?;
    }

    // on 1 thread
    let (inputs, _) = network.build()?;
    let mut trace = Vec::new();
    Parallel::new(inputs, 1).run(Time::MAX, &mut trace)?;
    for (_, _, record) in trace {
        if let Record::Transport(tcp::Record::Completion { dst, fct, .. }) = record {
            let ms = fct.as_ps() as f64 / 1e9;
            println!("flow to host {}: FCT {ms:.3} ms", dst.0);
        }
    }
    Ok(())
}
