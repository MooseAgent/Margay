//! NDP against arithmetic done by hand, and against itself

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Sequential, Time};
use margay::model::presets::csg_htsim_841d9e7;
use margay::model::{
    Device, FatTree, Flow, Link, LossModel, Multipath, Ndp, Network, Queue, Random, Record, Speed,
    Trimming, ndp,
};
use std::num::NonZeroU64;

/// htsim's network: 100 Gb/s, 1 us a link, no IFG, no switch latency
const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const HOST: [Queue; 2] = [Queue::new(u64::MAX); 2];
/// a packet and an ACK on the wire
const DATA: Duration = Duration::from_ps(80 * 9_064);
const ANSWER: Duration = Duration::from_ps(80 * 64);

fn switch(packets: u64) -> [Queue; 2] {
    let trimming = Some(Trimming {
        bytes: 64,
        class: 0,
        newest: true,
        last_hop: false,
    });
    [
        Queue::new(2 * packets * 9_000),
        Queue {
            trimming,
            ..Queue::new(packets * 9_000)
        },
    ]
}

struct Ran {
    done: Vec<(Time, NodeId, ndp::Completion)>,
    trimmed: u64,
    dropped: u64,
    checksum: String,
}

/// a fat tree of `k`, flows as (from, to, bytes) between hosts by number, all at time zero
fn run(seed: u64, k: u32, queue: u64, flows: &[(u32, u32, u64)]) -> Ran {
    let mut network = Network::new(seed);
    network.multipath(Multipath::SourceRouting);
    let config = csg_htsim_841d9e7::ndp(LINK.speed);
    let host = |number| (Ndp::new(config, Random::new(seed, number, 0)), ());
    let fabric = FatTree {
        k,
        hosts_per_edge: k / 2,
        latency: Duration::ZERO,
        host_link: LINK,
        fabric_link: LINK,
        switch_queues: &switch(queue),
        host_queues: &HOST,
    };
    let tree = fabric.build(&mut network, host).unwrap();
    for ((from, to, bytes), id) in flows.iter().zip(0..) {
        let flow = Flow::new(tree.hosts[*to as usize], id, *bytes);
        network
            .start(Time::ZERO, tree.hosts[*from as usize], flow)
            .unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let ports = run
        .nodes()
        .filter(|node| node.host().is_none())
        .flat_map(Device::ports);
    let (trimmed, dropped) = ports.fold((0, 0), |(trimmed, dropped), port| {
        (
            trimmed + port.counters().trimmed,
            dropped + port.counters().dropped,
        )
    });
    let done = trace
        .into_iter()
        .filter_map(|(time, node, record)| match record {
            Record::Transport(done) => Some((time, node, done)),
            _ => None,
        });
    Ran {
        done: done.collect(),
        trimmed,
        dropped,
        checksum: run.checksum().unwrap().to_string(),
    }
}

/// two hosts on one edge switch: two links each way
fn alone(packets: u64) -> Duration {
    let ran = run(1, 4, 15, &[(0, 1, packets * 9_000)]);
    assert_eq!((ran.done.len(), ran.trimmed, ran.dropped), (1, 0, 0));
    assert_eq!(ran.done[0].2.retransmits, 0);
    ran.done[0].2.fct
}

#[test]
fn a_short_flow_alone_goes_at_the_rate_of_its_line() {
    // the first window of 15 queues at the sender. pulls come 1% slower than the
    // link sends, so for 740 pulls each finds packets still queued: all 223 leave
    // back to back
    let (forward, back) = ((DATA + LINK.delay) * 2, (ANSWER + LINK.delay) * 2);
    assert_eq!(alone(223), forward + DATA * 222 + back);
}

#[test]
fn a_long_flow_alone_goes_at_the_pace_of_its_pulls() {
    // after 740 pulls the sender's queue is empty and a packet leaves when its pull
    // arrives. the acknowledgement of packet 0 carries pull 1, pull p follows p - 1
    // gaps later and frees packet p + 14, which is acknowledged a round trip on
    let (forward, back) = ((DATA + LINK.delay) * 2, (ANSWER + LINK.delay) * 2);
    let gap = csg_htsim_841d9e7::ndp(LINK.speed).pull_interval;
    assert_eq!(gap, Duration::from_ps(732_444));
    assert_eq!(
        alone(2_000),
        forward + gap * (2_000 - 15 - 1) + back + forward + back
    );
}

#[test]
fn an_incast_ends_when_the_last_link_has_carried_it() {
    // fifteen hosts send 100 packets each to host 0: 1,500 packets through one link
    let flows: Vec<_> = (1..16).map(|from| (from, 0, 900_000)).collect();
    let ran = run(1, 4, 15, &flows);
    assert_eq!((ran.done.len(), ran.dropped), (15, 0));
    // what arrives trimmed is sent again, once for each time
    let again: u64 = ran
        .done
        .iter()
        .map(|(.., done)| u64::from(done.retransmits))
        .sum();
    assert_eq!(again, ran.trimmed);
    assert!(again > 100, "{again} sent again");
    // no sooner than the link can carry the packets, and within 3% of that
    let (last, best) = (
        ran.done.iter().map(|(time, ..)| *time).max().unwrap(),
        DATA * 1_500,
    );
    assert!(last >= Time::ZERO + best);
    assert!(
        last.as_ps() < best.as_ps() * 103 / 100,
        "{last} against {best}"
    );
    // pulls go to the flows in turn, so none is done long before the others
    let first = ran.done.iter().map(|(time, ..)| *time).min().unwrap();
    assert!(first.as_ps() > last.as_ps() / 2, "{first} against {last}");
}

#[test]
fn a_permutation_uses_the_network() {
    // every host sends 2 MB to the host eight further: other pods, four paths each
    let flows: Vec<_> = (0..16)
        .map(|from| (from, (from + 8) % 16, 2_000_000))
        .collect();
    let ran = run(1, 4, 15, &flows);
    // sixteen flows on shuffled paths never fill a queue of 15: htsim trims none either
    assert_eq!((ran.done.len(), ran.dropped, ran.trimmed), (16, 0, 0));
    // alone on the link a flow takes 223 packets' time. htsim's flows take up to 1.8 times that
    let link = DATA * 223;
    for (_, _, done) in &ran.done {
        assert!(
            done.fct > link && done.fct.as_ps() < link.as_ps() * 2,
            "{}",
            done.fct
        );
    }
}

#[test]
fn a_run_repeats_and_its_seed_counts() {
    let flows: Vec<_> = (1..16).map(|from| (from, 0, 135_000)).collect();
    let checksum = |seed| run(seed, 4, 8, &flows).checksum;
    assert_eq!(checksum(1), checksum(1));
    assert_ne!(checksum(1), checksum(2));
    assert_eq!(checksum(1), "8d17897e7ed052e0");
}

/// the size of the comparison with htsim in reproductions/ndp-2017: 432 hosts
#[test]
fn many_senders_to_one_take_turns() {
    let flows: Vec<_> = (1..432).map(|from| (from, 0, 135_000)).collect();
    let ran = run(1, 12, 15, &flows);
    assert_eq!((ran.done.len(), ran.dropped), (431, 0));
    let times = ran.done.iter().map(|(time, ..)| time.as_ps());
    let (first, last) = (times.clone().min().unwrap(), times.max().unwrap());
    // htsim's first flow is done at 2,532 us of 4,769. a sender near the receiver
    // must not finish early by sending faster than it is pulled
    assert!(first > last / 2, "{first} against {last}");
    // 6,465 packets through one link at 725,120 ps each
    assert!(
        last > 6_465 * DATA.as_ps() && last < 6_465 * DATA.as_ps() * 102 / 100,
        "{last}"
    );
}

#[test]
fn first_windows_spread_over_the_paths() {
    // 432 first windows at once. on shuffled paths no queue of 15 fills
    let flows: Vec<_> = (0..432)
        .map(|from| (from, (from + 216) % 432, 200_000))
        .collect();
    let ran = run(1, 12, 15, &flows);
    assert_eq!((ran.done.len(), ran.dropped, ran.trimmed), (432, 0, 0));
}

/// host 0 sends a flow of `size` bytes to host 1 over a switch. the link of host 0 loses
/// packets as `loss` says
fn two_hosts(size: u64, loss: LossModel) -> Network<Ndp> {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let config = csg_htsim_841d9e7::ndp(LINK.speed);
    let up = Link { loss, ..LINK };
    let hosts = [0, 1].map(|number| {
        let ndp = Ndp::new(config, Random::new(1, number, 0));
        let host = network.host(switch, [LINK, up], (&HOST, &HOST), ndp, ());
        host.unwrap()
    });
    let flow = Flow::new(hosts[1], 0, size);
    network.start(Time::ZERO, hosts[0], flow).unwrap();
    network
}

/// NDP has no RTO: a packet the link loses is lost for good. the run ends, the flow does
/// not, and its sender still counts it
#[test]
fn a_flow_that_lost_a_packet_is_left_unfinished() {
    for (nth, unfinished) in [(5, 1), (21, 0)] {
        let loss = LossModel::Every(NonZeroU64::new(nth).unwrap());
        let (inputs, nodes) = two_hosts(20 * 9_000, loss).build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        let sender = run.node(nodes.hosts[0]).host().unwrap();
        assert_eq!(
            sender.unfinished_flows(),
            unfinished,
            "every {nth}th packet lost"
        );
        let done = |(.., record): &&(_, _, Record<ndp::Completion>)| {
            matches!(record, Record::Transport(_))
        };
        assert_eq!(trace.iter().filter(done).count(), 1 - unfinished);
    }
}

/// 2^32 packets of 9,000 bytes: the count would start again at 0
#[test]
#[should_panic(expected = "takes 4294967296 packets, and 2^32 - 1 can be counted")]
fn a_flow_of_more_packets_than_can_be_counted_is_refused() {
    let (inputs, _) = (two_hosts(9_000 << 32, LossModel::None).build()).unwrap();
    let _ = Sequential::new(inputs).run(Time::MAX, &mut ());
}
