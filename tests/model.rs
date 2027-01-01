//! ports, switches and hosts against arithmetic done by hand

mod common;

use common::Both;
use margay::kernel::{Checksum, Duration, InputError, NodeId, Time};
use margay::model::presets::ieee_802_3dj_2026::{SPEEDS, ethernet};
use margay::model::presets::tomahawk_ultra_bcm78920;
use margay::model::{
    Address, Device, FatTree, Flow, HostId, Link, LinkState, Loss, LossModel, LossReason, MarkAt,
    Marking, Network, NetworkError, NodeMap, OpenLoop, PortCounters, PortId, Queue, Record,
    RoundRobin, Speed, SwitchId, Trimming, cable, open_loop,
};
use std::num::NonZeroU64;

/// 800 Gb/s
const BYTE: Duration = Duration::from_ps(10);
/// 2 m
const CABLE: Duration = Duration::from_ns(10);
const LATENCY: Duration = Duration::from_ns(250);
const LINK: Link = Link {
    preamble: 8,
    ifg: 12,
    ..Link::new(Speed::per_byte(BYTE), CABLE)
};
/// a full packet: 64 bytes of headers, 936 of payload
const PACKET: u32 = 1_000;
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 1,
    spray: false,
};
/// from one packet's first bit to the next packet's
const SLOT: Duration = Duration::from_ps(10 * (8 + 1_000 + 12));
/// one packet from host to host through one switch: twice its bytes, both cables, the switch
const ACROSS: Duration = Duration::from_ps(2 * 10 * (8 + 1_000) + 2 * 10_000 + 250_000);

const CONTROL: Queue = Queue::new(1 << 20);

fn data(limit: u64) -> Queue {
    Queue::new(limit)
}

fn burst(spray: bool) -> OpenLoop {
    OpenLoop::new(open_loop::Config { spray, ..OPEN_LOOP })
}

type Trace = Vec<(Time, NodeId, Record<open_loop::Completion>)>;

struct Ran {
    run: Both<Device<OpenLoop>>,
    nodes: NodeMap,
    trace: Trace,
}

fn run(network: Network<OpenLoop>) -> Ran {
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Trace::new();
    run.run(Time::MAX, &mut trace).unwrap();
    Ran { run, nodes, trace }
}

impl Ran {
    fn port(&self, switch: SwitchId, port: u32) -> PortCounters {
        let node = self.nodes.switches[switch.0 as usize];
        self.run.node(node).port(port).counters()
    }

    fn host(&self, host: usize) -> &OpenLoop {
        self.run
            .node(self.nodes.hosts[host])
            .host()
            .unwrap()
            .transport()
    }

    /// flows that have arrived: when, from where, their ids and FCTs
    fn received(&self) -> Vec<(Time, HostId, u32, Duration)> {
        let received =
            |(time, _, record): &(Time, NodeId, Record<open_loop::Completion>)| match record {
                Record::Transport(done) => Some((*time, done.src, done.flow, done.fct)),
                _ => None,
            };
        self.trace.iter().filter_map(received).collect()
    }

    fn checksum(&self) -> Checksum {
        self.run.checksum().unwrap()
    }
}

/// hosts on one switch, queues of `queues` everywhere
fn star(hosts: u32, queues: &[Queue]) -> (Network<OpenLoop>, Vec<HostId>) {
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    let hosts = (0..hosts)
        .map(|_| {
            network
                .host(switch, LINK, (queues, queues), burst(false), ())
                .unwrap()
        })
        .collect();
    (network, hosts)
}

#[test]
fn a_frame_takes_its_bytes_its_cables_and_its_switch() {
    let (mut network, hosts) = star(2, &[CONTROL, data(1 << 20)]);
    network
        .start(Time::ZERO, hosts[0], Flow::new(hosts[1], 7, PAYLOAD))
        .unwrap();
    let ran = run(network);
    let want = (Time::ZERO + ACROSS, hosts[0], 7, ACROSS);
    assert_eq!(ran.received(), [want]);
}

#[test]
fn a_switch_that_cuts_through_does_not_wait_for_the_last_bit() {
    let (mut network, hosts) = star(2, &[CONTROL, data(1 << 20)]);
    network.cut_through(0);
    let message = Flow::new(hosts[1], 7, PAYLOAD);
    network.start(Time::ZERO, hosts[0], message).unwrap();
    // the packet's own bytes count once, on the way out of the switch
    let took = Duration::from_ps(ACROSS.as_ps() - BYTE.as_ps() * u64::from(PACKET));
    assert_eq!(run(network).received()[0].0, Time::ZERO + took);
    // with 64 bytes to read first, those count twice
    let (mut network, hosts) = star(2, &[CONTROL, data(1 << 20)]);
    network.cut_through(64);
    network
        .start(
            Time::ZERO,
            hosts[0],
            Flow {
                dst: hosts[1],
                ..message
            },
        )
        .unwrap();
    assert_eq!(run(network).received()[0].0, Time::ZERO + took + BYTE * 64);
}

/// host, two switches that cut through at 64 bytes, host, over links of 100 or 400 Gb/s. the
/// last bit is there no sooner than the slowest link lets it, and where the link into a
/// switch is as fast as any out of it, the packet waits there for 64 bytes alone
#[test]
fn no_bit_leaves_a_switch_before_it_has_come() {
    let queues = [CONTROL, data(1 << 20)];
    let link = |gbps| Link {
        speed: Speed::gbps(gbps),
        ..LINK
    };
    for speeds in 0..8 {
        let speeds = [0, 1, 2].map(|at| if speeds >> at & 1 == 0 { 100 } else { 400 });
        let crosses = |head: Option<u32>| {
            let mut network = Network::new(1);
            head.inspect(|bytes| network.cut_through(*bytes));
            let [a, b] = [(); 2].map(|()| network.switch(LATENCY));
            network.link(a, b, link(speeds[1]), &queues).unwrap();
            let mut host = |at, gbps| {
                let queues = (&queues[..], &queues[..]);
                (network.host(at, link(gbps), queues, burst(false), ())).unwrap()
            };
            let (from, dst) = (host(a, speeds[0]), host(b, speeds[2]));
            let (id, size) = (0, PAYLOAD);
            network
                .start(Time::ZERO, from, Flow::new(dst, id, size))
                .unwrap();
            run(network).received()[0].0 - Time::ZERO
        };
        let wire = |gbps, bytes: u32| Speed::gbps(gbps).time(u64::from(bytes) + 8);
        let on_the_way = CABLE * 3 + LATENCY * 2;
        let whole = speeds.map(|gbps| wire(gbps, PACKET));
        let forward = on_the_way + whole[0] + whole[1] + whole[2];
        assert_eq!(crosses(None), forward, "{speeds:?}");
        let took = crosses(Some(64));
        assert!(
            took >= on_the_way + *whole.iter().max().unwrap(),
            "{speeds:?}"
        );
        // each switch has a port on the cable between them and one to its host
        let waits = |link: u64, other: u64| match link >= other {
            true => wire(link, 64),
            false => wire(link, PACKET),
        };
        let want = waits(speeds[0], speeds[1]) + waits(speeds[1], speeds[2]) + whole[2];
        assert_eq!(took, on_the_way + want, "{speeds:?}");
    }
}

#[test]
fn a_frame_crosses_a_tomahawk_ultra_in_250_ns() {
    // 800 Gb/s over 2 m to a switch whose 250 ns are first bit in to first bit out
    let link = ethernet(800, cable(2));
    let queues = [CONTROL, data(1 << 20)];
    let mut network = Network::new(1);
    let switch = network.switch(tomahawk_ultra_bcm78920::LATENCY);
    network.cut_through(0);
    let host = |network: &mut Network<OpenLoop>| {
        let burst = burst(false);
        network
            .host(switch, link, (&queues, &queues), burst, ())
            .unwrap()
    };
    let (from, to) = (host(&mut network), host(&mut network));
    let message = Flow::new(to, 0, PAYLOAD);
    network.start(Time::ZERO, from, message).unwrap();
    // preamble, cable, switch, then the whole packet and the second cable
    let first_bit_out = Duration::from_ps(8 * 10 + 10_000 + 250_000);
    let rest = Duration::from_ps(10 * (8 + 1_000) + 10_000);
    assert_eq!(
        run(network).received()[0].0,
        Time::ZERO + first_bit_out + rest
    );
}

#[test]
fn a_byte_takes_whole_picoseconds_at_every_standard_speed() {
    for gbps in SPEEDS {
        let link = ethernet(gbps, cable(1));
        assert_eq!(link.speed.time(1).as_ps() * gbps, 8_000, "{gbps} Gb/s");
        assert_eq!(
            (link.preamble, link.ifg, link.delay),
            (8, 12, Duration::from_ns(5))
        );
    }
}

#[test]
fn frames_follow_each_other_at_the_rate_of_the_line() {
    let (mut network, hosts) = star(2, &[CONTROL, data(1 << 20)]);
    let begin = Time::from_ps(12_345);
    network
        .start(begin, hosts[0], Flow::new(hosts[1], 0, 10 * PAYLOAD))
        .unwrap();
    let ran = run(network);
    let took = SLOT * 9 + ACROSS;
    assert_eq!(ran.received(), [(begin + took, hosts[0], 0, took)]);
    assert_eq!(ran.port(SwitchId(0), 1).packets, 10);
    // the start, nine timers at the sender for the next packet, an arrival at each of two hops
    assert_eq!(ran.run.events(), 1 + 9 + 2 * 10);
}

#[test]
fn a_short_frame_waits_behind_a_long_one() {
    let (mut network, hosts) = star(2, &[CONTROL, data(1 << 20)]);
    // a full packet, then one of a single byte of payload: 65 bytes
    network
        .start(Time::ZERO, hosts[0], Flow::new(hosts[1], 0, PAYLOAD + 1))
        .unwrap();
    let ran = run(network);
    // it reaches the switch 730 ps after its start in slot 1, before the full packet
    // has left there with its ifg: one slot after that packet was queued
    let leaves_switch = Duration::from_ps(10 * (8 + 1_000) + 10_000 + 250_000) + SLOT;
    let took = leaves_switch + BYTE * (8 + 65) + CABLE;
    assert_eq!(ran.received()[0].3, took);
    // the flow, a timer of the host, and each packet at the switch and at its host
    assert_eq!(ran.run.events(), 1 + 1 + 2 * 2);
}

/// two senders at full rate into one port. each slot two packets come and one leaves
fn incast(packets: u64, class: Queue) -> (Ran, Vec<HostId>) {
    let (mut network, hosts) = star(3, &[CONTROL, class]);
    for sender in [0, 1] {
        let message = Flow::new(hosts[2], 0, packets * PAYLOAD);
        network.start(Time::ZERO, hosts[sender], message).unwrap();
    }
    (run(network), hosts)
}

/// packets that came whole and trimmed, and when the latest of them came
fn arrived(packets: u64, trimmed: u64, latest: Duration) -> open_loop::Received {
    let mut arrived = open_loop::Received::default();
    (arrived.bytes, arrived.packets) = (packets * PAYLOAD, packets);
    (arrived.trimmed, arrived.latest) = (trimmed, Time::ZERO + latest);
    arrived
}

#[test]
fn a_full_queue_drops_and_neither_sender_wins_the_room() {
    // room for five packets, the one on the wire counted. slot 0: one on the wire, one
    // queued. each slot one more, five at slot 3. from slot 4 on two packets come in the same
    // picosecond, and one of them takes the freed place
    let packets = 1_000;
    let (ran, hosts) = incast(packets, data(5_000));
    let port = ran.port(SwitchId(0), 2);
    let most = packets + 4;
    assert_eq!((port.packets, port.dropped, port.trimmed), (most, 996, 0));
    let [first, second] = [0, 1].map(|sender| ran.host(2).received(hosts[sender], 0).unwrap());
    // the port sends without pause
    assert_eq!(
        first.latest.max(second.latest),
        Time::ZERO + ACROSS + SLOT * (most - 1)
    );
    assert_eq!(first.packets + second.packets, most);
    // each sender takes half of the places, within four standard deviations of 996 draws
    assert!(
        first.packets.abs_diff(second.packets) < 4 * 32,
        "{first:?} {second:?}"
    );
    // a flow that lost packets never completes
    assert_eq!(ran.received(), []);
    // by where the senders attach
    let dropped = |sender| {
        let from = Address::new(SwitchId(0), sender);
        let lost = ran.trace.iter().filter(|(.., record)| matches!(record, Record::Loss(Loss { reason: LossReason::QueueFull, src, bytes: 1_000, .. }) if *src == from));
        lost.count() as u64
    };
    assert_eq!(
        [0, 1].map(dropped),
        [packets - first.packets, packets - second.packets]
    );
}

#[test]
fn a_full_queue_trims_what_may_be_trimmed() {
    let class = Queue {
        trimming: Some(Trimming {
            size: 64,
            class: 0,
            newest: false,
            last_hop: false,
        }),
        ..data(5_000)
    };
    let (ran, hosts) = incast(20, class);
    let port = ran.port(SwitchId(0), 2);
    let (first, second) = (
        ran.host(2).received(hosts[0], 0).unwrap(),
        ran.host(2).received(hosts[1], 0).unwrap(),
    );
    // nothing is lost: every packet arrives, whole or as its headers
    assert_eq!((port.packets, port.dropped), (40, 0));
    let all = |arrived: open_loop::Received| arrived.packets + arrived.trimmed;
    assert_eq!((all(first), all(second)), (20, 20));
    assert_eq!(port.trimmed, first.trimmed + second.trimmed);
    assert_eq!(
        port.bytes,
        (first.packets + second.packets) * 1_000 + port.trimmed * 64
    );
    // without trimming 16 packets would be dropped. two more are trimmed: the headers leave
    // first, 840 ps each, and data falls behind by as much
    assert_eq!(port.trimmed, 18);
    let whole = |arrived: open_loop::Received| arrived.packets * PAYLOAD;
    assert_eq!([first, second].map(whole), [first.bytes, second.bytes]);
    // every packet came, but not whole: neither flow completes
    assert_eq!(ran.received(), []);
}

#[test]
fn a_frame_is_marked_by_what_it_leaves_behind() {
    // marked when more than two packets stay. ten slots fill: two packets come as one leaves, so
    // that of slot j leaves j from slot 2 on, and slots 3 to 10 mark. ten slots drain: 9, 8, .. 0
    // stay, 9 to 3 mark.
    // the same from a ramp that never marks: with a Pmax of 0 only what is above Kmax does
    for (kmin, pmax) in [(2_000, Marking::ALWAYS), (0, 0)] {
        let class = Queue {
            marking: Some(Marking {
                kmin,
                kmax: 2_000,
                pmax,
                at: MarkAt::Dequeue,
                last_hop: true,
            }),
            ..data(1 << 20)
        };
        let (ran, _) = incast(10, class);
        let port = ran.port(SwitchId(0), 2);
        assert_eq!((port.packets, port.marked, port.dropped), (20, 8 + 7, 0));
    }
}

#[test]
fn a_frame_is_marked_by_what_it_finds() {
    // marked when it finds more than two packets, the one on the wire counted. in slot j the
    // first of the two arrivals finds j - 1 and the second j: marks from slot 4 and from slot 3
    let class = Queue {
        marking: Some(Marking {
            kmin: 2_000,
            kmax: 2_000,
            pmax: Marking::ALWAYS,
            at: MarkAt::Enqueue,
            last_hop: true,
        }),
        ..data(1 << 20)
    };
    let (ran, _) = incast(10, class);
    let port = ran.port(SwitchId(0), 2);
    assert_eq!((port.packets, port.marked, port.dropped), (20, 7 + 8, 0));
}

#[test]
fn marks_between_the_thresholds_follow_the_seed() {
    let marked = |seed, pmax| {
        let mut network = Network::new(seed);
        let switch = network.switch(LATENCY);
        let class = Queue {
            marking: Some(Marking {
                kmin: 0,
                kmax: 1 << 20,
                pmax,
                at: MarkAt::Dequeue,
                last_hop: true,
            }),
            ..data(1 << 20)
        };
        let hosts: Vec<_> = (0..3)
            .map(|_| {
                network
                    .host(
                        switch,
                        LINK,
                        (&[CONTROL, class], &[CONTROL, class]),
                        burst(false),
                        (),
                    )
                    .unwrap()
            })
            .collect();
        for sender in [0, 1] {
            let message = Flow::new(hosts[2], 0, 500 * PAYLOAD);
            network.start(Time::ZERO, hosts[sender], message).unwrap();
        }
        let ran = run(network);
        (ran.port(switch, 2).marked, ran.checksum())
    };
    let (some, checksum) = marked(1, Marking::ALWAYS);
    // the queue reaches 500 packets of the 1,048 that would mark every packet
    assert!((100..400).contains(&some), "{some} marked");
    assert_eq!(marked(1, Marking::ALWAYS), (some, checksum));
    assert_ne!(marked(2, Marking::ALWAYS).1, checksum);
    // a Pmax of a tenth marks a tenth as often: 24 on average, with a deviation of 5
    let (fewer, _) = marked(1, Marking::ALWAYS / 10);
    assert!((8..45).contains(&fewer), "{fewer} marked");
}

/// two hosts on a switch. the link from the first host to the switch loses packets
fn lossy(seed: u64, loss: LossModel) -> (Network<OpenLoop>, Vec<HostId>) {
    let mut network = Network::new(seed);
    let switch = network.switch(LATENCY);
    let queues: &[Queue] = &[CONTROL, data(1 << 30)];
    let up = Link { loss, ..LINK };
    let hosts = [[LINK, up], [LINK, LINK]]
        .map(|links| {
            network
                .host(switch, links, (queues, queues), burst(false), ())
                .unwrap()
        })
        .to_vec();
    (network, hosts)
}

#[test]
fn a_line_loses_every_third_frame_one_way() {
    let third = LossModel::Every(NonZeroU64::new(3).unwrap());
    let (mut network, hosts) = lossy(1, third);
    for (from, to) in [(0, 1), (1, 0)] {
        let message = Flow::new(hosts[to], 0, 10 * PAYLOAD);
        network.start(Time::ZERO, hosts[from], message).unwrap();
    }
    let ran = run(network);
    // packets 3, 6 and 9 are gone. the tenth comes when it would have: a lost packet takes
    // its time on the wire
    let took = SLOT * 9 + ACROSS;
    let first = ran.host(1).received(hosts[0], 0);
    assert_eq!(first, Some(arrived(7, 0, took)));
    assert_eq!(ran.received(), [(Time::ZERO + took, hosts[1], 0, took)]);
    let lost: Vec<_> = (ran.trace.iter())
        .filter(|(.., record)| {
            matches!(
                record,
                Record::Loss(Loss {
                    reason: LossReason::Corrupted,
                    ..
                })
            )
        })
        .map(|(time, node, _)| (*time, *node))
        .collect();
    let first = ran.nodes.hosts[0];
    assert_eq!(
        lost,
        [2, 5, 8].map(|slot| (Time::ZERO + SLOT * slot, first))
    );
    let counters = |host: usize| {
        let node = ran.run.node(ran.nodes.hosts[host]);
        node.host().unwrap().port(0).counters()
    };
    assert_eq!((counters(0).packets, counters(0).corrupted), (10, 3));
    assert_eq!((counters(1).packets, counters(1).corrupted), (10, 0));
    assert_eq!(
        ran.port(SwitchId(0), 0).corrupted + ran.port(SwitchId(0), 1).corrupted,
        0
    );
}

#[test]
fn a_line_loses_frames_by_chance_as_the_seed_says() {
    let lost = |seed| {
        // one packet in ten
        let (mut network, hosts) = lossy(seed, LossModel::Bernoulli(429_496_730));
        let message = Flow::new(hosts[1], 0, 20_000 * PAYLOAD);
        network.start(Time::ZERO, hosts[0], message).unwrap();
        let ran = run(network);
        let node = ran.run.node(ran.nodes.hosts[0]);
        (
            node.host().unwrap().port(0).counters().corrupted,
            ran.checksum(),
        )
    };
    let (some, checksum) = lost(1);
    // of 20,000 packets 2,000 on average, with a deviation of 42
    assert!((1_800..2_200).contains(&some), "{some} lost");
    assert_eq!(lost(1), (some, checksum));
    assert_ne!(lost(2).1, checksum);
}

/// one packet in ten is lost, and with link layer retry goes again after 100 ns, as often
/// as it takes: 1/9 times each on average, 2,222 in all with a deviation of 50. nothing is
/// lost for good, and each time costs the flow the packet on the wire and those 100 ns
#[test]
fn a_link_that_retries_is_late_and_loses_nothing() {
    let turnaround = Duration::from_ns(100);
    let chance = 429_496_730;
    let (mut network, hosts) = lossy(1, LossModel::Bernoulli(chance));
    network.link_from((hosts[0], 0)).unwrap().retry = Some(turnaround);
    let message = Flow::new(hosts[1], 0, 20_000 * PAYLOAD);
    network.start(Time::ZERO, hosts[0], message).unwrap();
    let ran = run(network);
    let node = ran.run.node(ran.nodes.hosts[0]);
    let counters = node.host().unwrap().port(0).counters();
    let lost = counters.corrupted;
    assert!((2_000..2_450).contains(&lost), "{lost} lost");
    assert_eq!(counters.packets, 20_000);
    let wire = BYTE * u64::from(8 + PACKET);
    let again = (wire + turnaround) * lost;
    let took = SLOT * 19_999 + ACROSS + again;
    assert_eq!(ran.received(), [(Time::ZERO + took, hosts[0], 0, took)]);
}

/// `leaves` switches with `each` hosts, every leaf linked to every one of `spines`
fn clos(
    seed: u64,
    spines: u32,
    leaves: u32,
    each: u32,
    spray: bool,
) -> (Network<OpenLoop>, Vec<HostId>, Vec<SwitchId>) {
    let mut network = Network::new(seed);
    let queues = [CONTROL, data(1 << 30)];
    let spines: Vec<_> = (0..spines).map(|_| network.switch(LATENCY)).collect();
    let leaves: Vec<_> = (0..leaves).map(|_| network.switch(LATENCY)).collect();
    let mut hosts = Vec::new();
    for leaf in &leaves {
        for spine in &spines {
            network
                .link(
                    *leaf,
                    *spine,
                    Link {
                        delay: CABLE * 10,
                        ..LINK
                    },
                    &queues,
                )
                .unwrap();
        }
        for _ in 0..each {
            hosts.push(
                network
                    .host(*leaf, LINK, (&queues, &queues), burst(spray), ())
                    .unwrap(),
            );
        }
    }
    (network, hosts, leaves)
}

#[test]
fn every_host_reaches_every_other() {
    let (mut network, hosts, _) = clos(1, 2, 3, 2, false);
    for from in &hosts {
        for to in hosts.iter().filter(|to| *to != from) {
            let flow = Flow::new(*to, to.0, 3 * PAYLOAD);
            network.start(Time::ZERO, *from, flow).unwrap();
        }
    }
    let ran = run(network);
    assert_eq!(ran.received().len(), 6 * 5);
    assert!(!ran.trace.iter().any(|(.., record)| matches!(
        record,
        Record::Loss(Loss {
            reason: LossReason::Unroutable | LossReason::QueueFull,
            ..
        })
    )));
}

#[test]
fn sprayed_frames_use_every_path_and_one_flow_uses_one() {
    let uplinks = |spray| {
        let (mut network, hosts, leaves) = clos(1, 4, 2, 1, spray);
        network
            .start(
                Time::ZERO,
                hosts[0],
                Flow::new(hosts[1], 3, 4_000 * PAYLOAD),
            )
            .unwrap();
        let ran = run(network);
        assert_eq!(ran.received().len(), 1);
        [0, 1, 2, 3].map(|port| ran.port(leaves[0], port).packets)
    };
    let sprayed = uplinks(true);
    assert!(
        sprayed.iter().all(|packets| (900..1_100).contains(packets)),
        "{sprayed:?}"
    );
    let mut one = uplinks(false);
    one.sort();
    assert_eq!(one, [0, 0, 0, 4_000]);
}

#[test]
fn a_network_repeats_and_its_seed_counts() {
    let checksum = |seed| {
        let (mut network, hosts, _) = clos(seed, 4, 4, 4, true);
        for (from, to) in hosts.iter().zip(hosts.iter().rev()) {
            network
                .start(Time::ZERO, *from, Flow::new(*to, 0, 200 * PAYLOAD))
                .unwrap();
        }
        run(network).checksum()
    };
    assert_eq!(checksum(5), checksum(5));
    assert_ne!(checksum(5), checksum(6));
    assert_eq!(checksum(5).to_string(), "423c63970f9e21a8");
}

#[test]
fn a_frame_for_nowhere_is_recorded() {
    let (mut network, hosts) = star(1, &[CONTROL, data(1 << 20)]);
    let (near, island) = (SwitchId(0), network.switch(LATENCY));
    let queues = [CONTROL, data(1 << 20)];
    network.link(near, island, LINK, &queues).unwrap();
    let far = network
        .host(
            island,
            LINK,
            (&[CONTROL, data(1 << 20)], &[CONTROL, data(1 << 20)]),
            burst(false),
            (),
        )
        .unwrap();
    let mut routes = network.routes(&LinkState::default()).unwrap().remove(0);
    routes.set_next_hops(island, &[]);
    network.reroute(Time::ZERO, near, routes).unwrap();
    network
        .start(Time::ZERO, hosts[0], Flow::new(far, 0, 1))
        .unwrap();
    let dst = network.address(far, 0).unwrap();
    let ran = run(network);
    let [
        (
            _,
            node,
            Record::Loss(Loss {
                reason: LossReason::Unroutable,
                dst: to,
                ..
            }),
        ),
    ] = &ran.trace[..]
    else {
        panic!("{:?}", ran.trace);
    };
    assert_eq!((*node, *to), (ran.nodes.switches[0], dst));
}

#[test]
fn a_description_is_checked() {
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    let nowhere = SwitchId(1);
    let queues = [CONTROL];
    assert_eq!(
        network.link(switch, nowhere, LINK, &queues).unwrap_err(),
        NetworkError::NoSuchSwitch(nowhere)
    );
    assert_eq!(
        network
            .host(nowhere, LINK, (&queues, &queues), burst(false), ())
            .unwrap_err(),
        NetworkError::NoSuchSwitch(nowhere)
    );
    let nobody = HostId(0);
    let message = Flow::new(nobody, 0, 1);
    assert_eq!(
        network.start(Time::ZERO, nobody, message).unwrap_err(),
        NetworkError::NoSuchHost(nobody)
    );
    // no cable and no host latency: no delay
    let link = Link {
        delay: Duration::ZERO,
        ..LINK
    };
    network
        .host(switch, link, (&queues, &queues), burst(false), ())
        .unwrap();
    let zero = InputError::ZeroDelay {
        from: NodeId(0),
        to: NodeId(1),
    };
    assert!(matches!(network.build(), Err(NetworkError::Input(error)) if error == zero));
}

/// an address in a packet has 16 bits for the switch and 16 for its port, less one value of each
#[test]
fn addresses_have_room_for_65535_switches_and_ports() {
    let refused = |switches, hosts| {
        let mut network = Network::new(1);
        let first = network.switch(LATENCY);
        for _ in 1..switches {
            network.switch(LATENCY);
        }
        let queues: (&[Queue], &[Queue]) = (&[CONTROL], &[CONTROL]);
        let mut hosts = (0..hosts).map(|_| network.host(first, LINK, queues, burst(false), ()));
        match hosts.find_map(Result::err) {
            Some(error) => Some(error),
            None => network.build().err(),
        }
    };
    let too_many = Some(NetworkError::TooMany(65_536));
    assert_eq!(refused(65_536, 1), too_many);
    assert_eq!(refused(1, 65_536), too_many);
}

/// what cannot work is refused where it is set up, and not found later as odd results
#[test]
fn a_fat_tree_has_switches_of_an_even_number_of_ports() {
    for k in [0, 1, 3] {
        let mut network = Network::new(1);
        let tree = FatTree {
            k,
            hosts_per_edge: 1,
            latency: LATENCY,
            host_link: LINK,
            fabric_link: LINK,
            switch_queues: &[CONTROL],
            host_queues: &[CONTROL],
        };
        let made = tree.build(&mut network, |_| (burst(false), ()));
        assert_eq!(made.err(), Some(NetworkError::FatTree(k)));
    }
}

/// said as the flow starts, and not after 2^32 - 1 packets
#[test]
#[should_panic(expected = "takes 4294967296 packets, and 2^32 - 1 can be counted")]
fn a_flow_of_more_packets_than_can_be_counted_is_refused() {
    let (mut network, hosts) = star(2, &[CONTROL, data(1 << 20)]);
    let (dst, size) = (hosts[1], PAYLOAD << 32);
    network
        .start(Time::ZERO, hosts[0], Flow::new(dst, 0, size))
        .unwrap();
    run(network);
}

#[test]
#[should_panic(expected = "a packet of a class the port has no queue for")]
fn a_class_needs_a_queue() {
    // the open-loop sender of these tests sends in class 1
    let (mut network, hosts) = star(2, &[CONTROL]);
    let flow = Flow::new(hosts[1], 0, PAYLOAD);
    network.start(Time::ZERO, hosts[0], flow).unwrap();
    run(network);
}

/// what has no meaning is an error before the run that names the port. a queue without room and a
/// step that marks everything have one
#[test]
fn queues_that_cannot_be_are_refused() {
    let refused = |queues: &[Queue]| match star(1, queues).0.build() {
        Err(NetworkError::Queues(PortId::Switch(SwitchId(0), 0), why)) => Some(why),
        Err(other) => panic!("{other}"),
        Ok(_) => None,
    };
    let plain = data(1 << 20);
    let marking = |kmin, kmax, pmax| Queue {
        marking: Some(Marking {
            kmin,
            kmax,
            pmax,
            at: MarkAt::Enqueue,
            last_hop: true,
        }),
        ..plain
    };
    let trimming = |bytes, class| Queue {
        trimming: Some(Trimming {
            size: bytes,
            class,
            newest: false,
            last_hop: false,
        }),
        ..plain
    };
    let takes_turns = |quantum| Queue {
        round_robin: Some(RoundRobin::Deficit(quantum)),
        ..plain
    };
    let always = Marking::ALWAYS;
    for right in [
        vec![data(0)],
        vec![marking(0, 0, always), plain],
        vec![trimming(1, 1), plain],
        vec![plain, takes_turns(1), takes_turns(9_000), plain],
    ] {
        assert_eq!(refused(&right), None, "{right:?}");
    }
    let in_order = "marking begins no later than it is certain, with a probability of 1 at most";
    for (wrong, why) in [
        (vec![], "a port has a queue at least"),
        (vec![plain; 33], "a port has 32 classes at most"),
        (
            vec![plain, trimming(64, 2)],
            "trimmed packets need a queue of their class",
        ),
        (
            vec![plain, trimming(0, 0)],
            "a trimmed packet has a byte at least",
        ),
        (vec![marking(2, 1, always)], in_order),
        (vec![marking(1, 2, always + 1)], in_order),
        (
            vec![takes_turns(0)],
            "a class with a quantum of 0 never sends",
        ),
        (
            vec![takes_turns(9), plain, takes_turns(9)],
            "classes that take turns are next to each other",
        ),
    ] {
        assert_eq!(refused(&wrong), Some(why));
    }
}

#[test]
fn a_byte_takes_no_whole_picoseconds_at_3200_gbps() {
    let speed = Speed::gbps(3_200);
    assert_eq!(speed, Speed::gbps(800).times(4));
    let times = [1, 2, 3, 1_000].map(|bytes| speed.time(bytes).as_ps());
    assert_eq!(times, [2, 5, 7, 2_500]);
    assert_eq!(speed.bytes(Duration::from_ps(2_499)), 999);
}

/// in a release build too: a time past 2^64 ps does not start again at zero
#[test]
fn times_that_do_not_fit_are_refused() {
    let panics = |compute: fn() -> Duration| std::panic::catch_unwind(compute).is_err();
    assert!(panics(
        || Speed::per_byte(Duration::from_ps(1 << 60)).time(16)
    ));
    assert!(panics(|| Speed::gbps((1 << 61) + 1).time(1)));
    assert!(panics(|| cable(u64::MAX)));
    assert_eq!(
        Speed::per_byte(Duration::from_ps(1 << 60)).time(15),
        Duration::from_ps(15 << 60)
    );
}
