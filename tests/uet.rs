//! the Ultra Ethernet transport: arithmetic on one switch, an incast that trims, a link
//! that loses, several planes, and ports and switches that fail

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::paths::{EvSet, Spray, Spraying};
use margay::model::presets::{csg_htsim_841d9e7, ue_1_1, uet_htsim_65ea315};
use margay::model::program::telemetry::{PathMetadata, Telemetry};
use margay::model::uet::{
    self, Completion, CongestionControl, EarlyLoss, Feedback, NackCause, Nscc, Start, nscc, rccc,
};
use margay::model::{
    Device, Flow, HostId, LeafSpine, Link, LossModel, Multipath, Network, Queue, Random, Record,
    RoundRobin, Speed, Trimming,
};
use std::num::NonZeroU64;

/// 100 Gb/s
const SPEED: Speed = Speed::gbps(100);
const BYTE: u64 = 80;
const HOP: Duration = Duration::from_us(1);
const LINK: Link = Link {
    preamble: 8,
    ifg: 12,
    ..Link::new(SPEED, HOP)
};
/// payload of a full packet, the packet, and an ACK
const MSS: u64 = uet_htsim_65ea315::MSS as u64;
const PACKET: u64 = MSS + 64;
const ACK: u64 = 64;
/// from one packet's first bit to the next packet's, at a port that sends without pause
const SLOT: u64 = BYTE * (8 + PACKET + 12);
/// a packet's first bit at one port to its last at the next
const ACROSS: u64 = BYTE * (8 + PACKET) + 1_000_000;
const ACK_ACROSS: u64 = BYTE * (8 + ACK) + 1_000_000;
/// RTT of a full packet over two links and its ACK back, with nothing queued
const BASE_RTT: Duration = Duration::from_ps(2 * ACROSS + 2 * ACK_ACROSS);
const EARLY: EarlyLoss = EarlyLoss {
    reordering_window: BASE_RTT,
    tail_loss_time: Duration::from_ps(2 * BASE_RTT.as_ps()),
};
const ROOMY: [Queue; 2] = [Queue::new(1 << 30); 2];

const FABRIC: LeafSpine = LeafSpine {
    leaves: 2,
    spines: 4,
    hosts_per_leaf: 1,
    planes: 1,
    latency: Duration::ZERO,
    host_link: LINK,
    fabric_link: LINK,
    switch_queues: &ROOMY,
    host_queues: &ROOMY,
};

type Trace = Vec<(Time, NodeId, Record<Completion>)>;

type Uet = margay::model::Uet<Option<Nscc>>;

/// with NSCC or without
type Setup = (uet::Config, Option<nscc::Config>);

/// as uet-htsim runs it, with queues of one BDP
fn config() -> uet::Config {
    uet_htsim_65ea315::uet(SPEED, ue_1_1::bdp(SPEED, BASE_RTT))
}

fn nscc(trimming: bool) -> Option<nscc::Config> {
    Some(uet_htsim_65ea315::nscc(SPEED, BASE_RTT, trimming))
}

fn setup(trimming: bool) -> Setup {
    (config(), nscc(trimming))
}

fn uet((config, nscc): Setup, host: u32) -> Uet {
    let random = Random::new(7, host, 0);
    let spray = Spray::new(uet_htsim_65ea315::SPRAYING, uet_htsim_65ea315::EVS, random);
    Uet::new(config, nscc.map(Nscc::new), spray)
}

fn run(network: Network<Uet>) -> (Both<Device<Uet>>, Vec<NodeId>, Trace) {
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    (run, nodes.hosts, trace)
}

fn done(trace: &Trace) -> Vec<(u64, Completion)> {
    let done = trace.iter().filter_map(|(time, _, record)| match record {
        Record::Transport(done) => Some((time.as_ps(), *done)),
        _ => None,
    });
    done.collect()
}

/// `senders` hosts and one receiver, host 0, on one switch. each sender has a flow of
/// `packets` full packets for the receiver from time zero. `down`: the queue of the port
/// that faces the receiver, class 0 for ACKs, NACKs and trimmed packets and class 1 for data
fn star(
    setup: Setup,
    senders: u32,
    packets: u64,
    down: &[Queue],
    up: Link,
) -> (Both<Device<Uet>>, Vec<NodeId>, Trace) {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let receiver = (network.host(switch, LINK, (down, &ROOMY), uet(setup, 0), ())).unwrap();
    for sender in 1..=senders {
        let transport = uet(setup, sender);
        let host = (network.host(switch, [LINK, up], (&ROOMY, &ROOMY), transport, ())).unwrap();
        let flow = Flow::new(receiver, sender, packets * MSS);
        network.start(Time::ZERO, host, flow).unwrap();
    }
    run(network)
}

/// eight packets leave back to back: seven slots, then the last packet over two links
/// and its ACK back. the receiver ACKs the first packet, the fifth, which is the fourth
/// since, and the last
#[test]
fn a_short_flow_takes_its_packets_and_one_round_trip() {
    let (run, hosts, trace) = star(setup(true), 1, 8, &ROOMY, LINK);
    let [(at, done)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert_eq!(at, 7 * SLOT + 2 * ACROSS + 2 * ACK_ACROSS);
    assert_eq!(done.fct.as_ps(), at);
    assert_eq!((done.retransmits, done.trimmed, done.timeouts), (0, 0, 0));
    let port = |host: usize| match run.node(hosts[host]) {
        Device::Host(host) => host.ports().next().unwrap().counters(),
        _ => unreachable!(),
    };
    assert_eq!((port(1).packets, port(1).bytes), (8, 8 * PACKET));
    assert_eq!((port(0).packets, port(0).bytes), (3, 3 * ACK));
}

/// a PDC goes on from PSN 0 after 2^32 - 1. packets are trimmed or dropped, lost and late, and
/// up to 12 or 150 of a flow are on their way
#[test]
fn a_pdc_goes_on_after_the_last_psn() {
    let lossy = Link {
        loss: LossModel::Bernoulli(u32::MAX / 50),
        ..LINK
    };
    for (trimming, has_window) in [(true, true), (false, true), (true, false)] {
        let ended = |start_psn: u32| {
            let config = uet::Config {
                start_psn,
                early_loss: Some(EARLY),
                ..config()
            };
            let setup = (config, nscc(trimming).filter(|_| has_window));
            let trimmed = Trimming {
                size: 64,
                class: 0,
                newest: false,
                last_hop: true,
            };
            let data = Queue {
                trimming: trimming.then_some(trimmed),
                ..Queue::new(12 * PACKET)
            };
            let down = [Queue::new(1 << 30), data];
            let (_, _, trace) = star(setup, 3, 150, &down, lossy);
            done(&trace)
        };
        let from_zero = ended(0);
        assert!(from_zero.iter().all(|(_, done)| done.retransmits > 0));
        for before in [64, 128] {
            assert_eq!(ended(0u32.wrapping_sub(before)), from_zero, "{before}");
        }
        // the words of a SACK begin elsewhere
        for before in [1, 77, 149] {
            assert_eq!(ended(0u32.wrapping_sub(before)).len(), 3, "{before}");
        }
    }
}

/// messages are not interleaved on a PDC (UE 1.1, 3.5.8.1): a flow of 1 packet leaves behind the
/// 8 packets of one that started before it
#[test]
fn flows_to_one_host_go_one_after_the_other() {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let host = |network: &mut Network<Uet>, host| {
        network.host(switch, LINK, (&ROOMY, &ROOMY), uet(setup(true), host), ())
    };
    let receiver = host(&mut network, 0).unwrap();
    let sender = host(&mut network, 1).unwrap();
    for (id, packets) in [(0, 8), (1, 1)] {
        let flow = Flow::new(receiver, id, packets * MSS);
        network.start(Time::ZERO, sender, flow).unwrap();
    }
    let (_, _, trace) = run(network);
    let done = done(&trace).into_iter().map(|(at, done)| (done.flow, at));
    let after = |slots| slots * SLOT + 2 * ACROSS + 2 * ACK_ACROSS;
    assert_eq!(done.collect::<Vec<_>>(), [(0, after(7)), (1, after(8))]);
}

/// a last packet shorter than the rest, and a flow of one byte
#[test]
fn the_last_packet_is_as_long_as_what_is_left() {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let setup = setup(true);
    let [receiver, sender] = [0, 1].map(|number| {
        let host = network.host(switch, LINK, (&ROOMY, &ROOMY), uet(setup, number), ());
        host.unwrap()
    });
    for (id, size) in [(0, MSS + 100), (1, 1)] {
        let flow = Flow::new(receiver, id, size);
        let at = Time::ZERO + Duration::from_ms(u64::from(id));
        network.start(at, sender, flow).unwrap();
    }
    let (run, hosts, trace) = run(network);
    let done = done(&trace);
    assert_eq!(done.len(), 2);
    let short = BYTE * (8 + 64 + 1) + 1_000_000;
    assert_eq!(done[1].1.fct.as_ps(), 2 * short + 2 * ACK_ACROSS);
    let Device::Host(host) = run.node(hosts[1]) else {
        unreachable!()
    };
    assert_eq!(
        host.ports().next().unwrap().counters().bytes,
        PACKET + 64 + 100 + 64 + 1
    );
}

/// the queue to the receiver as UE 1.1 recommends it (3.6.17): data trimmed past one
/// BDP, and marked from 0.2 to 0.8 of it as it leaves
fn trimming(last_hop: bool) -> [Queue; 2] {
    let bdp = ue_1_1::bdp(SPEED, BASE_RTT);
    let trimming = Trimming {
        size: 64,
        class: 0,
        newest: false,
        last_hop,
    };
    let data = Queue {
        marking: Some(ue_1_1::marking(bdp)),
        trimming: Some(trimming),
        ..Queue::new(bdp)
    };
    [ROOMY[0], data]
}

/// eight senders start with a window of 1.5 BDP each for a link that holds one: packets
/// are trimmed, NACKed and sent again, none times out, and the link to the receiver is
/// kept busy: all is delivered within 5% of the time the link takes to carry it
#[test]
fn an_incast_is_trimmed_and_fills_the_link() {
    for last_hop in [false, true] {
        let (packets, senders) = (2_000, 8);
        let (_, _, trace) = star(setup(true), senders, packets, &trimming(last_hop), LINK);
        let done = done(&trace);
        assert_eq!(done.len(), senders as usize);
        let trimmed: u32 = done.iter().map(|(_, done)| done.trimmed).sum();
        let again: u32 = done.iter().map(|(_, done)| done.retransmits).sum();
        assert!(trimmed > 100, "{trimmed}");
        assert_eq!(again, trimmed);
        assert!(done.iter().all(|(_, done)| done.timeouts == 0));
        let carried = u64::from(senders) * packets * SLOT;
        let last = done.iter().map(|(at, _)| *at).max().unwrap();
        assert!(last > carried, "{last} {carried}");
        assert!(last < carried * 105 / 100, "{last} {carried}");
    }
}

#[test]
fn a_run_repeats() {
    let checksum = || {
        let (run, ..) = star(setup(true), 8, 100, &trimming(true), LINK);
        run.checksum().unwrap().to_string()
    };
    assert_eq!(checksum(), checksum());
    assert_eq!(checksum(), "6d34a1046a3a7de3");
}

/// without trimming a full queue drops, and a sender learns of a loss by its RTO
#[test]
fn an_incast_without_trimming_times_out_and_ends() {
    let bdp = ue_1_1::bdp(SPEED, BASE_RTT);
    let data = Queue {
        marking: Some(ue_1_1::marking(bdp)),
        ..Queue::new(2 * bdp)
    };
    let (packets, senders) = (2_000, 8);
    let (_, _, trace) = star(setup(false), senders, packets, &[ROOMY[0], data], LINK);
    let done = done(&trace);
    assert_eq!(done.len(), senders as usize);
    assert!(done.iter().all(|(_, done)| done.trimmed == 0));
    let lost: u32 = done.iter().map(|(_, done)| done.timeouts).sum();
    assert!(lost > 0);
    let carried = u64::from(senders) * packets * SLOT;
    let last = done.iter().map(|(at, _)| *at).max().unwrap();
    assert!(last < carried * 2, "{last} {carried}");
}

/// the link from the sender loses every 10th packet it carries. 100 packets take 111
/// transmissions, of which 11 are lost: each is found by the RTO and sent again
#[test]
fn a_lost_packet_is_sent_again_after_its_rto() {
    let lossy = Link {
        loss: LossModel::Every(NonZeroU64::new(10).unwrap()),
        ..LINK
    };
    let (run, hosts, trace) = star(setup(true), 1, 100, &ROOMY, lossy);
    let [(_, done)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert_eq!((done.retransmits, done.trimmed, done.timeouts), (11, 0, 11));
    let Device::Host(host) = run.node(hosts[1]) else {
        unreachable!()
    };
    assert_eq!(
        (
            host.ports().next().unwrap().counters().packets,
            host.ports().next().unwrap().counters().corrupted
        ),
        (111, 11)
    );
}

/// the link from the sender loses every 10th packet. each loss is found long before its
/// RTO: when a packet that left an RTT later has arrived, and the last one when a probe has
#[test]
fn a_lost_packet_is_missed_when_later_ones_arrive() {
    let lossy = Link {
        loss: LossModel::Every(NonZeroU64::new(10).unwrap()),
        ..LINK
    };
    let config = uet::Config {
        early_loss: Some(EARLY),
        ..config()
    };
    let (run, hosts, trace) = star((config, nscc(true)), 1, 1_000, &ROOMY, lossy);
    let [(_, done)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    // 1,000 packets, 111 of them again, and the probe
    let sent = host(&run, hosts[1]).port(0).counters();
    assert_eq!((sent.packets, sent.corrupted), (1_112, 111));
    assert_eq!((done.retransmits, done.trimmed), (111, 0));
    assert_eq!((done.missed, done.timeouts), (111, 0));
}

fn host(run: &Both<Device<Uet>>, node: NodeId) -> &margay::model::HostNode<Uet> {
    run.node(node).host().unwrap()
}

/// two hosts, on one leaf of each of `planes` planes, and what may happen to the network.
/// host 0 has a flow of `packets` full packets for host 1 from time zero. the window is
/// that of all planes together
fn planes(
    planes: u32,
    packets: u64,
    happens: impl FnOnce(&mut Network<Uet>, &[HostId]),
) -> (Both<Device<Uet>>, Vec<NodeId>, u64, Completion) {
    let speed = Speed::gbps(100 * u64::from(planes));
    let config = uet::Config {
        early_loss: Some(EARLY),
        ..uet_htsim_65ea315::uet(speed, ue_1_1::bdp(speed, BASE_RTT))
    };
    let setup = (config, Some(uet_htsim_65ea315::nscc(speed, BASE_RTT, true)));
    let mut network = Network::new(1);
    let fabric = LeafSpine {
        leaves: 1,
        spines: 0,
        hosts_per_leaf: 2,
        planes,
        ..FABRIC
    };
    let host = |number| (uet(setup, number), ());
    let hosts = fabric.build(&mut network, host).unwrap().hosts;
    let flow = Flow::new(hosts[1], 0, packets * MSS);
    network.start(Time::ZERO, hosts[0], flow).unwrap();
    happens(&mut network, &hosts);
    let (run, nodes, trace) = run(network);
    let [(at, done)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    (run, nodes, at, done)
}

/// two planes: eight packets leave four a port, three slots, and the last two arrive
/// together
#[test]
fn a_flow_is_sprayed_over_the_ports_of_its_host() {
    let (run, nodes, at, _) = planes(2, 8, |_, _| {});
    assert_eq!(at, 3 * SLOT + BASE_RTT.as_ps());
    let sent = [0, 1].map(|port| host(&run, nodes[0]).port(port).counters().packets);
    assert_eq!(sent, [4, 4]);
}

/// when half a slot of this number has passed
fn half_past(slot: u64) -> Time {
    Time::from_ps(slot * SLOT + SLOT / 2)
}

/// four planes, and the sender's cables to two of them are cut for 200 slots. 101 packets a port
/// have begun by then, 200 leave on each of the other two meanwhile, and then 100 on each of the
/// four. a packet that is on a cable as it is cut is lost and sent again. between two packets only
/// ACKs are lost, and those that follow on other planes say the same
#[test]
fn a_host_sends_on_the_ports_that_are_up() {
    let between = Time::from_ps(101 * SLOT - 6 * BYTE);
    for (cut, lost) in [(half_past(100), 2), (between, 0)] {
        let packets = 4 * 101 + 2 * 200 + 4 * 100 - u64::from(lost);
        let (run, nodes, at, done) = planes(4, packets, |network, hosts| {
            for port in [2, 3] {
                let whole = cut + Duration::from_ps(200 * SLOT);
                network.link_down(cut, (hosts[0], port), whole).unwrap();
            }
        });
        assert_eq!(at, 400 * SLOT + BASE_RTT.as_ps());
        assert_eq!((done.retransmits, done.timeouts), (lost, 0));
        let sent = [0, 1, 2, 3].map(|port| host(&run, nodes[0]).port(port).counters().packets);
        assert_eq!(sent, [401, 401, 201, 201]);
    }
}

/// the same, with the receiver's cables cut. the sender hears of it in the next ACK, and
/// what it sent there until then is lost, found missing and sent again. it hears of the
/// repair the same way. the paths are not to blame, and none is given up
#[test]
fn a_sender_leaves_the_ports_its_receiver_has_lost() {
    let (run, nodes, at, done) = planes(4, 4 * 101 + 2 * 200 + 4 * 100, |network, hosts| {
        for port in [2, 3] {
            let port = (hosts[1], port);
            network
                .link_down(half_past(100), port, half_past(300))
                .unwrap();
        }
    });
    let sender = host(&run, nodes[0]);
    // per plane at most what leaves in the time of a packet to the cut and of the ACK that
    // tells of it, which waits for the fourth packet to arrive
    let most = 2 * ((ACROSS + 2 * ACK_ACROSS) / SLOT + 3);
    let lost = u64::from(done.missed);
    assert!(0 < lost && lost <= most, "{lost} {most}");
    assert_eq!((done.retransmits, done.timeouts), (done.missed, 0));
    let connections = sender.transport().connections(HostId(1));
    assert_eq!(connections.map(EvSet::retired).sum::<usize>(), 0);
    // a lost packet takes its slot, and at most one probe interval and an RTT pass until
    // the sender uses the two ports again
    let late = lost.div_ceil(4) + BASE_RTT.as_ps().div_ceil(SLOT);
    let whole = 400 * SLOT + BASE_RTT.as_ps();
    assert!(whole < at && at < whole + late * SLOT, "{whole} {at}");
    let sent = [0, 1, 2, 3].map(|port| sender.port(port).counters().packets);
    assert!(sent[2] > 101 + 80 && sent[3] > 101 + 80, "{sent:?}");
}

/// two leaves and four spines, one host a leaf, and source routing, so an entropy value
/// is a spine: three in use, and one to spare. `down`: a spine that fails, when, and when
/// it is back
fn four_paths(
    packets: u64,
    down: Option<(usize, Time, Time)>,
) -> (Both<Device<Uet>>, Vec<NodeId>, Completion) {
    let rtt = Duration::from_ps(4 * ACROSS + 4 * ACK_ACROSS);
    let queue = ue_1_1::bdp(SPEED, rtt);
    let config = uet::Config {
        early_loss: Some(EarlyLoss {
            reordering_window: rtt,
            tail_loss_time: rtt * 2,
        }),
        probe_interval: rtt * 2,
        ..uet_htsim_65ea315::uet(SPEED, queue)
    };
    let control = Nscc::new(uet_htsim_65ea315::nscc(SPEED, rtt, true));
    let mut network = Network::new(1);
    network.multipath(Multipath::SourceRouting);
    let fabric = LeafSpine {
        switch_queues: &trimming(true),
        ..FABRIC
    };
    let spraying = Spraying::Retire {
        probes: 3,
        interval: rtt * 2,
    };
    let host = |number| {
        let spray = Spray::new(spraying, 3, Random::new(7, number, 0));
        (Uet::new(config, Some(control.clone()), spray), ())
    };
    let fabric = fabric.build(&mut network, host).unwrap();
    let flow = Flow::new(fabric.hosts[1], 0, packets * MSS);
    network.start(Time::ZERO, fabric.hosts[0], flow).unwrap();
    if let Some((spine, from, to)) = down {
        network.switch_down(from, fabric.spines[spine], to).unwrap();
    }
    let (run, nodes, trace) = run(network);
    let [(_, done)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    (run, nodes, done)
}

/// a path fails, for good or for a while. its entropy value loses the packets of about one
/// RTT and a reordering window and gives its place to the spare. once three probes have
/// crossed the path it is a spare itself. the flow goes on: the others have room for it.
/// the spine that is the spare is not missed
#[test]
fn a_path_that_fails_is_left_until_probes_cross_it() {
    let packets = 3_000;
    let whole = four_paths(packets, None).2;
    assert_eq!((whole.retransmits, whole.timeouts), (0, 0));
    for back in [None, Some(half_past(1_500))] {
        let until = back.unwrap_or(Time::MAX);
        let mut in_use = 0;
        for spine in 0..4 {
            let (run, nodes, done) = four_paths(packets, Some((spine, half_past(500), until)));
            let lost = u64::from(done.missed);
            assert_eq!((done.retransmits, done.timeouts), (done.missed, 0));
            let sender = host(&run, nodes[0]).transport();
            let given_up: usize = sender.connections(HostId(1)).map(EvSet::retired).sum();
            if lost == 0 {
                assert_eq!((given_up, done), (0, whole));
                continue;
            }
            in_use += 1;
            assert_eq!(given_up, usize::from(back.is_none()));
            // a third of what is sent in an RTT, a window and the time to the dead switch
            let rtt = 4 * ACROSS + 4 * ACK_ACROSS;
            let most = (3 * rtt / SLOT).div_ceil(3);
            assert!(lost <= most, "{lost} {most}");
            // the packets lost, and the time the window was full of them
            let late = (done.fct - whole.fct).as_ps();
            assert!(late < 2 * rtt, "{late}");
        }
        assert_eq!(in_use, 3);
    }
}

/// packets of 4,096 bytes, 16 units of credit, for a receiver that gives out half of what
/// its link carries: four packets every eight slots. a sender starts with eight
fn half_rate() -> Setup {
    let config = uet::Config {
        rccc: Some(rccc::Config {
            max_wnd: 8 * 4_096,
            grant_size: 4 * 4_096,
            grant_interval: Duration::from_ps(8 * PACED),
            splits_demand: false,
            eqds: false,
        }),
        mss: 4_096 - 64,
        ..config()
    };
    let config = uet::Config {
        ack_gen_trigger: 4 * config.mss,
        ..config
    };
    (config, None)
}

/// `SLOT` and `ACROSS` for packets of 4,096 bytes
const PACED: u64 = BYTE * (8 + 4_096 + 12);
const PACED_ACROSS: u64 = BYTE * (8 + 4_096) + 1_000_000;

/// 48 packets: eight at once, which ask for as many more, and so on. the receiver gives
/// credit for what it has been asked for, each time when what it gave before has had two
/// slots a packet: for the last one when 39 have
#[test]
fn a_receiver_paces_its_sender() {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let hosts = [0, 1].map(|number| {
        let transport = uet(half_rate(), number);
        (network.host(switch, LINK, (&ROOMY, &ROOMY), transport, ())).unwrap()
    });
    let flow = |id, packets: u64| Flow::new(hosts[0], id, packets * (4_096 - 64));
    network.start(Time::ZERO, hosts[1], flow(0, 48)).unwrap();
    let later = Time::ZERO + Duration::from_ms(1);
    network.start(later, hosts[1], flow(1, 8)).unwrap();
    let (_, _, trace) = run(network);
    let done = done(&trace);
    let rtt = 2 * PACED_ACROSS + 2 * ACK_ACROSS;
    let last = 2 * PACED_ACROSS + 2 * 39 * PACED + 2 * ACK_ACROSS;
    assert_eq!(done[0].1.fct.as_ps(), last + rtt);
    // the sender was given as much as it starts with while it was idle
    assert_eq!(done[1].1.fct.as_ps(), 7 * PACED + rtt);
}

/// credit alone, and with NSCC: only the first window is trimmed, and the rest arrives as
/// fast as 99% of the link carries it
#[test]
fn an_incast_is_paced_by_its_receiver() {
    let (packets, senders) = (2_000, 8);
    let window = 3 * ue_1_1::bdp(SPEED, BASE_RTT) / 2 / PACKET;
    let mut down = trimming(true);
    down[1].marking = None;
    for nscc in [None, nscc(true)] {
        let config = uet::Config {
            rccc: Some(ue_1_1::rccc(SPEED, BASE_RTT, PACKET as u32)),
            ..config()
        };
        let (_, _, trace) = star((config, nscc), senders, packets, &down, LINK);
        let done = done(&trace);
        assert_eq!(done.len(), senders as usize);
        let trimmed: u32 = done.iter().map(|(_, done)| done.trimmed).sum();
        assert!(
            u64::from(trimmed) < u64::from(senders) * window,
            "{trimmed}"
        );
        assert!(done.iter().all(|(_, done)| done.timeouts == 0));
        let sent = u64::from(senders) * packets + u64::from(trimmed);
        let last = done.iter().map(|(at, _)| *at).max().unwrap();
        assert!(last > u64::from(senders) * packets * SLOT);
        assert!(last < sent * SLOT * 101 / 99, "{last} {sent}");
    }
}

/// host 1 sends to host 0. host 2 does too, and to 3 more, so a quarter of its link is all it
/// can use at host 0. with EQDS it asks for no more, and host 1 gets 3 quarters from the start.
/// by RCCC host 2 is given a whole window ahead first
#[test]
fn a_sender_asks_for_what_it_can_use() {
    let (packets, bytes) = (400, csg_htsim_841d9e7::EQDS_MSS as u64);
    let fct = [true, false].map(|eqds| {
        let mut config = csg_htsim_841d9e7::eqds(SPEED, 1 << 20, 50 * 4_150);
        config.rccc.as_mut().unwrap().eqds = eqds;
        let mut network = Network::new(1);
        let switch = network.switch(Duration::ZERO);
        let hosts = [0, 1, 2, 3, 4, 5].map(|number| {
            let transport = uet((config, None), number);
            (network.host(switch, LINK, (&ROOMY, &ROOMY), transport, ())).unwrap()
        });
        for (id, (src, dst)) in [(1, 0), (2, 0), (2, 3), (2, 4), (2, 5)].iter().enumerate() {
            let flow = Flow::new(hosts[*dst], id as u32, packets * bytes);
            network.start(Time::ZERO, hosts[*src], flow).unwrap();
        }
        let (_, _, trace) = run(network);
        let done = done(&trace);
        assert_eq!(done.len(), 5);
        done.iter().find(|(_, done)| done.flow == 0).unwrap().1.fct
    });
    let alone = packets * BYTE * 4_170;
    let [eqds, rccc] = fct.map(|fct| fct.as_ps() * 100 / alone);
    assert!((133..139).contains(&eqds), "{eqds}% of the time alone");
    assert!((145..160).contains(&rccc), "{rccc}% of the time alone");
}

/// every third packet that the receiver sends is lost, credit and ACKs alike
#[test]
fn a_sender_asks_again_for_credit_that_is_lost() {
    let lossy = Link {
        loss: LossModel::Every(NonZeroU64::new(3).unwrap()),
        ..LINK
    };
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let setup = half_rate();
    let receiver = network.host(switch, [LINK, lossy], (&ROOMY, &ROOMY), uet(setup, 0), ());
    let sender = network.host(switch, LINK, (&ROOMY, &ROOMY), uet(setup, 1), ());
    let flow = Flow::new(receiver.unwrap(), 0, 1_000 * (4_096 - 64));
    network.start(Time::ZERO, sender.unwrap(), flow).unwrap();
    let (_, _, trace) = run(network);
    let [(at, done)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    // totals make up for the credit lost
    assert!(at < 2 * 1_000 * PACED * 11 / 10, "{at} {done:?}");
}

/// flows from hosts 1 and on to host 0, over one switch: from which host, when, and which. a port
/// serves classes in order, and 0 has ACKs, NACKs and what was trimmed
fn classes(
    setup: Setup,
    data: Queue,
    flows: &[(u32, Time, Flow)],
) -> (Both<Device<Uet>>, Vec<NodeId>, Trace) {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [ROOMY[0], data, data, data];
    let hosts = flows.iter().map(|(from, ..)| *from).max().unwrap();
    for host in 0..=hosts {
        let transport = uet(setup, host);
        (network.host(switch, LINK, (&queues, &[ROOMY[0]; 4]), transport, ())).unwrap();
    }
    for (from, at, flow) in flows {
        network.start(*at, HostId(*from), *flow).unwrap();
    }
    run(network)
}

fn flow(id: u32, class: Option<u8>, packets: u64) -> Flow {
    Flow {
        class,
        ..Flow::new(HostId(0), id, packets * MSS)
    }
}

/// 8 packets for a host that 400 others are on their way to. in a class before theirs they wait
/// for the one on the wire at their host, and in the same class they are behind them all
#[test]
fn a_flow_passes_those_of_a_later_class() {
    let setup = setup(true);
    let at = half_past(100);
    let fct = |bulk, class| {
        let flows = [
            (1, Time::ZERO, flow(0, bulk, 400)),
            (1, at, flow(1, class, 8)),
        ];
        let (run, hosts, trace) = classes(setup, ROOMY[0], &flows);
        let done = done(&trace);
        assert_eq!(done.len(), 2);
        assert!(done.iter().all(|(_, done)| done.retransmits == 0));
        // `Config::class` has a connection of its own
        let own: u64 = [(bulk, 400), (class, 8)]
            .iter()
            .filter(|(class, _)| class.is_none())
            .map(|(_, packets)| packets * PACKET)
            .sum();
        assert_eq!(host(&run, hosts[0]).transport().rcvd_bytes(HostId(1)), own);
        done.iter()
            .find(|(_, done)| done.flow == 1)
            .unwrap()
            .1
            .fct
            .as_ps()
    };
    let alone = 7 * SLOT + BASE_RTT.as_ps();
    for (bulk, class) in [(Some(2), None), (Some(3), Some(2)), (None, None)] {
        let fct = fct(bulk, class);
        match bulk == class {
            true => assert!(fct > alone + 290 * SLOT, "{fct}"),
            false => assert!((alone..=alone + SLOT).contains(&fct), "{fct} {alone}"),
        }
    }
}

/// a flow that names a class fares there as one in `Config::class` fares in that, through losses,
/// probes, trimming, and credit
#[test]
fn a_class_of_its_own_changes_nothing_else() {
    let early = uet::Config {
        early_loss: Some(EARLY),
        ..config()
    };
    let lossy = Link {
        loss: LossModel::Bernoulli(u32::MAX / 50),
        ..LINK
    };
    let [_, trims] = trimming(false);
    let again_first = uet::Config {
        class: 3,
        rtx_class: 3,
        ..config()
    };
    let cases = [
        (setup(true), trims, LINK),
        (setup(false), Queue::new(20 * PACKET), LINK),
        ((early, nscc(true)), ROOMY[0], lossy),
        (half_rate(), ROOMY[0], lossy),
        ((again_first, nscc(true)), trims, lossy),
    ];
    for (at, (setup, data, link)) in cases.into_iter().enumerate() {
        let ends = |class| {
            let mut network = Network::new(1);
            let switch = network.switch(Duration::ZERO);
            let queues = [ROOMY[0], data, data, data];
            for host in 0..=4 {
                let transport = uet(setup, host);
                (network.host(switch, link, (&queues, &[ROOMY[0]; 4]), transport, ())).unwrap();
            }
            for id in 1..=8 {
                let host = HostId((id - 1) % 4 + 1);
                (network.start(Time::ZERO, host, flow(id, class, 60 * u64::from(id)))).unwrap();
            }
            done(&run(network).2)
        };
        let own = ends(None);
        assert_eq!(own.len(), 8);
        assert_eq!(own, ends(Some(2)), "case {at}");
    }
}

/// what is sent again has a class of its own, and is there
#[test]
fn what_is_sent_again_goes_in_its_class() {
    let config = uet::Config {
        class: 2,
        rtx_class: 3,
        ..config()
    };
    let [_, data] = trimming(false);
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [ROOMY[0], data, data, data];
    for host in 0..=4 {
        let transport = uet((config, nscc(true)), host);
        (network.host(switch, LINK, (&queues, &[ROOMY[0]; 4]), transport, ())).unwrap();
    }
    for host in 1..=4 {
        for (id, class) in [(2 * host, None), (2 * host + 1, Some(1))] {
            (network.start(Time::ZERO, HostId(host), flow(id, class, 300))).unwrap();
        }
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut most = [0; 4];
    for slot in 1..=1_500 {
        run.run(half_past(slot), &mut Vec::new()).unwrap();
        for node in &nodes.hosts[1..] {
            let port = host(&run, *node).port(0);
            for (class, most) in (0..).zip(&mut most) {
                *most = port.class_queue_length(class).max(*most);
            }
        }
    }
    // the next packet of each, and nothing but control in class 0
    assert_eq!(most[1..], [PACKET; 3]);
}

/// a host leaves the order of its classes to its port, which has no more than the next packet of
/// each. so 2 classes that take turns, 3 packets for 1, get that of it
#[test]
fn a_port_has_the_next_packet_of_each_class() {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let turns = |packets| Queue {
        round_robin: Some(RoundRobin::Deficit(packets * PACKET as u32)),
        ..ROOMY[0]
    };
    let queues = [ROOMY[0], turns(3), turns(1)];
    let hosts = [0, 1].map(|host| {
        let transport = uet(setup(true), host);
        (network.host(switch, LINK, (&[ROOMY[0]; 3], &queues), transport, ())).unwrap()
    });
    for (id, class) in [(0, 1), (1, 2)] {
        let flow = flow(id, Some(class), 1_000);
        network.start(Time::ZERO, hosts[1], flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    for slot in 1..=400 {
        run.run(half_past(slot), &mut Vec::new()).unwrap();
        let queue = host(&run, nodes.hosts[1]).port(0).queue_length();
        assert!(queue <= 2 * PACKET, "{queue}");
    }
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let ends: Vec<_> = done(&trace).iter().map(|(at, _)| at / SLOT).collect();
    // 3 of 4 packets until the first is done
    assert!((1_333..1_350).contains(&ends[0]), "{ends:?}");
    assert!((2_000..2_020).contains(&ends[1]), "{ends:?}");
}

/// 8 hosts with a flow in each of 2 classes. both are trimmed and sent again, and all of the first
/// class is there before any of the second is done, whose packets wait for longer than an RTO.
/// what is sent again of the first has a class before both, or that of its flow
#[test]
fn an_incast_in_two_classes_ends_in_their_order() {
    let [_, data] = trimming(false);
    for rtx_class in [1, 2] {
        let config = uet::Config {
            class: 2,
            rtx_class,
            ..config()
        };
        let flows: Vec<_> = (1..=8)
            .flat_map(|host| {
                let first = (host, Time::ZERO, flow(2 * host, None, 200));
                [first, (host, Time::ZERO, flow(2 * host + 1, Some(3), 200))]
            })
            .collect();
        let (_, _, trace) = classes((config, nscc(true)), data, &flows);
        let done = done(&trace);
        assert_eq!(done.len(), 16);
        let (first, second) = done.split_at(8);
        assert!(first.iter().all(|(_, done)| done.flow % 2 == 0));
        for done in [first, second] {
            assert!(done.iter().map(|(_, done)| done.trimmed).sum::<u32>() > 0);
        }
        assert!(first.iter().all(|(_, done)| done.timeouts == 0));
    }
}

/// a receiver gives credit for each class by itself, half of its link for each. so 2 flows of one
/// host take the time of one
#[test]
fn a_receiver_has_credit_for_each_class() {
    let of = |id, class| Flow {
        class,
        ..Flow::new(HostId(0), id, 200 * (4_096 - 64))
    };
    let fct = |flows: &[_]| {
        let flows: Vec<_> = flows.iter().map(|flow| (1, Time::ZERO, *flow)).collect();
        let (_, _, trace) = classes(half_rate(), ROOMY[0], &flows);
        let done = done(&trace);
        assert_eq!(done.len(), flows.len());
        done.iter().map(|(at, _)| *at).max().unwrap()
    };
    let alone = fct(&[of(0, None)]);
    let both = fct(&[of(0, None), of(1, Some(2))]);
    assert!(alone > 390 * PACED, "{alone}");
    assert!(both < alone + 16 * PACED, "{both} {alone}");
}

/// flows of 2 classes over 2 planes, one of which is down for a while at the sender
#[test]
fn every_class_goes_on_after_an_outage() {
    let down = half_past(50);
    let up = down + Duration::from_ps(100 * SLOT);
    let (run, nodes, _, done) = {
        let speed = Speed::gbps(200);
        let bdp = ue_1_1::bdp(speed, BASE_RTT);
        let config = uet::Config {
            early_loss: Some(EARLY),
            ..uet_htsim_65ea315::uet(speed, bdp)
        };
        let setup = (config, Some(uet_htsim_65ea315::nscc(speed, BASE_RTT, true)));
        let mut network = Network::new(1);
        let queues = [ROOMY[0]; 3];
        let fabric = LeafSpine {
            leaves: 1,
            spines: 0,
            hosts_per_leaf: 2,
            planes: 2,
            switch_queues: &queues,
            host_queues: &queues,
            ..FABRIC
        };
        let hosts = |number| (uet(setup, number), ());
        let hosts = fabric.build(&mut network, hosts).unwrap().hosts;
        for (id, class) in [(0, None), (1, Some(2))] {
            let flow = Flow {
                class,
                ..Flow::new(hosts[1], id, 200 * MSS)
            };
            network.start(Time::ZERO, hosts[0], flow).unwrap();
        }
        network.link_down(down, (hosts[0], 1), up).unwrap();
        let (run, nodes, trace) = run(network);
        (run, nodes, hosts, done(&trace))
    };
    assert_eq!(done.len(), 2);
    let sent = [0, 1].map(|port| host(&run, nodes[0]).port(port).counters().packets);
    assert!(sent[0] > sent[1] + 80 && sent[1] > 100, "{sent:?}");
}

/// a window of 100 packets, and what it was told
#[derive(Clone, Default)]
struct Told {
    acks: u64,
    /// without telemetry
    bare: u64,
    nacks: u64,
    losses: u64,
    /// by the last ACK and NACK
    queue: [u32; 2],
}

/// of the only hop
fn queue_length(path: &PathMetadata) -> u32 {
    let mut hops = path.hops();
    let length = hops.next().unwrap().queue_length;
    assert!(hops.next().is_none());
    length
}

impl CongestionControl for Told {
    type Telemetry = PathMetadata;

    fn window(&self) -> Option<u64> {
        Some(100 * PACKET)
    }

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, feedback: &Feedback<PathMetadata>) {
        match feedback.telemetry {
            Some(path) => (self.acks, self.queue[0]) = (self.acks + 1, queue_length(path)),
            None => self.bare += 1,
        }
    }

    fn on_nack(&mut self, feedback: &Feedback<PathMetadata>, cause: NackCause) {
        assert_eq!(cause, NackCause::TrimmedLastHop { rccc: false });
        assert_eq!(feedback.bytes, PACKET);
        self.nacks += 1;
        self.queue[1] = queue_length(feedback.telemetry.unwrap());
    }

    fn on_loss(&mut self, _: Time, _: u64) {
        self.losses += 1;
    }
}

/// what `N` senders are told that have 200 packets each for one host, behind a switch that writes
/// into every packet, and how many packets each sent. `loss`: on the links from the senders. `data`: the queue of the port to that
/// host
fn told<const N: usize>(config: uet::Config, loss: LossModel, data: Queue) -> [(Told, u64); N] {
    let mut network = Network::with_program(1, Telemetry);
    let switch = network.switch(Duration::ZERO);
    let mut host = |number| {
        let spray = Spray::new(Spraying::Oblivious, 1, Random::new(1, number, 0));
        let transport = margay::model::Uet::new(config, Told::default(), spray);
        (network.host(switch, LINK, (&[ROOMY[0], data], &ROOMY), transport, ())).unwrap()
    };
    let receiver = host(0);
    let senders: [HostId; N] = std::array::from_fn(|sender| host(sender as u32 + 1));
    for (id, sender) in (0..).zip(senders) {
        let flow = Flow::new(receiver, id, 200 * MSS);
        network.start(Time::ZERO, sender, flow).unwrap();
        network.link_from((sender, 0)).unwrap().loss = loss;
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    run.run(Time::MAX, &mut ()).unwrap();
    std::array::from_fn(|sender| {
        let sender = run.node(nodes.hosts[sender + 1]).host().unwrap();
        let told = sender.transport().congestion(receiver).unwrap().clone();
        (told, sender.port(0).counters().packets)
    })
}

/// a study's own congestion control, with room for 20 packets at the last port. what is trimmed
/// leaves while the port is full, and when the last packet leaves nothing else waits
#[test]
fn a_congestion_control_reads_what_switches_write() {
    let trimming = Trimming {
        size: 64,
        class: 0,
        newest: true,
        last_hop: true,
    };
    let data = Queue {
        trimming: Some(trimming),
        ..Queue::new(20 * PACKET)
    };
    let told = told::<2>(config(), LossModel::None, data);
    for (told, _) in &told {
        let Told {
            acks, nacks, queue, ..
        } = told;
        assert!(*acks > 20 && *nacks > 20, "{acks} {nacks}");
        let full = 18 * PACKET as u32..=21 * PACKET as u32;
        assert!(full.contains(&queue[1]), "{}", queue[1]);
    }
    assert!(told.iter().any(|(told, _)| told.queue[0] == 0));
    assert!((told.iter()).all(|(told, _)| (told.bare, told.losses) == (0, 0)));
}

/// every 10th packet is lost, and when no later one tells of it a probe asks. no switch writes into
/// that
#[test]
fn the_ack_of_a_probe_has_no_telemetry() {
    let loss = LossModel::Every(NonZeroU64::new(10).unwrap());
    let config = uet::Config {
        early_loss: Some(EARLY),
        ..config()
    };
    let [(told, sent)] = told(config, loss, ROOMY[0]);
    assert_eq!((told.losses, told.nacks), (22, 0));
    let probes = sent - 200 - 22;
    assert!(probes > 0);
    assert_eq!(told.bare, probes);
}

/// of a fixed size
#[derive(Clone)]
struct Window(Option<u64>);

impl CongestionControl for Window {
    type Telemetry = ();

    fn window(&self) -> Option<u64> {
        self.0
    }

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, _: &Feedback<()>) {}

    fn on_nack(&mut self, _: &Feedback<()>, _: NackCause) {}

    fn on_loss(&mut self, _: Time, _: u64) {}
}

/// one that never fills is as good as none, up to the largest number that there is, also where the
/// receiver gives credit. with one below a packet nothing leaves
#[test]
fn a_window_is_any_number_of_bytes() {
    for config in [config(), half_rate().0] {
        let packet = u64::from(config.mss + config.header_size);
        let fct = |window| {
            let mut network = Network::new(1);
            let switch = network.switch(Duration::ZERO);
            let hosts = [0, 1].map(|number| {
                let spray = Spray::new(Spraying::Oblivious, 1, Random::new(1, number, 0));
                let transport = margay::model::Uet::new(config, Window(window), spray);
                let host = network.host(switch, LINK, (&ROOMY, &ROOMY), transport, ());
                host.unwrap()
            });
            let flow = Flow::new(hosts[0], 0, 100 * u64::from(config.mss));
            network.start(Time::ZERO, hosts[1], flow).unwrap();
            let (inputs, _) = network.build().unwrap();
            let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
            let end = Time::ZERO + Duration::from_ms(1);
            run.run(end, &mut trace).unwrap();
            trace.into_iter().find_map(|(.., record)| match record {
                Record::Transport(Completion { fct, .. }) => Some(fct),
                _ => None,
            })
        };
        let without = fct(None);
        assert!(without.is_some());
        for window in [1 << 40, (1 << 63) - 1, 1 << 63, u64::MAX] {
            assert_eq!(fct(Some(window)), without, "{window}");
        }
        assert_eq!([0, packet - 1].map(|window| fct(Some(window))), [None; 2]);
    }
}
