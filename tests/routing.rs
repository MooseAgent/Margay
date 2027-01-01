//! source routing: the numbers below the count of shortest paths name each of them once

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::{
    Buffer, Flow, HostId, Link, Loss, LossReason, Multipath, Network, NetworkError, OpenLoop,
    Queue, QueueDiscipline, Random, Record, SwitchId, open_loop,
};
use std::collections::BTreeSet;

const LINK: Link = ethernet(800, Duration::from_ns(10));
const ROOMY: [Queue; 1] = [Queue::new(1 << 30)];
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: 936,
    header_size: 64,
    class: 0,
    spray: false,
};

/// the shortest paths from switch 0 to the last of `switches`, by the switches they pass,
/// found by walking every link of `links` onward. every link leads one hop nearer
fn walked(switches: u32, links: &[(u32, u32)]) -> BTreeSet<Vec<u32>> {
    let mut open = vec![vec![0]];
    let mut paths = BTreeSet::new();
    while let Some(path) = open.pop() {
        let at = path[path.len() - 1];
        if at == switches - 1 {
            paths.insert(path);
            continue;
        }
        for (_, to) in links.iter().filter(|(from, _)| *from == at) {
            open.push([&path[..], &[*to]].concat());
        }
    }
    paths
}

/// the switches that a packet with entropy value `entropy` passes from a host at switch 0
/// to a host at the last one, and the paths the directory counts between them
fn taken(switches: u32, links: &[(u32, u32)], entropy: u32) -> (Vec<u32>, u32) {
    one_way(switches, links, entropy, false)
}

/// `taken`, or the same from the last switch to the first: by number all the same
fn one_way(switches: u32, links: &[(u32, u32)], entropy: u32, back: bool) -> (Vec<u32>, u32) {
    let mut network = Network::new(1);
    network.multipath(Multipath::SourceRouting);
    let made: Vec<_> = (0..switches)
        .map(|_| network.switch(Duration::ZERO))
        .collect();
    for (from, to) in links {
        let (from, to) = (made[*from as usize], made[*to as usize]);
        network.link(from, to, LINK, &ROOMY).unwrap();
    }
    let hosts = [made[0], made[made.len() - 1]].map(|switch| {
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport, ());
        host.unwrap()
    });
    let [src, dst] = if back { [hosts[1], hosts[0]] } else { hosts };
    // the open-loop sender gives a flow its id as entropy value
    let flow = Flow::new(dst, entropy, 1);
    network.start(Time::ZERO, src, flow).unwrap();
    let (inputs, nodes) = network.build().unwrap();
    let ends = [hosts[0], hosts[1]].map(|host| nodes.directory.address(host, 0).unwrap());
    let paths = nodes.directory.paths(ends[0], ends[1]);
    let mut run = Both::with_checksum(inputs);
    run.run(Time::MAX, &mut ()).unwrap();
    let carried = |switch: &u32| {
        let mut ports = run.node(nodes.switches[*switch as usize]).ports();
        ports.any(|port| port.counters().packets > 0)
    };
    // links lead from lower switches to higher ones
    ((0..switches).filter(carried).collect(), paths)
}

/// every number below the count names a path of its own, and higher ones start over
fn names_every_path(switches: u32, links: &[(u32, u32)]) -> usize {
    let want = walked(switches, links);
    let count = want.len() as u32;
    let mut seen = BTreeSet::new();
    for entropy in 0..count {
        let (path, counted) = taken(switches, links, entropy);
        assert_eq!(counted, count, "{links:?}");
        assert!(
            seen.insert(path),
            "entropy {entropy} takes a path taken before: {links:?}"
        );
    }
    assert_eq!(seen, want, "{links:?}");
    for entropy in [count, 3 * count + 1, u32::MAX] {
        assert!(want.contains(&taken(switches, links, entropy).0));
    }
    want.len()
}

/// 0-1-3-5, 0-2-3-5 and 0-2-4-5: of the two next hops of switch 0, one leads to one path
/// and the other to two
#[test]
fn next_hops_that_lead_to_unlike_numbers_of_paths_share_no_path() {
    let links = [(0, 1), (0, 2), (1, 3), (2, 3), (2, 4), (3, 5), (4, 5)];
    assert_eq!(names_every_path(6, &links), 3);
}

/// layers of one to four switches between the two ends, and between two layers in a row
/// each link with a chance of one half, and at least one from every switch and into every
/// switch, so that every path is a shortest one
#[test]
fn random_layers_are_routed_in_full() {
    let mut random = Random::new(7, 0, 0);
    let mut below = |bound: u32| random.below(bound.into()) as u32;
    let mut most = 0;
    for _ in 0..40 {
        // the widths, then the switches of each layer
        let mut widths = vec![1];
        widths.extend(
            (0..1 + below(3))
                .map(|_| 1 + below(4))
                .collect::<Vec<u32>>(),
        );
        widths.push(1);
        let mut switches = 0;
        let layer = |width| {
            switches += width;
            switches - width..switches
        };
        let layers: Vec<_> = widths.into_iter().map(layer).collect();
        let mut links = BTreeSet::new();
        for pair in layers.windows(2) {
            for from in pair[0].clone() {
                links.insert((from, pair[1].start + below(pair[1].len() as u32)));
                links.extend(
                    pair[1]
                        .clone()
                        .filter(|_| below(2) == 0)
                        .map(|to| (from, to)),
                );
            }
            for to in pair[1].clone() {
                links.insert((pair[0].start + below(pair[0].len() as u32), to));
            }
        }
        let links: Vec<_> = links.into_iter().collect();
        most = most.max(names_every_path(switches, &links));
    }
    assert!(most > 20, "the largest has {most} paths");
}

/// a leaf-spine fabric, and a fat tree of 2 pods, whose links were made in any order: a number
/// names the same path in both directions
#[test]
fn a_path_of_a_clos_has_one_number_in_both_directions() {
    let leaf_spine: Vec<_> = (1..5).flat_map(|spine| [(0, spine), (spine, 5)]).collect();
    // edge 0, aggregation 1 and 2, cores 3 to 6, aggregation 7 and 8, edge 9
    let mut fat_tree = vec![(0, 1), (0, 2), (7, 9), (8, 9)];
    for core in 3..7 {
        let plane = (core - 3) / 2;
        fat_tree.extend([(1 + plane, core), (core, 7 + plane)]);
    }
    let mut random = Random::new(1, 0, 0);
    for (switches, links) in [(6, leaf_spine), (10, fat_tree)] {
        for _ in 0..20 {
            let mut links = links.clone();
            links.sort_by_cached_key(|_| random.next());
            for entropy in 0..4 {
                let there = one_way(switches, &links, entropy, false);
                assert_eq!(there.1, 4);
                assert_eq!(there, one_way(switches, &links, entropy, true), "{links:?}");
            }
        }
    }
}

/// source routing uses up the entropy value, by which the queue of pFabric knows a flow
#[test]
fn the_queue_of_pfabric_is_refused_under_source_routing() {
    let build = |multipath| {
        let mut network: Network<OpenLoop> = Network::new(1);
        network.multipath(multipath);
        let [a, b] = [(); 2].map(|()| network.switch(Duration::ZERO));
        let queue = Queue {
            discipline: QueueDiscipline::Pfabric,
            ..Queue::new(1 << 20)
        };
        network.link(a, b, LINK, &[queue]).unwrap();
        network.build().map(|_| ()).err()
    };
    assert_eq!(build(Multipath::Ecmp), None);
    assert_eq!(build(Multipath::SourceRouting), Some(NetworkError::Pfabric));
}

/// three cables between two switches. each cut from either end takes one path of three
/// away in both directions, and no other
#[test]
fn a_cut_cable_is_cut_both_ways() {
    let flows = |cut: Option<(u32, u32)>| {
        let mut network = Network::new(1);
        network.multipath(Multipath::SourceRouting);
        let switches = [0; 2].map(|_| network.switch(Duration::ZERO));
        let transport = || OpenLoop::new(OPEN_LOOP);
        // the hosts first at one switch and last at the other: a cable has two numbers
        let left = network.host(switches[0], LINK, (&ROOMY, &ROOMY), transport(), ());
        for _ in 0..3 {
            network
                .link(switches[0], switches[1], LINK, &ROOMY)
                .unwrap();
        }
        let right = network.host(switches[1], LINK, (&ROOMY, &ROOMY), transport(), ());
        let hosts = [left.unwrap(), right.unwrap()];
        if let Some((switch, port)) = cut {
            let port = (switches[switch as usize], port);
            network.link_down(Time::ZERO, port, Time::MAX).unwrap();
        }
        for (from, to) in [(0, 1), (1, 0)] {
            for id in 0..3 {
                let (dst, size) = (hosts[to], 1);
                network
                    .start(Time::ZERO, hosts[from], Flow::new(dst, id, size))
                    .unwrap();
            }
        }
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace: Vec<(Time, NodeId, Record<open_loop::Completion>)> = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        let mut done: Vec<(u32, u32)> = (trace.iter())
            .filter_map(|(_, _, record)| match record {
                Record::Transport(done) => Some((done.src.0, done.flow)),
                _ => None,
            })
            .collect();
        done.sort_unstable();
        done
    };
    let all: Vec<(u32, u32)> = (0..2)
        .flat_map(|src| (0..3).map(move |id| (src, id)))
        .collect();
    assert_eq!(flows(None), all);
    for path in 0..3 {
        let left: Vec<_> = (all.iter().copied())
            .filter(|(_, id)| *id != path)
            .collect();
        // ports 1 to 3 of one switch and 0 to 2 of the other
        assert_eq!(flows(Some((0, path + 1))), left);
        assert_eq!(flows(Some((1, path))), left);
    }
}

/// one flow of 400 packets from switch 0 over four switches to the last. each of the four
/// carries 100, whether the ports of a switch run on their own or share a buffer
#[test]
fn packets_take_the_next_hops_in_turn() {
    for shared in [false, true] {
        let mut network = Network::new(1);
        network.multipath(Multipath::RoundRobin);
        if shared {
            network.buffer(Buffer::new(1 << 30));
        }
        let made: Vec<_> = (0..6).map(|_| network.switch(Duration::ZERO)).collect();
        for middle in &made[1..5] {
            network.link(made[0], *middle, LINK, &ROOMY).unwrap();
            network.link(*middle, made[5], LINK, &ROOMY).unwrap();
        }
        let hosts = [made[0], made[5]].map(|switch| {
            let transport = OpenLoop::new(OPEN_LOOP);
            let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport, ());
            host.unwrap()
        });
        let flow = Flow::new(hosts[1], 7, 400 * (1_000 - 64));
        network.start(Time::ZERO, hosts[0], flow).unwrap();
        let (inputs, nodes) = network.build().unwrap();
        let mut run = Both::new(inputs);
        run.run(Time::MAX, &mut ()).unwrap();
        let switch = run.node(nodes.switches[0]);
        let carried = |port: u32| switch.port(port).counters().packets;
        assert_eq!([0, 1, 2, 3].map(carried), [100; 4], "shared: {shared}");
    }
}

/// a flow of 20 packets between two hosts. returns at which switch how many ended that had no
/// TTL left, and how many arrived
fn expired(mut network: Network<OpenLoop>, [src, dst]: [HostId; 2]) -> (Vec<u64>, u64) {
    let flow = Flow::new(dst, 7, 20 * (1_000 - 64));
    network.start(Time::ZERO, src, flow).unwrap();
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::new(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let ends = nodes.switches.iter().map(|switch| {
        let expired = |(_, node, record): &&(_, _, _)| {
            node == switch
                && matches!(
                    record,
                    Record::Loss(Loss {
                        reason: LossReason::TtlExceeded,
                        ..
                    })
                )
        };
        trace.iter().filter(expired).count() as u64
    });
    let host = run.node(nodes.hosts[1]).host().unwrap().transport();
    let received = match host.completed() {
        0 => host.received(src, 7).map_or(0, |received| received.packets),
        flows => flows * 20,
    };
    (ends.collect(), received)
}

/// a row of switches with a host at each end. in the middle is one more, which makes the kernel
/// take those of the row in two parts, and packets go from the first to the second there
#[test]
fn a_ttl_of_127_lasts_for_126_switches() {
    let far = ethernet(800, Duration::from_ns(400));
    let kinds = [
        Multipath::Ecmp,
        Multipath::SourceRouting,
        Multipath::RoundRobin,
    ];
    let kinds = kinds
        .iter()
        .flat_map(|kind| [(*kind, false), (*kind, true)]);
    for ((multipath, shared), count) in kinds.flat_map(|kind| [126, 127, 140].map(|n| (kind, n))) {
        let mut network = Network::new(1);
        network.multipath(multipath);
        if shared {
            network.buffer(Buffer::new(1 << 30));
        }
        let row: Vec<SwitchId> = (0..=count)
            .map(|_| network.switch(Duration::ZERO))
            .collect();
        for pair in row[..count].windows(2) {
            network.link(pair[0], pair[1], LINK, &ROOMY).unwrap();
        }
        let middle = row[(count - 1) / 2];
        network.link(middle, row[count], LINK, &ROOMY).unwrap();
        let hosts = [row[0], row[count - 1]].map(|switch| {
            let transport = OpenLoop::new(OPEN_LOOP);
            let host = network.host(switch, far, (&ROOMY, &ROOMY), transport, ());
            host.unwrap()
        });
        let (ends, received) = expired(network, hosts);
        let expired = if count > 126 { 20 } else { 0 };
        let mut want = vec![0; count + 1];
        want[126] = expired;
        assert_eq!(
            (ends, received),
            (want, 20 - expired),
            "{count} switches, {multipath:?}"
        );
    }
}

/// switch 0 has a circuit to switch 1 and a cable to switch 2, and gets one to switch 2. what
/// it sends toward switch 1 then comes back over the cable
#[test]
fn a_loop_of_circuits_ends() {
    let mut network = Network::new(1);
    let switches = [(); 3].map(|()| network.switch(Duration::from_ns(100)));
    let ocs = network.ocs(Duration::ZERO);
    for switch in switches {
        network
            .fiber(switch, ocs, LINK, &ROOMY, Duration::ZERO)
            .unwrap();
    }
    network.connect(ocs, 0, 1).unwrap();
    network
        .link(switches[0], switches[2], LINK, &ROOMY)
        .unwrap();
    let hosts = [switches[0], switches[1]].map(|switch| {
        let transport = OpenLoop::new(OPEN_LOOP);
        network
            .host(switch, LINK, (&ROOMY, &ROOMY), transport, ())
            .unwrap()
    });
    network
        .reconfigure(Time::from_ps(150_000), ocs, 0, Some(2))
        .unwrap();
    let (ends, received) = expired(network, hosts);
    assert!(received > 0 && ends[0] + ends[2] > 0, "{received} {ends:?}");
    // the circuit changes under one
    assert_eq!(received + ends.iter().sum::<u64>(), 19);
}
