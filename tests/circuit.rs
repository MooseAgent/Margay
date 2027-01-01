//! optical circuit switches and links that go down, against arithmetic done by hand

mod common;

use common::Both;
use margay::kernel::{Duration, InputError, NodeId, Time};
use margay::model::program::scheduled::ScheduledRouting;
use margay::model::{
    Device, Flow, HostId, Input, Link, Loss, LossModel, LossReason, Network, NetworkError, OcsId,
    OpenLoop, Queue, Record, RotorSchedule, Speed, SwitchId, WhileDown, open_loop,
};
use std::num::NonZeroU64;
use std::sync::Arc;

/// 800 Gb/s
const BYTE: Duration = Duration::from_ps(10);
const CABLE: Duration = Duration::from_ns(10);
const LATENCY: Duration = Duration::from_ns(250);
const LINK: Link = Link {
    preamble: 8,
    ifg: 12,
    ..Link::new(Speed::per_byte(BYTE), CABLE)
};
/// a packet of 1,000 bytes: 936 of payload
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 1,
    spray: false,
};
/// a packet on a link, preamble included, and from one packet's first bit to the next's
const WIRE: Duration = Duration::from_ps(10 * 1_008);
const SLOT: Duration = Duration::from_ps(10 * 1_020);
/// when the first bit of a host's first packet is at the circuit switch: the packet on the
/// host's link, its cable, its switch, and the fiber
const FIRST: Duration = Duration::from_ps(10_080 + 10_000 + 250_000 + 10_000);
/// from a packet's first bit at the circuit switch to its last at the far host: the packet
/// on the fiber, the fiber on, the far switch, the packet on the host's link, its cable
const ONWARD: Duration = Duration::from_ps(10_080 + 10_000 + 250_000 + 10_080 + 10_000);
const QUEUES: [Queue; 2] = [Queue::new(1 << 20), Queue::new(1 << 30)];

type Trace = Vec<(Time, NodeId, Record<open_loop::Completion>)>;

/// switches with one host each at port 0, and fibers from each to one circuit switch
struct Fabric {
    network: Network<OpenLoop>,
    hosts: Vec<HostId>,
    ocs: OcsId,
}

fn fabric(switches: u32, moves: Duration, lock: Duration) -> Fabric {
    let mut network = Network::new(1);
    let ocs = network.ocs(moves);
    let hosts = (0..switches).map(|_| {
        let switch = network.switch(LATENCY);
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(switch, LINK, (&QUEUES, &QUEUES), transport, ());
        network.fiber(switch, ocs, LINK, &QUEUES, lock).unwrap();
        host.unwrap()
    });
    Fabric {
        hosts: hosts.collect(),
        network,
        ocs,
    }
}

impl Fabric {
    /// `packets` full packets from host `from` to host `to`, from time zero
    fn send(&mut self, from: usize, to: usize, packets: u64) {
        let message = Flow::new(self.hosts[to], 0, packets * PAYLOAD);
        self.network
            .start(Time::ZERO, self.hosts[from], message)
            .unwrap();
    }

    /// the circuit between ports 0 and 1 ends at `at` and is made again at once
    fn remake(&mut self, at: Time) {
        self.network.reconfigure(at, self.ocs, 0, None).unwrap();
        self.network.reconfigure(at, self.ocs, 0, Some(1)).unwrap();
    }

    fn run(self) -> Ran {
        self.run_until(Time::MAX).1
    }

    /// the packets switch 1 had sent its host by `pause`, and the run to its end
    fn run_until(self, pause: Time) -> (u64, Ran) {
        let (inputs, nodes) = self.network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Trace::new();
        run.run(pause, &mut trace).unwrap();
        let by_then = run.node(nodes.switches[1]).port(0).counters().packets;
        run.run(Time::MAX, &mut trace).unwrap();
        let (switches, hosts, ocs) = (nodes.switches, nodes.hosts, nodes.ocs);
        let ran = Ran {
            run,
            switches,
            hosts,
            ocs,
            trace,
        };
        (by_then, ran)
    }
}

struct Ran {
    run: Both<Device<OpenLoop>>,
    switches: Vec<NodeId>,
    hosts: Vec<NodeId>,
    ocs: Vec<NodeId>,
    trace: Trace,
}

impl Ran {
    /// flows that have arrived: when, from where, their ids and FCTs
    fn received(&self) -> Vec<(Time, HostId, u32, Duration)> {
        let received =
            |(time, _, record): &(Time, NodeId, Record<open_loop::Completion>)| match record {
                Record::Transport(done) => Some((*time, done.src, done.flow, done.fct)),
                _ => None,
            };
        self.trace.iter().filter_map(received).collect()
    }

    /// what host 1 has of the flow from host 0, if that is not complete
    fn arrived(&self) -> Option<open_loop::Received> {
        let host = self.run.node(self.hosts[1]).host().unwrap();
        host.transport().received(HostId(0), 0)
    }

    /// of the circuit switch: packets sent on, those that met no circuit, and those corrupted
    fn counters(&self) -> (u64, u64, u64) {
        let counters = self.run.node(self.ocs[0]).ocs().unwrap().counters();
        (counters.packets, counters.no_circuit, counters.corrupted)
    }

    /// packets hosts sent, packets switches sent hosts, and packets dropped or lost
    fn packets(&self) -> (u64, u64, u64) {
        let hosts = self.hosts.iter().map(|host| self.run.node(*host));
        let sent = hosts.map(|host| host.host().unwrap().port(0).counters().packets);
        let switches = || self.switches.iter().map(|switch| self.run.node(*switch));
        let ports = || switches().flat_map(Device::ports);
        let delivered = switches().map(|switch| switch.port(0).counters());
        let gone = ports().map(|port| port.counters().dropped + port.counters().corrupted);
        (
            sent.sum(),
            delivered.map(|counters| counters.packets).sum(),
            gone.sum::<u64>() + self.counters().1 + self.counters().2,
        )
    }

    /// every packet a host sent reached a host, or was dropped or lost
    fn conserves(&self) {
        let (sent, delivered, gone) = self.packets();
        assert_eq!(sent, delivered + gone);
    }
}

/// a flow from host 0 that arrived whole: when, from where, its id and its FCT
fn whole(took: Duration) -> Vec<(Time, HostId, u32, Duration)> {
    vec![(Time::ZERO + took, HostId(0), 0, took)]
}

/// `packets` of a flow, the latest of them after `took`
fn arrived(packets: u64, took: Duration) -> Option<open_loop::Received> {
    let mut arrived = open_loop::Received::default();
    (arrived.bytes, arrived.packets) = (packets * PAYLOAD, packets);
    arrived.latest = Time::ZERO + took;
    Some(arrived)
}

/// two switches connected by a circuit that is made again every `period` packet times from the
/// moment the first packet is at the circuit switch, ten times
fn alternating(period: u64, dark: Duration) -> Fabric {
    let mut fabric = fabric(2, dark, Duration::ZERO);
    fabric.network.connect(fabric.ocs, 0, 1).unwrap();
    for change in 0..10 {
        fabric.remake(Time::ZERO + FIRST + SLOT * (change * period));
    }
    fabric
}

/// dark for 100 packet times and lit for 900, in turn, with packets that begin as the circuit
/// is lit: packets 0 to 99 of every 1,000 are lost and the other 900 pass, which is
/// T / (T + d). the last of 10,000 arrives as if nothing had been lost, and the flow never
/// completes
#[test]
fn a_circuit_passes_the_share_of_frames_it_is_lit_for() {
    let mut fabric = alternating(1_000, SLOT * 100);
    fabric.send(0, 1, 10_000);
    let ran = fabric.run();
    let took = SLOT * 9_999 + FIRST + ONWARD;
    assert_eq!(
        (ran.arrived(), ran.received()),
        (arrived(9_000, took), vec![])
    );
    let (packets, no_circuit) = (9_000, 1_000);
    assert_eq!(ran.counters(), (packets, no_circuit, 0));
    let lost = |(.., record): &&(Time, NodeId, Record<open_loop::Completion>)| {
        matches!(
            record,
            Record::Loss(Loss {
                reason: LossReason::NoCircuit,
                bytes: 1_000,
                ..
            })
        )
    };
    assert_eq!(ran.trace.iter().filter(lost).count(), 1_000);
    ran.conserves();
}

/// a lit time passes only the packets that fit in it whole. lit for one and a half packet
/// times of every two, it passes one packet of two, not three of four
#[test]
fn a_lit_time_passes_whole_frames_only() {
    let mut fabric = alternating(2, Duration::from_ps(SLOT.as_ps() / 2));
    fabric.send(0, 1, 20);
    let ran = fabric.run();
    let (packets, no_circuit) = (10, 10);
    assert_eq!(ran.counters(), (packets, no_circuit, 0));
    ran.conserves();
}

/// the same circuit, with the port into it told of each change: down from the last moment
/// a packet can still cross whole until a packet sent would find the circuit lit
fn told(packets: WhileDown) -> Fabric {
    let mut fabric = alternating(1_000, SLOT * 100);
    for change in 0..10 {
        let made = FIRST + SLOT * (change * 1_000);
        let last = Time::ZERO + (made - CABLE - WIRE);
        let lit = Time::ZERO + (made + SLOT * 100 - CABLE);
        let port = (SwitchId(0), 1);
        fabric.network.tx_down(last, port, lit, packets).unwrap();
    }
    fabric
}

/// a port that holds its queue while the circuit is dark loses nothing. 900 packets go in
/// each lit time, so 9,000 take as long as the 10,000 of which 1,000 were lost
#[test]
fn a_port_that_holds_while_dark_loses_nothing() {
    let mut fabric = told(WhileDown::Hold);
    fabric.send(0, 1, 9_000);
    let ran = fabric.run();
    let took = SLOT * 9_999 + FIRST + ONWARD;
    assert_eq!((ran.arrived(), ran.received()), (None, whole(took)));
    assert_eq!(ran.counters().1, 0);
    ran.conserves();
}

/// a port that drops while the circuit is dark drops the 100 packets of every 1,000 that
/// the circuit would have lost, and the circuit loses none
#[test]
fn a_port_that_drops_while_dark_drops_what_would_be_lost() {
    let mut fabric = told(WhileDown::Drop);
    fabric.send(0, 1, 10_000);
    let ran = fabric.run();
    let took = SLOT * 9_999 + FIRST + ONWARD;
    assert_eq!(
        (ran.arrived(), ran.received()),
        (arrived(9_000, took), vec![])
    );
    let (packets, no_circuit) = (9_000, 0);
    assert_eq!(ran.counters(), (packets, no_circuit, 0));
    let dropped = ran.run.node(ran.switches[0]).port(1).counters();
    assert_eq!(dropped.dropped, 1_000);
    ran.conserves();
}

/// the same, with a port that sees its light go. it learns of a change after its cable and
/// the latency of its switch, 260 ns or 25.5 packet times. what it has begun to send until
/// then is lost, and what was on its way: 27 packets at each change. it goes on 10 ns after
/// light is back. from there to where the next change stops it are 900 packet times and
/// 250 ns, in which 925 packets begin, and the rest begin after the last change
#[test]
fn a_port_that_sees_its_light_loses_what_is_under_way() {
    let mut fabric = alternating(1_000, SLOT * 100);
    (fabric.network)
        .detect_loss_of_signal(fabric.ocs, WhileDown::Hold)
        .unwrap();
    fabric.send(0, 1, 10_000);
    let ran = fabric.run();
    assert_eq!(ran.counters().1, 270);
    let rest = 10_000 - 27 - 9 * 925;
    let last = SLOT * (9_000 + 100 + rest - 1) + CABLE * 2;
    let took = FIRST + last + ONWARD;
    assert_eq!(ran.arrived(), arrived(10_000 - 270, took));
    ran.conserves();
}

/// the fiber of switch 1 is cut for 100 packet times. switch 0 sees no light from it and
/// loses the same 27 packets as when a circuit changes. it holds the others, and goes on 10 ns
/// after the fiber is whole
#[test]
fn a_cut_fiber_is_seen_at_the_far_end_of_its_circuit() {
    let mut fabric = fabric(2, Duration::ZERO, Duration::ZERO);
    let (network, ocs) = (&mut fabric.network, fabric.ocs);
    network.connect(ocs, 0, 1).unwrap();
    network.detect_loss_of_signal(ocs, WhileDown::Hold).unwrap();
    let [cut, whole] = [500, 600].map(|packets| Time::ZERO + FIRST + SLOT * packets);
    network.link_down(cut, (SwitchId(1), 1), whole).unwrap();
    fabric.send(0, 1, 1_000);
    let ran = fabric.run();
    assert_eq!(ran.counters().1, 27);
    let took = FIRST + SLOT * (600 + 473 - 1) + CABLE * 2 + ONWARD;
    assert_eq!(ran.arrived(), arrived(973, took));
    ran.conserves();
}

/// its own fiber is cut: switch 0 drops what waits and what comes until it is whole again, and
/// the packet that is on the fiber then is lost
#[test]
fn a_port_drops_while_its_own_fiber_is_cut() {
    let mut fabric = fabric(2, Duration::ZERO, Duration::ZERO);
    let network = &mut fabric.network;
    network.connect(fabric.ocs, 0, 1).unwrap();
    let [cut, whole] = [500, 600].map(|packets| Time::ZERO + FIRST + SLOT * packets);
    network.link_down(cut, (SwitchId(0), 1), whole).unwrap();
    fabric.send(0, 1, 1_000);
    let ran = fabric.run();
    let dropped = ran.run.node(ran.switches[0]).port(1).counters().dropped;
    assert_eq!((ran.counters().1, dropped), (1, 100));
    let took = FIRST + SLOT * 999 + ONWARD;
    assert_eq!(ran.arrived(), arrived(899, took));
    ran.conserves();
}

/// 1,000 packets from host 0 to host 2. by the circuit of the start they go through switch
/// 1 and a link half as fast, which takes two packet times a packet. a circuit straight to
/// switch 2 takes one, so a gap of 999 packet times, and the fixed delays the way through
/// switch 1 has more, makes both end together
#[test]
fn a_change_pays_when_its_gap_is_the_time_it_saves() {
    let through = |gap: Option<Duration>| {
        let mut fabric = fabric(3, gap.unwrap_or(Duration::ZERO), Duration::ZERO);
        let slow = Link {
            speed: Speed::per_byte(BYTE * 2),
            ..LINK
        };
        let (relay, far) = (SwitchId(1), SwitchId(2));
        fabric.network.link(relay, far, slow, &QUEUES).unwrap();
        fabric.network.connect(fabric.ocs, 0, 1).unwrap();
        if let Some(gap) = gap {
            let ocs = fabric.ocs;
            fabric
                .network
                .reconfigure(Time::ZERO, ocs, 0, Some(2))
                .unwrap();
            // a packet sent then begins to cross as light returns
            let lit = Time::ZERO + (gap - CABLE);
            let port = (SwitchId(0), 1);
            fabric
                .network
                .tx_down(Time::ZERO, port, lit, WhileDown::Hold)
                .unwrap();
        }
        fabric.send(0, 2, 1_000);
        let ran = fabric.run();
        ran.conserves();
        assert_eq!(ran.counters().1, 0);
        let [(.., fct)] = ran.received()[..] else {
            panic!("one flow, done once");
        };
        fct
    };
    // on from the relay: the packet on the slow link, its cable, and switch 2
    let relay = WIRE * 2 + CABLE + LATENCY;
    let fixed = FIRST + SLOT * 2 * 999 + WIRE + CABLE + LATENCY + relay + WIRE + CABLE;
    assert_eq!(through(None), fixed);
    let gap = SLOT * 999 + FIRST + relay;
    assert_eq!(through(Some(gap)), fixed);
    assert_eq!(through(Some(gap + SLOT)), fixed + SLOT);
}

/// circuits that never change are cables: the trace is that of two switches on one cable
/// as long as both fibers, record for record
#[test]
fn circuits_that_stay_are_cables() {
    let traffic = |mut network: Network<OpenLoop>, hosts: [HostId; 2]| {
        for (from, to, bytes, at) in [(0, 1, 500, 0), (1, 0, 300, 3_333)] {
            let message = Flow::new(hosts[to], 7, bytes * PAYLOAD);
            let at = Time::from_ps(at);
            network.start(at, hosts[from], message).unwrap();
        }
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Trace::new();
        run.run(Time::MAX, &mut trace).unwrap();
        let records = trace.into_iter().map(|(time, _, record)| (time, record));
        records.collect::<Vec<_>>()
    };
    let mut circuits = fabric(2, Duration::from_s(1), Duration::from_s(1));
    circuits.network.connect(circuits.ocs, 0, 1).unwrap();
    let hosts = [circuits.hosts[0], circuits.hosts[1]];
    let through_circuits = traffic(circuits.network, hosts);

    let mut cabled = Network::new(1);
    let hosts = [0, 1].map(|_| {
        let switch = cabled.switch(LATENCY);
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = cabled.host(switch, LINK, (&QUEUES, &QUEUES), transport, ());
        host.unwrap()
    });
    let both = Link {
        delay: CABLE + CABLE,
        ..LINK
    };
    cabled
        .link(SwitchId(0), SwitchId(1), both, &QUEUES)
        .unwrap();
    let through_cable = traffic(cabled, hosts);
    assert_eq!(through_circuits.len(), 2);
    assert_eq!(through_circuits, through_cable);
}

/// a circuit is made again as packet 500 of 1,000 begins to cross, and stays dark for ten
/// seconds. no packet crosses after that. the 500 before it crossed whole, and the last of
/// them delay the far host after the change began
#[test]
fn nothing_crosses_a_circuit_that_stays_dark() {
    let mut fabric = fabric(2, Duration::from_s(10), Duration::ZERO);
    fabric.network.connect(fabric.ocs, 0, 1).unwrap();
    let change = Time::ZERO + FIRST + SLOT * 500;
    fabric.remake(change);
    fabric.send(0, 1, 1_000);
    let (by_then, ran) = fabric.run_until(change);
    let (packets, no_circuit) = (500, 500);
    assert_eq!(ran.counters(), (packets, no_circuit, 0));
    assert_eq!(ran.received(), []);
    let (_, delivered, _) = ran.packets();
    assert!(by_then < 500 && delivered == 500, "{by_then} {delivered}");
    ran.conserves();
}

/// the fibers of a circuit lose one packet in 3 and one in 4. of 12 that cross them, 4 are lost
/// on the first and 2 of the other 8 on the second, or 3 and then 3 of 9 the other way
#[test]
fn a_packet_can_be_lost_on_both_fibers_of_its_circuit() {
    for (from, to, sent) in [(0, 1, 4), (1, 0, 3)] {
        let mut network = Network::new(1);
        let ocs = network.ocs(Duration::ZERO);
        let hosts = [3, 4].map(|nth| {
            let switch = network.switch(LATENCY);
            let link = Link {
                loss: LossModel::Every(NonZeroU64::new(nth).unwrap()),
                ..LINK
            };
            (network.fiber(switch, ocs, link, &QUEUES, Duration::ZERO)).unwrap();
            let transport = OpenLoop::new(OPEN_LOOP);
            (network.host(switch, LINK, (&QUEUES, &QUEUES), transport, ())).unwrap()
        });
        network.connect(ocs, 0, 1).unwrap();
        let mut fabric = Fabric {
            network,
            hosts: hosts.to_vec(),
            ocs,
        };
        fabric.send(from, to, 12);
        let ran = fabric.run();
        let lost = |(.., record): &&(Time, NodeId, Record<open_loop::Completion>)| {
            matches!(
                record,
                Record::Loss(Loss {
                    reason: LossReason::Corrupted,
                    bytes: 1_000,
                    ..
                })
            )
        };
        assert_eq!(ran.trace.iter().filter(lost).count(), 6);
        assert_eq!(ran.counters(), (12 - sent, 0, 6 - sent));
        let host = ran.run.node(ran.hosts[to]).host().unwrap();
        let received = host.transport().received(HostId(from as u32), 0);
        assert_eq!(received.unwrap().packets, 6);
    }
}

/// a receiver does not lock onto light of another speed. a network whose routes would lead over
/// such a circuit is not built
#[test]
fn a_circuit_joins_fibers_of_one_speed() {
    type Asks = fn(&mut Network<OpenLoop>, OcsId);
    let rotation = |matching: [Option<u32>; 3]| RotorSchedule {
        first: Time::ZERO + SLOT,
        slot: SLOT,
        matchings: vec![vec![Some(1), Some(0), None], matching.to_vec()],
    };
    let build = |ask: &dyn Fn(&mut Network<OpenLoop>, OcsId)| {
        let mut network = Network::new(1);
        let ocs = network.ocs(Duration::ZERO);
        for gbps in [800, 800, 400] {
            let switch = network.switch(LATENCY);
            let link = Link::new(Speed::gbps(gbps), CABLE);
            (network.fiber(switch, ocs, link, &QUEUES, Duration::ZERO)).unwrap();
        }
        ask(&mut network, ocs);
        network.build().map(|_| ()).err()
    };
    for peer in [None, Some(1)] {
        let same = |network: &mut Network<OpenLoop>, ocs| {
            network.connect(ocs, 0, 1).unwrap();
            network
                .reconfigure(Time::ZERO + SLOT, ocs, 2, peer)
                .unwrap();
        };
        assert_eq!(build(&same), None);
    }
    assert_eq!(
        build(&|network, ocs| network.rotate(ocs, rotation([None; 3])).unwrap()),
        None
    );
    let connect: Asks = |network, ocs| network.connect(ocs, 0, 2).unwrap();
    let rotate = |network: &mut Network<OpenLoop>, ocs| {
        network
            .rotate(ocs, rotation([Some(2), None, Some(0)]))
            .unwrap();
    };
    let error = Some(NetworkError::Circuit(OcsId(0), 0, 2));
    assert_eq!(build(&connect), error);
    assert_eq!(build(&rotate), error);
}

/// a command means the same whether it is given before the run or in it. one that joins 2 speeds
/// makes a circuit that never comes up, and one that joins a port to itself is refused
#[test]
fn a_command_means_the_same_before_the_run_and_in_it() {
    let at = |us| Time::ZERO + Duration::from_us(us);
    for gbps in [800, 400] {
        let run = |is_early: bool| {
            let mut network = Network::new(1);
            let ocs = network.ocs(Duration::ZERO);
            let hosts = [800, 800, gbps].map(|gbps| {
                let host = network.unattached_host(OpenLoop::new(OPEN_LOOP), ());
                let link = Link::new(Speed::gbps(gbps), CABLE);
                (network.fiber(host, ocs, link, &QUEUES, Duration::ZERO)).unwrap();
                host
            });
            network.connect(ocs, 0, 1).unwrap();
            for (us, to) in [(1, 1), (20, 2)] {
                let flow = Flow::new(hosts[to], to as u32, PAYLOAD);
                network.start(at(us), hosts[0], flow).unwrap();
            }
            let itself = network.reconfigure(at(11), ocs, 0, Some(0));
            assert_eq!(itself, Err(NetworkError::NoSuchPort(0)));
            if is_early {
                network.reconfigure(at(11), ocs, 0, Some(2)).unwrap();
            }
            let (inputs, nodes) = network.build().unwrap();
            let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
            run.run(at(10), &mut trace).unwrap();
            if !is_early {
                let node = nodes.ocs[0];
                let mut command = |peer| {
                    let input = Input::Reconfigure { port: 0, peer };
                    run.event(at(11), node, input)
                };
                assert_eq!(command(Some(0)), Err(InputError::Refused(node)));
                assert_eq!(command(Some(2)), Ok(()));
            }
            run.run(Time::MAX, &mut trace).unwrap();
            let ocs = run.node(nodes.ocs[0]).ocs().unwrap();
            assert_eq!(ocs.peer(0), Some(2));
            (ocs.counters().no_circuit, trace, run.checksum())
        };
        let (early, late) = (run(true), run(false));
        assert_eq!(early.0, u64::from(gbps != 800));
        assert!(early == late, "{gbps} Gb/s");
    }
}

/// a rotor switch has data ports 0 and 1, and gets commands at port 2
#[test]
fn a_rotation_leaves_out_the_management_port() {
    let mut network = Network::<OpenLoop>::new(1);
    let ocs = network.ocs(Duration::ZERO);
    let switches = [(); 3].map(|()| network.switch(LATENCY));
    for switch in &switches[..2] {
        (network.fiber(*switch, ocs, LINK, &QUEUES, Duration::ZERO)).unwrap();
    }
    network.management_link(switches[2], ocs, LINK).unwrap();
    let mut rotate = |matching: [Option<u32>; 3]| {
        let rotation = RotorSchedule {
            first: Time::ZERO + SLOT,
            slot: SLOT,
            matchings: vec![vec![Some(1), Some(0), None], matching.to_vec()],
        };
        network.rotate(ocs, rotation)
    };
    assert_eq!(rotate([None; 3]), Ok(()));
    for matching in [[Some(2), None, Some(0)], [None, Some(2), Some(1)]] {
        let refused = rotate(matching);
        assert!(matches!(refused, Err(NetworkError::RotorSchedule(_))));
    }
}

/// a link told to stay down for a second and then, after a millisecond, to come up sends
/// at once, and the timer of the first word does nothing when it comes
#[test]
fn a_link_that_comes_up_early_sends_at_once() {
    let mut fabric = fabric(2, Duration::ZERO, Duration::ZERO);
    fabric.network.connect(fabric.ocs, 0, 1).unwrap();
    let (port, up) = ((SwitchId(0), 1), Time::ZERO + Duration::from_ms(1));
    let late = Time::ZERO + Duration::from_s(1);
    let hold = WhileDown::Hold;
    fabric
        .network
        .tx_down(Time::ZERO, port, late, hold)
        .unwrap();
    fabric.network.tx_down(up, port, up, hold).unwrap();
    fabric.send(0, 1, 10);
    let ran = fabric.run();
    // the first packet is on the fiber at 1 ms, and nine follow it
    let took = Duration::from_ms(1) + CABLE + SLOT * 9 + ONWARD;
    assert_eq!(ran.received(), whole(took));
    // nothing happens at the end that was said first
    assert_eq!(ran.run.now(), Time::ZERO + took);
    ran.conserves();
}

/// so does a host, and its transport is told that the port is free
#[test]
fn a_host_whose_link_comes_up_early_sends_from_then() {
    let mut fabric = fabric(2, Duration::ZERO, Duration::ZERO);
    fabric.network.connect(fabric.ocs, 0, 1).unwrap();
    let (host, up) = ((fabric.hosts[0], 0), Time::ZERO + Duration::from_ms(1));
    let late = Time::ZERO + Duration::from_s(1);
    let hold = WhileDown::Hold;
    fabric
        .network
        .tx_down(Time::ZERO, host, late, hold)
        .unwrap();
    fabric.network.tx_down(up, host, up, hold).unwrap();
    fabric.send(0, 1, 10);
    let ran = fabric.run();
    let took = Duration::from_ms(1) + SLOT * 9 + FIRST + ONWARD;
    assert_eq!(ran.received(), whole(took));
    assert_eq!(ran.run.now(), Time::ZERO + took);
    ran.conserves();
}

/// a change that comes as a packet's last bit does lets the packet through on the circuit
/// it crossed on, whether the change is said once or once from each of its two ports
#[test]
fn a_change_said_from_both_ports_is_one_change() {
    for both in [false, true] {
        let mut fabric = fabric(3, Duration::ZERO, Duration::ZERO);
        fabric.network.connect(fabric.ocs, 0, 1).unwrap();
        let (ocs, at) = (fabric.ocs, Time::ZERO + FIRST + WIRE);
        fabric.network.reconfigure(at, ocs, 0, Some(2)).unwrap();
        if both {
            fabric.network.reconfigure(at, ocs, 2, Some(0)).unwrap();
        }
        fabric.send(0, 1, 1);
        let ran = fabric.run();
        assert_eq!(ran.received(), whole(FIRST + ONWARD), "both: {both}");
        let (packets, no_circuit) = (1, 0);
        assert_eq!(ran.counters(), (packets, no_circuit, 0), "both: {both}");
        ran.conserves();
    }
}

/// four racks on one packet switch and on one rotor, which goes through the three matchings
/// of four ports: 100 us each, the first 10 us dark. a packet that enters the network
/// between rack 0 and rack 1 crosses the rotor if their circuit is lit and has 20 us left,
/// and takes the packet switch if not. on both ways it knows its time to the picosecond
fn routes_follow(first: u64) {
    let us = Duration::from_us;
    let mut network = Network::with_program(1, ScheduledRouting::default());
    let ocs = network.ocs(us(10));
    let core = network.switch(LATENCY);
    let hosts = [0; 4].map(|_| {
        let rack = network.switch(LATENCY);
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(rack, LINK, (&QUEUES, &QUEUES), transport, ());
        network.fiber(rack, ocs, LINK, &QUEUES, us(0)).unwrap();
        network.link(rack, core, LINK, &QUEUES).unwrap();
        host.unwrap()
    });
    let matchings = [[1, 0, 3, 2], [2, 3, 0, 1], [3, 2, 1, 0]];
    let rotation = RotorSchedule {
        first: Time::ZERO + us(first),
        slot: us(100),
        matchings: matchings.map(|peers| peers.map(Some).to_vec()).to_vec(),
    };
    network.rotate(ocs, rotation).unwrap();
    let schedule = network.routing_schedule(us(20)).unwrap();
    // each matching has a part, and so has the time between two
    assert_eq!(schedule.slices(), 6);
    network.program(ScheduledRouting(Arc::new(schedule)));
    // when the packet is at its first switch
    let entered = WIRE + CABLE + LATENCY;
    for id in 0..700 {
        let flow = Flow::new(hosts[1], id, PAYLOAD);
        let at = Time::ZERO + us(id.into());
        network.start(at, hosts[0], flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::ZERO + us(1_000), &mut trace).unwrap();
    assert_eq!(trace.len(), 700);
    let rest = WIRE + CABLE + LATENCY + WIRE + CABLE;
    let (over_rotor, over_core) = (rest + CABLE, rest + WIRE + CABLE + LATENCY);
    let mut crossed = 0;
    for (_, _, record) in trace {
        let Record::Transport(open_loop::Completion { flow, fct, .. }) = record else {
            panic!("{record:?}");
        };
        // the first circuits are there from the start. later they are made 100 us before they
        // end, and dark for 10
        let entered = us(flow.into()) + entered;
        let held = (entered + us(100 - first)).as_ps() % us(300).as_ps();
        let made = held >= us(10).as_ps() || entered < us(first);
        let lit = made && held < us(80).as_ps();
        crossed += u32::from(lit);
        assert_eq!(
            fct,
            entered - us(flow.into()) + if lit { over_rotor } else { over_core },
            "{flow}"
        );
    }
    let opening = first - 20;
    assert_eq!(crossed as u64, opening + 70 + 70);
}

#[test]
fn routes_follow_a_rotor_and_fall_back_on_a_packet_switch() {
    // 100: the first slot is as long as the others, and never dark
    for first in [70, 95, 100] {
        routes_follow(first);
    }
}

/// rotations of 100 us and 1 ps more start over together after 100 million slots of each
#[test]
fn rotors_that_hardly_ever_start_over_together_have_no_routes() {
    let mut network = Network::<OpenLoop>::new(1);
    let racks = [(); 2].map(|()| network.switch(LATENCY));
    for more in 0..2 {
        let ocs = network.ocs(Duration::from_us(10));
        for rack in racks {
            network
                .fiber(rack, ocs, LINK, &QUEUES, Duration::ZERO)
                .unwrap();
        }
        let slot = Duration::from_ps(100_000_000 + more);
        let rotation = RotorSchedule {
            first: Time::ZERO + slot,
            slot,
            matchings: vec![vec![Some(1), Some(0)], vec![None, None]],
        };
        network.rotate(ocs, rotation).unwrap();
    }
    let slots = 2 * (100_000_000 + 100_000_001);
    let refused = network.routing_schedule(Duration::from_us(5)).err();
    assert_eq!(refused, Some(NetworkError::Cycle { slots }));
}
