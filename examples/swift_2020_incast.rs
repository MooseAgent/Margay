//! what a window below one packet and the scaling of the target delay do for Swift (Kumar et
//! al., SIGCOMM 2020, table 3 and figures 17, 21 and 22):
//!   cargo run --release --features mimalloc --example swift_2020_incast [-- near=50 far=0 flows=100 target=25 min=0.001 flow=1 hop=1 buffer=0 over=100]
//! `near` hosts at the receiver's switch and `far` hosts two switches away send it `flows`
//! long flows each, all links at 50 Gb/s. `target`: base target in us. `min`: the minimum
//! window in packets. `flow` and `hop`: flow scaling and topology scaling, on or off.
//! `buffer`: what the port to the receiver holds in kB, 0 for no limit. prints, from 20 ms on
//! and over so many ms, the receiver's goodput, the mean RTT, the part of the packets lost and
//! Jain's index over the flows, or with two flows the goodput of each. without arguments it
//! runs the cases of the paper

mod options;

use margay::kernel::{Duration, NodeId, Parallel, Time};
use margay::model::presets::csg_htsim_841d9e7::{SWIFT, swift};
use margay::model::program::telemetry::Telemetry;
use margay::model::roce::Config;
use margay::model::roce::swift::{Hops, Swift};
use margay::model::roce::{CongestionControl, Feedback, Start};
use margay::model::{Flow, HostId, Link, Network, Queue, Rate, Roce, Speed};
use options::Options;
use std::error::Error;

const GBPS: u64 = 50;
const LINK: Link = Link::new(Speed::gbps(GBPS), Duration::from_us(1));
const FROM: Duration = Duration::from_ms(20);

/// Swift, and of the RTTs it was told: their sum in ps, and how many
#[derive(Clone)]
struct Measured {
    swift: Swift,
    rtts: (u64, u64),
}

impl CongestionControl for Measured {
    type Telemetry = Hops;

    fn start(&mut self, start: &Start) {
        self.swift.start(start);
    }

    fn on_ack(&mut self, ack: &Feedback<Hops>) {
        self.rtts = (self.rtts.0 + ack.rtt.as_ps(), self.rtts.1 + 1);
        self.swift.on_ack(ack);
    }

    fn on_loss(&mut self, now: Time) {
        self.swift.on_loss(now);
    }

    fn rate(&mut self, now: Time) -> Rate {
        self.swift.rate(now)
    }

    fn window(&self) -> Option<u64> {
        self.swift.window()
    }
}

#[derive(Clone, Copy)]
struct Case {
    near: u32,
    far: u32,
    flows: u32,
    target: u64,
    min: f64,
    flow: bool,
    hop: bool,
    buffer: u64,
    over: u64,
}

const INCAST: Case = Case {
    near: 50,
    far: 0,
    flows: 100,
    target: 25,
    min: 0.001,
    flow: true,
    hop: true,
    buffer: 0,
    over: 100,
};

/// bytes acknowledged and RTTs of every flow, then what the receiver's port sent and dropped
type Snapshot = (Vec<(u64, (u64, u64))>, u64, u64);

fn run(case: Case) -> Result<(), Box<dyn Error>> {
    let mut config = swift(Rate::of(LINK.speed));
    config.min_cwnd = case.min;
    config.initial_window = 1.0;
    config.base_target = Duration::from_us(case.target);
    if case.hop {
        config.base_target = config.base_target + config.hop_target;
    } else {
        config.hop_target = Duration::ZERO;
    }
    config.flow_scaling = config.flow_scaling.filter(|_| case.flow);
    let control = Measured {
        swift: Swift::new(config),
        rtts: (0, 0),
    };
    let transport = Config {
        rto: (case.buffer > 0).then_some(Duration::from_ms(5)),
        ..SWIFT
    };

    let mut network = Network::with_program(1, Telemetry);
    let [leaf, spine, remote] = [(); 3].map(|()| network.switch(Duration::ZERO));
    let deep = [Queue::new(u64::MAX)];
    let port = match case.buffer {
        0 => deep,
        kilobytes => [Queue::new(kilobytes * 1_000)],
    };
    let host = || Roce::new(transport, control.clone());
    network.host(leaf, LINK, (&port, &deep), host(), ())?;
    for _ in 0..case.near {
        network.host(leaf, LINK, (&deep, &deep), host(), ())?;
    }
    for _ in 0..case.far {
        network.host(remote, LINK, (&deep, &deep), host(), ())?;
    }
    network.link(leaf, spine, LINK, &deep)?;
    network.link(remote, spine, LINK, &deep)?;
    let senders = 1..=case.near + case.far;
    for sender in senders.clone() {
        for id in 0..case.flows {
            let (dst, size) = (HostId(0), 1 << 40);
            network.start(Time::ZERO, HostId(sender), Flow::new(dst, id, size))?;
        }
    }

    let (inputs, nodes) = network.build()?;
    let mut run = Parallel::new(inputs, 1);
    let port: NodeId = nodes.switches[leaf.0 as usize];
    let mut until = |time: Duration| -> Result<Snapshot, Box<dyn Error>> {
        run.run(Time::ZERO + time, &mut ())?;
        let mut flows = Vec::new();
        for sender in senders.clone() {
            let device = run.node(nodes.hosts[sender as usize]);
            let transport = device.host().ok_or("not a host")?.transport();
            for id in 0..case.flows {
                let rtts = transport.congestion(id).ok_or("no such flow")?.rtts;
                flows.push((transport.snd_una(id).ok_or("no such flow")?, rtts));
            }
        }
        let counters = run.node(port).port(0).counters();
        Ok((flows, counters.packets, counters.dropped))
    };
    let over = Duration::from_ms(case.over);
    let (first, second) = (until(FROM)?, until(FROM + over)?);

    let gbps = |bytes: f64| bytes * 8.0 / (over.as_ps() as f64 / 1e3);
    let flows = first.0.iter().zip(&second.0);
    let goodputs: Vec<f64> = flows.map(|(a, b)| gbps((b.0 - a.0) as f64)).collect();
    let rtts = |flows: &[(u64, (u64, u64))]| {
        let sum = |a: (u64, u64), b: &(u64, (u64, u64))| (a.0 + b.1.0, a.1 + b.1.1);
        flows.iter().fold((0, 0), sum)
    };
    let (a, b) = (rtts(&first.0), rtts(&second.0));
    let rtt = (b.0 - a.0) as f64 / (b.1 - a.1) as f64 / 1e6;
    let (sent, lost) = (second.1 - first.1, second.2 - first.2);
    let total: f64 = goodputs.iter().sum();
    let squares: f64 = goodputs.iter().map(|goodput| goodput * goodput).sum();
    let jain = total * total / squares / goodputs.len() as f64;
    print!(
        "{total:.2} Gb/s, RTT {rtt:.1} us, lost {:.4}%, ",
        100.0 * lost as f64 / (sent + lost) as f64
    );
    match goodputs[..] {
        [near, far] => println!("intra-rack {near:.2}, inter-rack {far:.2} Gb/s"),
        _ => println!("Jain's index {jain:.3}"),
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        let names = "near far flows target min flow hop buffer over";
        let options = Options::new(&args, names)?;
        let number = |name, default| options.number(name, default);
        return run(Case {
            near: number("near", 50)? as u32,
            far: number("far", 0)? as u32,
            flows: number("flows", 100)? as u32,
            target: number("target", 25)?,
            min: options.word("min").map_or(Ok(INCAST.min), str::parse)?,
            flow: number("flow", 1)? == 1,
            hop: number("hop", 1)? == 1,
            buffer: number("buffer", 0)?,
            over: number("over", 100)?,
        });
    }
    println!("Figure 17: 100 flows, no scaling");
    for target in (15..=70).step_by(5) {
        let case = Case {
            near: 10,
            flows: 10,
            target,
            flow: false,
            hop: false,
            ..INCAST
        };
        print!("base target {target} us: ");
        run(case)?;
    }
    println!("Table 3: 5,000 flows, buffer of 12.5 MB");
    for min in [0.001, 1.0] {
        print!("minimum window {min}: ");
        run(Case {
            min,
            buffer: 12_500,
            ..INCAST
        })?;
    }
    println!("Figure 21: 5,000 flows, 2 s");
    for flow in [true, false] {
        print!("flow scaling {flow}: ");
        run(Case {
            flow,
            over: 2_000,
            ..INCAST
        })?;
    }
    println!("Figure 22: an intra-rack and an inter-rack flow");
    for hop in [true, false] {
        let case = Case {
            near: 1,
            far: 1,
            flows: 1,
            hop,
            ..INCAST
        };
        print!("topology scaling {hop}: ");
        run(case)?;
    }
    Ok(())
}
