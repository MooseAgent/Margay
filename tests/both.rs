//! TCP beside RoCEv2 at every host

mod common;

use common::Both as Executors;
use margay::kernel::{Duration, Time};
use margay::model::presets::ns3_datacenter_4dd55d8 as preset;
use margay::model::presets::pfabric_2013::WEB_SEARCH;
use margay::model::program::{Asic, Program};
use margay::model::roce::{self, FixedRate};
use margay::model::tcp::{self, Algorithm, Tcp};
use margay::model::workload::{Arrival, poisson};
use margay::model::{
    Both, Descriptor, Either, Flow, HostId, LeafSpine, Link, Multipath, Network, Queue, Rate,
    Record, Roce, RoundRobin, Speed, Transport,
};
use std::convert::Infallible;
use std::fmt::Debug;

const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
/// class 0 for ACKs, and two that take turns
const QUEUES: [Queue; 3] = {
    let turns = Queue {
        round_robin: Some(RoundRobin::Packet),
        ..Queue::new(1 << 30)
    };
    [Queue::new(1 << 30), turns, turns]
};

fn rdma(class: u8) -> Roce<FixedRate> {
    let config = roce::Config {
        class,
        ack_class: 0,
        ..preset::roce(48, 60, true)
    };
    Roce::new(config, FixedRate(Rate::gbps(100)))
}

fn tcp() -> Tcp {
    let config = tcp::Config {
        mss: 1_008,
        initial_window: 64,
        class: 2,
        ..tcp::Config::new(Duration::from_ms(1))
    };
    Tcp::new(config, Algorithm::RENO)
}

/// flows with an even id
fn is_even(flow: &Flow) -> bool {
    flow.id.is_multiple_of(2)
}

/// says of which class each packet is
#[derive(Clone)]
struct Classes;

impl<H> Program<H> for Classes {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = u8;
    type Registers = ();

    fn ingress<X: Asic<H, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let class = packet.class();
        asic.record(|| class);
        asic.forward(packet);
    }
}

/// two flows of 60 packets from host to host, one by each transport, have their packets on
/// the wire in turn, after the first, which finds the port idle
fn take_turns<T>(second: T)
where
    T: Transport<Record: Clone + PartialEq + Debug> + Send + Clone,
{
    let mut network = Network::with_program(1, Classes);
    let switch = network.switch(Duration::ZERO);
    for _ in 0..2 {
        let both = Both::new(rdma(1), second.clone(), is_even);
        (network.host(switch, LINK, (&QUEUES, &QUEUES), both, ())).unwrap();
    }
    for id in 0..2 {
        let (dst, size) = (HostId(1), 60_000);
        let flow = Flow::new(dst, id, size);
        network.start(Time::ZERO, HostId(0), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut trace = Vec::new();
    let mut run = Executors::new(inputs);
    run.run(Time::MAX, &mut trace).unwrap();
    let classes = trace.iter().filter_map(|(_, _, record)| match record {
        Record::Program(class) if *class > 0 => Some(*class),
        _ => None,
    });
    let classes: Vec<u8> = classes.collect();
    assert_eq!(classes.len(), 120);
    let mut turns = classes[1..119].windows(2);
    assert!(turns.all(|two| two[0] != two[1]), "{classes:?}");
    let host = run.node(nodes.hosts[0]).host().unwrap();
    assert_eq!(host.unfinished_flows(), 0);
}

/// TCP queues 64 segments at its host at once, and RoCEv2 one packet at a time
#[test]
fn a_host_sends_a_packet_of_each_in_turn() {
    take_turns(tcp());
    take_turns(rdma(2));
}

/// when each flow of a host ended
type Ends = Vec<(Time, u32, u32)>;

fn ends<T>(
    flows: &[Arrival],
    transport: impl Fn() -> T,
    id: impl Fn(u32) -> u32,
    done: impl Fn(T::Record) -> Option<u32>,
) -> Ends
where
    T: Transport<Record: Clone + PartialEq + Debug> + Send + Clone,
{
    let mut network = Network::new(1);
    network.multipath(Multipath::Ecmp);
    let fabric = LeafSpine {
        leaves: 2,
        spines: 2,
        hosts_per_leaf: 4,
        planes: 1,
        latency: Duration::from_ns(500),
        host_link: LINK,
        fabric_link: LINK,
        switch_queues: &QUEUES,
        host_queues: &QUEUES,
    };
    let fabric = (fabric.build(&mut network, |_| (transport(), ()))).unwrap();
    for (
        n,
        Arrival {
            start,
            src,
            dst,
            size,
        },
    ) in (0..).zip(flows)
    {
        let dst = fabric.hosts[*dst as usize];
        let (id, size) = (id(n), *size);
        let flow = Flow::new(dst, id, size);
        (network.start(*start, fabric.hosts[*src as usize], flow)).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    Executors::new(inputs).run(Time::MAX, &mut trace).unwrap();
    let ends = trace
        .into_iter()
        .filter_map(|(at, node, record)| match record {
            Record::Transport(record) => Some((at, node.0, done(record)?)),
            _ => None,
        });
    ends.collect()
}

/// flows that all go by one of them end when they do in a network without the other
#[test]
fn without_flows_the_other_changes_nothing() {
    let rate = Rate::gbps(60);
    let until = Time::ZERO + Duration::from_ms(1);
    let flows = poisson(3, 8, WEB_SEARCH, rate, until);
    assert!(flows.len() > 20);
    let roce_done = |record| match record {
        roce::Record::Completion { flow, .. } => Some(flow),
        _ => None,
    };
    let tcp_done = |record| match record {
        tcp::Record::Completion { flow, .. } => Some(flow),
        _ => None,
    };
    let both = || Both::new(rdma(1), tcp(), is_even);
    let first = |record| match record {
        Either::First(record) => roce_done(record),
        Either::Second(_) => None,
    };
    let second = |record| match record {
        Either::First(_) => None,
        Either::Second(record) => tcp_done(record),
    };
    let (even, odd) = (|n| 2 * n, |n| 2 * n + 1);
    let alone = ends(&flows, || rdma(1), even, roce_done);
    assert_eq!(alone.len(), flows.len());
    assert_eq!(ends(&flows, both, even, first), alone);
    let alone = ends(&flows, tcp, odd, tcp_done);
    assert_eq!(alone.len(), flows.len());
    assert_eq!(ends(&flows, both, odd, second), alone);
}
