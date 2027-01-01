//! a torus: how far its hosts are from each other, and what keeps its rings from deadlock

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::program::dimension_order::DimensionOrder;
use margay::model::{
    Buffer, Cbfc, Classes, CreditLimit, Flow, HostId, Link, Network, NetworkError, OpenLoop,
    Program, Queue, Record, Speed, Torus, open_loop,
};
use std::convert::Infallible;
use std::fmt::Debug;

const LINK: Link = Link::new(Speed::gbps(800), Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(100);
const PACKET: u32 = 1_000;
const SENDER: open_loop::Config = open_loop::Config {
    mss: PACKET,
    header_size: 0,
    class: 0,
    spray: false,
};
const FABRIC: Torus = Torus {
    shape: &[],
    hosts_per_switch: 1,
    links_per_host: 1,
    latency: LATENCY,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &[Queue::new(u64::MAX); 2],
    host_queues: &[Queue::new(u64::MAX); 2],
};

/// what so many bytes take on a link
fn bytes(count: u32) -> Duration {
    Duration::from_ps(10) * u64::from(count)
}

/// sender, id and FCT of every flow that arrives in full
fn finish<S>(network: Network<OpenLoop, (), S>) -> Vec<(HostId, u32, Duration)>
where
    S: Program<open_loop::Header, Message = Infallible>,
    S::Record: Clone + PartialEq + Debug,
{
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    Both::with_checksum(inputs)
        .run(Time::MAX, &mut trace)
        .unwrap();
    let done = trace.into_iter().map(|(_, _, record)| match record {
        Record::Transport(open_loop::Completion { src, flow, fct, .. }) => (src, flow, fct),
        _ => panic!("{record:?}"),
    });
    done.collect()
}

#[test]
fn a_packet_takes_the_shorter_way_around_each_ring() {
    fn check<S>(shape: &[u32], program: S)
    where
        S: Program<open_loop::Header, Message = Infallible>,
        S::Record: Clone + PartialEq + Debug,
    {
        let mut network = Network::with_program(1, program);
        let torus = Torus { shape, ..FABRIC };
        let hosts = torus.build(&mut network, |_| (OpenLoop::new(SENDER), ()));
        let count = hosts.unwrap().hosts.len() as u32;
        let mut want = Vec::new();
        for (from, to) in (0..count).flat_map(|from| (0..count).map(move |to| (from, to))) {
            if from == to {
                continue;
            }
            // one packet at a time
            let at = Time::ZERO + Duration::from_us(10) * want.len() as u64;
            let flow = Flow::new(HostId(to), to, PACKET.into());
            network.start(at, HostId(from), flow).unwrap();
            let mut stride = count;
            let hops = shape.iter().map(|size| {
                stride /= size;
                let [from, to] = [from, to].map(|host| host / stride % size);
                from.abs_diff(to).min(size - from.abs_diff(to))
            });
            let hops = u64::from(hops.sum::<u32>());
            let fct = (bytes(PACKET) + LINK.delay) * (hops + 2) + LATENCY * (hops + 1);
            want.push((HostId(from), to, fct));
        }
        assert_eq!(finish(network), want, "{shape:?}");
    }
    for shape in [&[2][..], &[5], &[4, 3], &[2, 3, 4]] {
        check(shape, ());
        check(shape, DimensionOrder::new(shape));
        check(shape, DimensionOrder::new(shape).without_dateline());
    }
}

/// a buffer takes 2 packets of a class. where every host of a ring sends 3 hops ahead, all buffers
/// fill up with packets that wait for each other, unless some go in a second class
#[test]
fn a_second_virtual_channel_keeps_a_ring_from_deadlock() {
    fn ends<S>(shape: &[u32], program: S, to: impl Fn(u32) -> Vec<u32>) -> usize
    where
        S: Program<open_loop::Header, Message = Infallible>,
        S::Record: Clone + PartialEq + Debug,
    {
        let mut network = Network::with_program(1, program);
        network.buffer(Buffer {
            cbfc: Some(Cbfc {
                classes: Classes::of(&[0, 1]),
                credit_size: 100,
                overhead: 0,
                limit: CreditLimit::PerClass(2 * PACKET / 100),
                cf_min_timer: 100,
                cc_msg_timer: Duration::from_us(10),
                latency: Duration::ZERO,
            }),
            ..Buffer::new(1 << 20)
        });
        let torus = Torus { shape, ..FABRIC };
        let ids = torus.build(&mut network, |_| (OpenLoop::new(SENDER), ()));
        for from in ids.unwrap().hosts {
            for (id, to) in (0..).zip(to(from.0)) {
                let flow = Flow::new(HostId(to), id, u64::from(50 * PACKET));
                network.start(Time::ZERO, from, flow).unwrap();
            }
        }
        finish(network).len()
    }
    let ahead = |from: u32| vec![(from + 3) % 8];
    let ring = DimensionOrder::new(&[8]);
    assert_eq!(ends(&[8], ring.clone().without_dateline(), ahead), 0);
    assert_eq!(ends(&[8], ring, ahead), 8);
    // all pass the first switch of a ring, and then meet on the same ring of the next dimension
    let turn = |from: u32| match from / 8 {
        3 => vec![8 + (from + 3) % 8],
        _ => vec![],
    };
    assert_eq!(ends(&[4, 8], DimensionOrder::new(&[4, 8]), turn), 8);
    let all = |from: u32| (0..16).filter(|to| *to != from).collect();
    assert_eq!(ends(&[4, 4], DimensionOrder::new(&[4, 4]), all), 16 * 15);
}

/// the 2 ways to the far side of a ring are as long, and entropy values pick one
#[test]
fn flows_take_both_ways_around_a_ring() {
    let mut network = Network::with_program(1, DimensionOrder::new(&[4]));
    let torus = Torus {
        shape: &[4],
        hosts_per_switch: 2,
        ..FABRIC
    };
    let ids = torus.build(&mut network, |_| (OpenLoop::new(SENDER), ()));
    let hosts = ids.unwrap().hosts;
    // from each host of switch 0 to one of switch 2
    for id in [0, 1] {
        let flow = Flow::new(hosts[4 + id], id as u32, u64::from(9 * PACKET));
        network.start(Time::ZERO, hosts[id], flow).unwrap();
    }
    let alone = bytes(12 * PACKET) + LINK.delay * 4 + LATENCY * 3;
    let ends = finish(network).into_iter().map(|(.., fct)| fct);
    assert_eq!(ends.collect::<Vec<_>>(), [alone; 2]);
}

#[test]
fn a_ring_takes_2_switches() {
    let mut network = Network::<OpenLoop>::new(1);
    let torus = Torus {
        shape: &[4, 1],
        ..FABRIC
    };
    let ids = torus.build(&mut network, |_| (OpenLoop::new(SENDER), ()));
    assert_eq!(ids.unwrap_err(), NetworkError::Torus(1));
}
