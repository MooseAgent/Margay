// SPDX-License-Identifier: MIT
//! cost per packet-hop by what the switches do and how busy the network is. the network of `clos`,
//! with options:
//!
//!   programs [program=none] [leaves=16] [each=16] [packets=20000] [bytes=4096] [busy=1]
//!            [credits=0] [threads=1]
//!
//! `program`: none, csig (at egress), pass (at ingress, forwards as is), drill, tables (picks the
//! port at ingress from a table of its own). `busy=n`: one host in n sends. `credits=1`: CBFC with
//! room for 2 BDP

#![allow(clippy::disallowed_methods)]

mod fabric;

use fabric::{HOST, LATENCY, SEED, TO_HOST, TRUNK, timed};
use margay::kernel::{Parallel, Time};
use margay::model::presets::ue_1_1::CSIG_INTERVAL;
use margay::model::program::csig::{Csig, SignalType};
use margay::model::program::drill::Drill;
use margay::model::program::{Asic, PacketOf, Program, Stages};
use margay::model::{
    Buffer, Cbfc, CreditLimit, Device, Flow, Network, OpenLoop, Queue, open_loop,
};
use std::convert::Infallible;

const QUEUES: [Queue; 2] = [Queue::new(1 << 20), Queue::new(1 << 30)];
const HEADER: u32 = 64;

/// looks at each packet, and forwards it as a switch without a program does
#[derive(Clone, Default)]
struct Pass {
    packets: u64,
}

impl<H> Program<H> for Pass {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type PortState = ();
    const STAGES: Stages = Stages::Pipelines;
    const PICKS_NEXT_HOPS: bool = false;
    const FLOWS_BY_ENTROPY: bool = false;

    #[inline(always)]
    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: PacketOf<H, Self>, asic: &mut X) {
        self.packets += 1;
        asic.forward(packet);
    }
}

/// picks a port by the entropy value from the next hops
#[derive(Clone, Default)]
struct Tables;

impl<H> Program<H> for Tables {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type PortState = ();
    const STAGES: Stages = Stages::Pipelines;

    #[inline(always)]
    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: PacketOf<H, Self>, asic: &mut X) {
        let ports = asic.next_hops(packet.dst);
        let port = ports[(packet.entropy as usize) % ports.len()];
        asic.send(port, packet);
    }
}

struct Options(Vec<(String, String)>);

impl Options {
    fn get(&self, name: &str, other: u64) -> u64 {
        let found = self.0.iter().find(|(key, _)| key == name);
        found.map_or(other, |(_, value)| value.parse().expect("a number"))
    }

    fn word(&self, name: &str) -> Option<&str> {
        self.0.iter().find(|(key, _)| key == name).map(|(_, value)| &value[..])
    }
}

fn run<S: Program<open_loop::Segment>>(options: &Options, program: S)
where
    OpenLoop: margay::model::MessageHandler<S::Message>,
    Device<OpenLoop, (), S>:
        margay::kernel::Node<Message: Send, Body: Send, Input: Send, Record: Send> + Send,
{
    let (leaves, each) = (options.get("leaves", 16) as u32, options.get("each", 16) as u32);
    let (packets, busy) = (options.get("packets", 20_000), options.get("busy", 1) as usize);
    let (bytes, threads) = (options.get("bytes", 4_096) as u32, options.get("threads", 1) as usize);
    let mut network = Network::with_program(SEED, program);
    if options.get("credits", 0) > 0 {
        // 800 Gb/s for the longest link and back, twice
        let credits = 4 * 260 * 100 / 64;
        network.buffer(Buffer {
            cbfc: Some(Cbfc {
                classes: 0b10,
                credit_size: 64,
                overhead: 0,
                limit: CreditLimit::PerClass(credits),
                cf_min_timer: 128,
                cc_msg_timer: margay::kernel::Duration::from_us(10),
            }),
            ..Buffer::new(1 << 30)
        });
    }
    let spines: Vec<_> = (0..each).map(|_| network.switch(LATENCY)).collect();
    let mut hosts = Vec::new();
    for _ in 0..leaves {
        let leaf = network.switch(LATENCY);
        for spine in &spines {
            network.link(leaf, *spine, TRUNK, &QUEUES).unwrap();
        }
        for _ in 0..each {
            let burst = OpenLoop::new(open_loop::Config {
                mss: bytes,
                header: HEADER,
                class: 1,
                spray: true,
            });
            let host = network.host(leaf, [TO_HOST, HOST], (&QUEUES, &QUEUES), burst, ());
            hosts.push(host.unwrap());
        }
    }
    for (from, to) in hosts.iter().zip(hosts.iter().cycle().skip(hosts.len() / 2)).step_by(busy) {
        let message = Flow::new(*to, 0, packets * u64::from(bytes));
        network.start(Time::ZERO, *from, message).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Parallel::new(inputs, threads);
    let took = timed(|| run.run(Time::MAX, &mut ()).unwrap());
    let hops: u64 = (run.nodes()).map(|node| node.ports().map(|port| port.counters().packets).sum::<u64>()).sum();
    assert_eq!(hops, 4 * packets * hosts.len().div_ceil(busy) as u64);
    println!(
        "{hops} packet-hops, {} events, {:.1} ns per packet-hop",
        run.events(),
        took / hops as f64
    );
}

fn main() {
    let words = std::env::args().skip(1).filter(|word| !word.starts_with("--"));
    let options = Options(
        words
            .map(|word| {
                let (key, value) = word.split_once('=').expect("KEY=VALUE");
                (key.to_string(), value.to_string())
            })
            .collect(),
    );
    match options.word("program").unwrap_or("none") {
        "none" => run(&options, ()),
        "csig" => run(&options, Csig { signal: SignalType::MinRelativeAbw, interval: CSIG_INTERVAL }),
        "pass" => run(&options, Pass::default()),
        "tables" => run(&options, Tables),
        "drill" => run(&options, Drill::new(2, 1)),
        other => panic!("no program {other}"),
    }
}
