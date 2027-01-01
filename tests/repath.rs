//! TCP connections that move to another path: when marks say that theirs is congested, and
//! when nothing comes back

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::paths::Repathing;
use margay::model::presets::{dctcp_2010, flowbender_2014};
use margay::model::tcp::{Algorithm, Config, EcnMode, Record as Told, Tcp};
use margay::model::{Flow, Link, Multipath, Network, Queue, Record, Speed, SwitchId, WhileDown};

/// a segment of 1,460 bytes and its header take 1.2 us
const LINK: Link = Link::new(Speed::gbps(10), Duration::from_us(1));
const PATHS: u32 = 4;
const RTO: Duration = Duration::from_ms(1);
const FOREVER: Time = Time::MAX;

/// four spines between two leaves of `pairs` hosts. a flow from each host of the first leaf to
/// one of the second. source routing: a flow starts on the path of its id, and moves to the
/// next. `down`: paths over which nothing gets there, and back. the FCTs and timeouts by flow
fn run(
    (config, repathing): (Config, Option<Repathing>),
    flows: &[(u32, u64)],
    down: [&[u32]; 2],
    multipath: Multipath,
) -> Vec<(Duration, u32)> {
    let mut network = Network::new(1);
    network.multipath(multipath);
    let queue = [Queue {
        marking: Some(dctcp_2010::MARKING_10G),
        ..Queue::new(1 << 30)
    }];
    let leaves = [(); 2].map(|()| network.switch(Duration::ZERO));
    for _ in 0..PATHS {
        let spine = network.switch(Duration::ZERO);
        for leaf in leaves {
            network.link(leaf, spine, LINK, &queue).unwrap();
        }
    }
    let mut host = |leaf: SwitchId| {
        let tcp = Tcp::with_paths(config, Algorithm::RENO, repathing);
        network.host(leaf, LINK, (&queue, &queue), tcp, ()).unwrap()
    };
    let hosts: Vec<_> = flows.iter().map(|_| leaves.map(&mut host)).collect();
    for (leaf, paths) in leaves.into_iter().zip(down) {
        for path in paths {
            let port = (leaf, *path);
            (network.link_down(Time::ZERO, port, FOREVER, WhileDown::Drop)).unwrap();
        }
    }
    for ([src, dst], (id, size)) in hosts.into_iter().zip(flows) {
        let (id, size) = (*id, *size);
        network
            .start(Time::ZERO, src, Flow::new(dst, id, size))
            .unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(inputs);
    run.run(Time::ZERO + Duration::from_ms(200), &mut trace)
        .unwrap();
    let done = trace.into_iter().filter_map(|(.., record)| match record {
        Record::Transport(Told::Completion {
            flow,
            fct,
            timeouts,
            ..
        }) => Some((flow, fct, timeouts)),
        _ => None,
    });
    let mut done: Vec<_> = done.collect();
    done.sort();
    done.into_iter()
        .map(|(_, fct, timeouts)| (fct, timeouts))
        .collect()
}

/// a flow of one segment that starts on path 0
fn one_segment(down: [&[u32]; 2]) -> (Duration, u32) {
    let config = Config {
        protective_reroute: true,
        ..Config::new(RTO)
    };
    run(
        (config, None),
        &[(0, 1_460)],
        down,
        Multipath::SourceRouting,
    )[0]
}

/// four links there and back. a segment takes 1.2 us on each, and an ACK of 40 bytes 32 ns
fn rtt() -> Duration {
    (LINK.delay * 2 + LINK.speed.time(1_500 + 40)) * 4
}

/// RTOs come 1, 3 and 7 ms after the start. each tries the next path
#[test]
fn every_rto_tries_another_path() {
    assert_eq!(one_segment([&[], &[]]), (rtt(), 0));
    assert_eq!(one_segment([&[0], &[]]), (RTO + rtt(), 1));
    assert_eq!(one_segment([&[0, 1], &[]]), (RTO * 3 + rtt(), 2));
    assert_eq!(one_segment([&[0, 1, 2], &[]]), (RTO * 7 + rtt(), 3));
}

/// the segment that comes again for the second time is the third, and its ACK takes another
/// path. if the way there was down too, one RTO more goes by before that
#[test]
fn acks_move_when_a_segment_comes_a_third_time() {
    assert_eq!(one_segment([&[], &[0]]), (RTO * 3 + rtt(), 2));
    assert_eq!(one_segment([&[0], &[0]]), (RTO * 7 + rtt(), 3));
}

/// without it a flow stays where nothing gets through
#[test]
fn a_flow_without_it_stays() {
    let tcp = (Config::new(RTO), None);
    assert!(run(tcp, &[(0, 1_460)], [&[0], &[]], Multipath::SourceRouting).is_empty());
}

/// two flows that ECMP sends over one path of 10 Gb/s get half of it each. with FlowBender they
/// move until each has a path of its own
#[test]
fn flows_on_a_congested_path_part() {
    let ran = |repathing, id| {
        let config = Config {
            ecn: EcnMode::Dctcp(dctcp_2010::DCTCP),
            ..Config::new(Duration::from_ms(10))
        };
        let flows = [(0, 10_000_000), (id, 10_000_000)];
        let tcp = (config, repathing);
        let done = run(tcp, &flows, [&[], &[]], Multipath::Ecmp);
        done.iter().map(|done| done.0).max().unwrap()
    };
    let alone = LINK.speed.time(10_000_000 / 1_460 * 1_500);
    let collide = |id: &u32| ran(None, *id) * 10 > alone * 19;
    let id = (1..40).find(collide).unwrap();
    let fct = ran(Some(flowbender_2014::FLOWBENDER), id);
    assert!(fct * 10 < alone * 12, "{fct:?}");
}
