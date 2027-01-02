//! failures of links and switches, against a list of what each packet meets

mod common;

use common::Both;
use margay::kernel::{Duration, InputError, NodeId, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::ue_1_1;
use margay::model::{
    Alpha, Application, Buffer, Classes, CreditLimit, Device, Flow, Host, HostId, Input, LeafSpine,
    LeafSpineIds, Link, LinkState, LossModel, LossReason, Match, Multipath, Network, NetworkError,
    NodeInputs, NodeMap, OpenLoop, PacketLoss, PortId, Queue, Random, Record, Speed, SwitchId,
    WhileDown, open_loop,
};
use std::collections::BTreeMap;
use std::convert::Infallible;
use std::num::NonZeroU64;

/// 800 Gb/s
const LINK: Link = ethernet(800, CABLE);
const CABLE: Duration = Duration::from_ns(10);
const LATENCY: Duration = Duration::from_ns(250);
/// a packet of 1,000 bytes, 936 of them payload, and from one to the next
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 1,
    spray: false,
};
const WIRE: Duration = Duration::from_ps(10 * 1_008);
const SLOT: Duration = Duration::from_ps(10 * 1_020);
const QUEUES: [Queue; 2] = [Queue::new(1 << 30); 2];

/// starts flows, and writes down whether its link is up
#[derive(Clone)]
struct Listener;

impl<M> Application<M> for Listener {
    type Timer = Infallible;
    type Input = Flow;
    type Record = bool;

    fn input<H: Host<Listener, M>>(&mut self, flow: Flow, host: &mut H) {
        host.start(flow);
    }

    fn timer<H: Host<Listener, M>>(&mut self, timer: Infallible, _: &mut H) {
        match timer {}
    }

    fn link_changed<H: Host<Listener, M>>(&mut self, port: u32, host: &mut H) {
        let is_up = host.is_up(port);
        host.record(|| is_up);
    }
}

type Net = Network<OpenLoop, Listener>;
type Runs = Both<Device<OpenLoop, Listener>>;

fn host(network: &mut Net, at: SwitchId) -> HostId {
    let transport = OpenLoop::new(OPEN_LOOP);
    let host = network.host(at, LINK, (&QUEUES, &QUEUES), transport, Listener);
    host.unwrap()
}

/// what a packet met, or what a host heard
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Fate {
    /// of the flow
    Arrived(u32),
    Lost(LossReason),
    IsUp(bool),
}

fn run(network: Net) -> (Runs, NodeMap, Vec<(Time, NodeId, Fate)>) {
    let (inputs, nodes) = network.build().unwrap();
    let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
    run.run(Time::MAX, &mut trace).unwrap();
    let fate = |record| match record {
        Record::Transport(open_loop::Completion { flow, .. }) => Fate::Arrived(flow),
        Record::Loss(loss) => Fate::Lost(loss.reason),
        Record::App(is_up) => Fate::IsUp(is_up),
        other => panic!("{other:?}"),
    };
    let fates = trace.into_iter();
    let fates = fates.map(|(time, node, record)| (time, node, fate(record)));
    (run, nodes, fates.collect())
}

/// bursts of a host, which wait at a switch for a cable of 100 Gb/s that is cut once. the port
/// sends on until it notices, and all that is lost. what waits then is dropped, and what comes
/// before the cable is whole again
#[test]
fn a_port_sends_on_until_it_notices_a_cut() {
    let slow = Link {
        speed: Speed::gbps(100),
        ..LINK
    };
    let (slot, wire) = (SLOT.as_ps() * 8, WIRE.as_ps() * 8);
    let [host, near, far] = [NodeId(1), NodeId(0), NodeId(2)];
    let mut met = [0; 3];
    for seed in 0..400 {
        let dice = &mut Random::new(seed, 0, 7);
        let first = (WIRE + CABLE + LATENCY).as_ps();
        // half the time the first or the last bit of a packet of the first burst
        let mut moment = |slots: u64| match dice.below(4) {
            0 => dice.below(slots) * slot,
            1 => dice.below(slots) * slot + wire,
            _ => dice.below(slots * slot),
        };
        let cut = first + moment(30);
        let detection = moment(12) * (seed % 4).min(1);
        let until = cut + 1 + moment(25);
        let mut starts: Vec<u64> = [0, moment(20), moment(60)]
            .into_iter()
            .flat_map(|time| [time; 12])
            .collect();
        starts.sort();
        let noticed = Some(cut + detection).filter(|noticed| *noticed < until);

        let mut network = Network::new(seed);
        let switch = network.switch(LATENCY);
        let hosts = [LINK, slow].map(|link| {
            let transport = OpenLoop::new(OPEN_LOOP);
            let host = network.host(switch, link, (&QUEUES, &QUEUES), transport, Listener);
            host.unwrap()
        });
        network.detection_time(Duration::from_ps(detection));
        let [from, to] = [cut, until].map(Time::from_ps);
        network.link_down(from, (switch, 1), to).unwrap();

        let (mut want, mut counted) = (Vec::new(), [0, 0]);
        let mut free = [0, 0];
        for (id, start) in (0..).zip(starts) {
            let flow = Flow::new(hosts[1], id, PAYLOAD);
            (network.start(Time::from_ps(start), hosts[0], flow)).unwrap();
            let sent = free[0].max(start);
            free[0] = sent + SLOT.as_ps();
            let comes = sent + first;
            let begins = free[1].max(comes);
            let dropped = match noticed {
                Some(noticed) if (noticed..until).contains(&comes) => Some(comes),
                Some(noticed) if comes < noticed && noticed <= begins => Some(noticed),
                _ => None,
            };
            let (time, node, fate) = if let Some(time) = dropped {
                counted[1] += 1;
                (time, near, Fate::Lost(LossReason::LinkDown))
            } else {
                free[1] = begins + slot;
                let arrives = begins + wire + CABLE.as_ps();
                if begins < until && cut < begins + wire {
                    counted[0] += 1;
                    // the far end finds what was on the cable as it was cut
                    let (time, node) = match begins < cut {
                        true => (arrives, far),
                        false => (begins, near),
                    };
                    (time, node, Fate::Lost(LossReason::LinkCut))
                } else {
                    met[2] += 1;
                    (arrives, far, Fate::Arrived(id))
                }
            };
            want.push((time, node, fate));
        }
        if let Some(noticed) = noticed {
            want.push((noticed, far, Fate::IsUp(false)));
            want.push((until, far, Fate::IsUp(true)));
        }
        let (run, _, got) = run(network);
        let mut got: Vec<_> = (got.into_iter())
            .map(|(time, node, fate)| (time.as_ps(), node, fate))
            .collect();
        got.sort();
        want.sort();
        assert_eq!(got, want, "seed {seed}: cut {cut}, {detection}, {until}");
        let counters = run.node(near).port(1).counters();
        assert_eq!([counters.lost, counters.dropped], counted, "seed {seed}");
        assert_eq!(counters.corrupted, 0);
        assert_eq!(run.node(host).port(0).counters().lost, 0);
        (met[0], met[1]) = (met[0] + counted[0], met[1] + counted[1]);
    }
    assert!(met.iter().all(|count| *count > 1_000), "{met:?}");
}

/// a flow of one packet from any host to any other every 10 us, so that each is alone. faults of
/// links and switches lose every n-th of the packets that they match, and no host hears of it
#[test]
fn a_fault_loses_what_it_matches_and_nobody_is_told() {
    let (mut arrived, mut gone) = (0, 0);
    for seed in 0..40 {
        let dice = &mut Random::new(seed, 0, 7);
        let mut network = Network::new(seed);
        let spine = network.switch(LATENCY);
        let leaves = [(); 3].map(|()| network.switch(LATENCY));
        for leaf in leaves {
            network.link(leaf, spine, LINK, &QUEUES).unwrap();
        }
        let hosts = [0, 0, 1, 1, 2, 2].map(|leaf| host(&mut network, leaves[leaf]));
        let span = 400 * 10_000_000;
        // what each port has against a packet, before its queue and on its link: from, until, the
        // loss, and what has matched
        type Faults = Vec<(u64, u64, PacketLoss, u64)>;
        let mut faults: BTreeMap<PortId, [Faults; 2]> = BTreeMap::new();
        for _ in 0..12 {
            let from = dice.below(span);
            let until = from + dice.below(span / 2);
            let leaf = |any| [None, None, Some(leaves[0]), Some(leaves[2])][any as usize];
            let every = NonZeroU64::new(1 + dice.below(4)).unwrap();
            let loss = PacketLoss {
                packets: Match {
                    src: leaf(dice.below(4)),
                    dst: leaf(dice.below(4)),
                    classes: Classes::of([&[0, 1][..], &[1], &[0]][dice.below(3) as usize]),
                    ..Match::ALL
                },
                model: LossModel::Every(every),
            };
            let times = [from, until].map(Time::from_ps);
            let ports: Vec<PortId> = match dice.below(4) {
                0 => vec![(hosts[dice.below(6) as usize], 0).into()],
                1 => vec![(leaves[dice.below(3) as usize], dice.below(3) as u32).into()],
                2 => vec![(spine, dice.below(3) as u32).into()],
                _ => {
                    let switch = [spine, leaves[1]][dice.below(2) as usize];
                    (network.switch_loss(times[0], switch, times[1], loss)).unwrap();
                    (0..3).map(|port| (switch, port).into()).collect()
                }
            };
            if let [port] = ports[..] {
                (network.tx_loss(times[0], port, times[1], loss)).unwrap();
            }
            let on_link = usize::from(ports.len() == 1);
            for port in ports {
                faults.entry(port).or_default()[on_link].push((from, until, loss, 0));
            }
        }
        let mut want = Vec::new();
        for id in 0..400 {
            let start = u64::from(id) * 10_000_000;
            let from = dice.below(6) as usize;
            let to = (from + 1 + dice.below(5) as usize) % 6;
            let flow = Flow::new(hosts[to], id, PAYLOAD);
            (network.start(Time::from_ps(start), hosts[from], flow)).unwrap();
            let (near, far) = (leaves[from / 2], leaves[to / 2]);
            let last = (NodeId(far.0), PortId::from((far, 1 + (to % 2) as u32)));
            let first = (NodeId(4 + from as u32), (hosts[from], 0).into());
            let between = [
                (NodeId(near.0), (near, 0).into()),
                (NodeId(spine.0), (spine, far.0 - 1).into()),
            ];
            let hops = match near == far {
                true => vec![first, last],
                false => vec![first, between[0], between[1], last],
            };
            let mut now = start;
            let mut is_lost = false;
            for (node, port) in hops {
                for place in faults.entry(port).or_default() {
                    // what is lost before the queue does not come to the link
                    if is_lost {
                        break;
                    }
                    for (from, until, loss, matched) in place {
                        let Match {
                            src, dst, classes, ..
                        } = loss.packets;
                        let is_active = (*from..*until).contains(&now);
                        let is_meant = src.is_none_or(|leaf| leaf == near)
                            && dst.is_none_or(|leaf| leaf == far)
                            && classes.has(1);
                        if is_active && is_meant {
                            *matched += 1;
                            is_lost |= match loss.model {
                                LossModel::Every(nth) => *matched % nth == 0,
                                _ => unreachable!(),
                            };
                        }
                    }
                }
                if is_lost {
                    want.push((now, node, Fate::Lost(LossReason::Silent)));
                    gone += 1;
                    break;
                }
                now += (WIRE + CABLE + LATENCY).as_ps();
            }
            if !is_lost {
                let at = NodeId(4 + to as u32);
                want.push((now - LATENCY.as_ps(), at, Fate::Arrived(id)));
                arrived += 1;
            }
        }
        let (run, _, got) = run(network);
        let got: Vec<_> = (got.into_iter())
            .map(|(time, node, fate)| (time.as_ps(), node, fate))
            .collect();
        assert_eq!(got, want, "seed {seed}");
        let ports = run.nodes().flat_map(Device::ports);
        let counted: u64 = ports.map(|port| port.counters().lost).sum();
        let silent = |(.., fate): &&(_, _, Fate)| *fate == Fate::Lost(LossReason::Silent);
        assert_eq!(counted as usize, want.iter().filter(silent).count());
    }
    assert!(arrived > 1_000 && gone > 1_000, "{arrived} and {gone}");
}

/// a packet that its link corrupts, or that a fault or a cut loses as it begins, is on the wire all
/// the same when another cut comes. it is counted once
#[test]
fn what_is_lost_is_not_lost_again() {
    let all = LossModel::Every(NonZeroU64::MIN);
    for way in 0..3 {
        let mut network = Network::new(1);
        let switch = network.switch(LATENCY);
        let hosts = [(); 2].map(|()| host(&mut network, switch));
        network.detection_time(Duration::from_us(1));
        let link = (hosts[0], 0);
        let [before, start, cut, after] = [0, 1_000, 2_000, 3_000].map(Time::from_ps);
        match way {
            0 => network.link_from(link).unwrap().loss = all,
            1 => network.tx_loss(before, link, cut, all).unwrap(),
            _ => network.link_down(before, link, cut).unwrap(),
        }
        network.link_down(cut, link, after).unwrap();
        let flow = Flow::new(hosts[1], 0, PAYLOAD);
        network.start(start, hosts[0], flow).unwrap();
        let (run, nodes, fates) = run(network);
        let reason = [
            LossReason::Corrupted,
            LossReason::Silent,
            LossReason::LinkCut,
        ][way];
        assert_eq!(fates, [(start, nodes.hosts[0], Fate::Lost(reason))]);
        assert_eq!(
            run.node(nodes.hosts[0]).port(0).counters().lost,
            1,
            "{reason:?}"
        );
    }
}

/// `hosts`: the delay of their cables. where that is long, a run divides the leaves
fn fabric(seed: u64, link: Link, hosts: Duration) -> (Net, LeafSpineIds) {
    let mut network = Network::new(seed);
    network.multipath(Multipath::Ecmp);
    let queues = [Queue::new(1 << 20), Queue::new(20_000)];
    let fabric = LeafSpine {
        leaves: 4,
        spines: 3,
        hosts_per_leaf: 4,
        planes: 1,
        latency: LATENCY,
        host_link: Link {
            delay: hosts,
            ..link
        },
        fabric_link: link,
        switch_queues: &queues,
        host_queues: &QUEUES,
    };
    let host = |_| (OpenLoop::new(OPEN_LOOP), Listener);
    let ids = fabric.build(&mut network, host).unwrap();
    (network, ids)
}

/// flows of up to 40 packets, so that queues grow and drop some
fn load(network: &mut Net, dice: &mut Random, us: u64) {
    let mut starts: Vec<(u64, u64)> = (0..12 * us)
        .map(|_| (dice.below(us * 1_000_000), dice.below(16)))
        .collect();
    starts.sort();
    for (id, (time, from)) in (0..).zip(starts) {
        let to = HostId(((from + 1 + dice.below(15)) % 16) as u32);
        let flow = Flow::new(to, id, (1 + dice.below(40)) * PAYLOAD);
        let time = Time::from_ps(time);
        (network.start(time, HostId(from as u32), flow)).unwrap();
    }
}

#[derive(Clone, Copy)]
enum Fault {
    Cable(PortId, Time),
    Switch(SwitchId, Time),
    Loss(PortId, Time, PacketLoss),
    SwitchLoss(SwitchId, Time, PacketLoss),
    Speed(PortId, Speed),
    Down(PortId, Time, WhileDown),
}

impl Fault {
    fn give(self, time: Time, network: &mut Net) -> Result<(), NetworkError> {
        match self {
            Fault::Cable(port, until) => network.link_down(time, port, until),
            Fault::Switch(switch, until) => network.switch_down(time, switch, until),
            Fault::Loss(port, until, loss) => network.tx_loss(time, port, until, loss),
            Fault::SwitchLoss(switch, until, loss) => {
                network.switch_loss(time, switch, until, loss)
            }
            Fault::Speed(port, speed) => network.link_speed(time, port, speed),
            Fault::Down(port, until, packets) => network.tx_down(time, port, until, packets),
        }
    }

    fn inputs(
        self,
        time: Time,
        nodes: &NodeMap,
    ) -> Result<NodeInputs<Flow, Infallible>, NetworkError> {
        match self {
            Fault::Cable(port, until) => nodes.link_down(time, port, until),
            Fault::Switch(switch, until) => nodes.switch_down(time, switch, until),
            Fault::Loss(port, until, loss) => nodes.tx_loss(time, port, until, loss),
            Fault::SwitchLoss(switch, until, loss) => nodes.switch_loss(time, switch, until, loss),
            Fault::Speed(port, speed) => nodes.link_speed(time, port, speed),
            Fault::Down(port, until, packets) => nodes.tx_down(time, port, until, packets),
        }
    }
}

/// a run that is given failures as it goes on does what it does if it knows them from the start,
/// and a copy of it that is not given them does what a run without them does
#[test]
fn a_run_takes_failures_as_it_goes_on() {
    for seed in 0..16 {
        let dice = &mut Random::new(seed, 0, 7);
        let make = || {
            let hosts = [CABLE, CABLE * 200][seed as usize % 2];
            let (mut network, ids) = fabric(seed, LINK, hosts);
            network.detection_time(Duration::from_ns(700 * (seed % 3)));
            load(&mut network, &mut Random::new(seed, 0, 8), 60);
            (network, ids)
        };
        let (mut before, ids) = make();
        let switches: Vec<SwitchId> = ids.leaves.iter().chain(&ids.spines).copied().collect();
        let mut faults = Vec::new();
        for _ in 0..25 {
            let time = Time::from_ps(20_000_000 + dice.below(40_000_000));
            let until = time + Duration::from_ns(dice.below(15_000));
            let switch = switches[dice.below(7) as usize];
            let port = match dice.below(3) {
                0 => (HostId(dice.below(16) as u32), 0).into(),
                _ => (switch, dice.below(4) as u32).into(),
            };
            let loss = PacketLoss {
                packets: Match {
                    pairs: dice.next() as u32,
                    flows: [u32::MAX, dice.next() as u32][dice.below(2) as usize],
                    ..Match::ALL
                },
                model: LossModel::random(0.3),
            };
            let speed = Speed::per_byte(LINK.speed.time(1) * (1 + dice.below(4)));
            let fault = match dice.below(6) {
                0 => Fault::Cable(port, until),
                1 => Fault::Switch(switch, until),
                2 => Fault::Loss(port, until, loss),
                3 => Fault::SwitchLoss(switch, until, loss),
                4 => Fault::Speed(port, speed),
                _ => Fault::Down(port, until, WhileDown::Hold),
            };
            fault.give(time, &mut before).unwrap();
            faults.push((time, fault));
        }
        let (known, _, want) = run(before);
        let (without, _, healthy) = run(make().0);

        let (inputs, nodes) = make().0.build().unwrap();
        let (mut late, mut trace) = (Both::with_checksum(inputs), Vec::new());
        late.run(Time::from_ps(19_000_000), &mut trace).unwrap();
        let (mut spared, mut other) = (late.clone(), trace.clone());
        for (time, fault) in faults {
            for (time, node, input) in fault.inputs(time, &nodes).unwrap() {
                late.event(time, node, input).unwrap();
            }
        }
        late.run(Time::MAX, &mut trace).unwrap();
        spared.run(Time::MAX, &mut other).unwrap();
        assert_eq!(late.checksum(), known.checksum(), "seed {seed}");
        assert_eq!(spared.checksum(), without.checksum(), "seed {seed}");
        assert_eq!((trace.len(), other.len()), (want.len(), healthy.len()));
        assert!(
            want.len() != healthy.len(),
            "seed {seed}: the same with failures"
        );
    }
}

/// links lose packets at random. what a fault draws, or one that hits nothing, changes nothing else
#[test]
fn a_fault_draws_numbers_of_its_own() {
    let lossy = Link {
        loss: LossModel::random(0.05),
        ..LINK
    };
    let outcome = |chance: Option<f64>| {
        let (mut network, ids) = fabric(3, lossy, CABLE);
        load(&mut network, &mut Random::new(3, 0, 8), 60);
        for switch in ids.leaves.iter().chain(&ids.spines) {
            let Some(chance) = chance else {
                continue;
            };
            let [from, until] = [10, 40].map(|us| Time::ZERO + Duration::from_us(us));
            let loss = PacketLoss {
                packets: Match {
                    classes: Classes::of(&[1]),
                    ..Match::ALL
                },
                model: LossModel::Bernoulli((chance * 4e9) as u32),
            };
            network.switch_loss(from, *switch, until, loss).unwrap();
        }
        run(network).2
    };
    assert_eq!(outcome(None), outcome(Some(0.0)));
    assert!(outcome(None) != outcome(Some(0.01)));
}

/// a black hole takes all packets of a pair of hosts or of a flow, or none. another salt, others
#[test]
fn a_share_of_pairs_or_flows_is_always_the_same() {
    let outcome = |packets: Match| {
        let mut network = Network::new(1);
        let switches = [(); 2].map(|()| network.switch(LATENCY));
        (network.link(switches[0], switches[1], LINK, &QUEUES)).unwrap();
        let hosts: Vec<HostId> = (0..60)
            .map(|nth| host(&mut network, switches[nth % 2]))
            .collect();
        let hole = PacketLoss {
            packets,
            model: LossModel::ALL,
        };
        (network.tx_loss(Time::ZERO, (switches[0], 0), Time::MAX, hole)).unwrap();
        // 3 flows of a packet between any two on different switches
        let mut id = 0;
        for from in (0..60).step_by(2) {
            for to in (1..60).step_by(2) {
                for _ in 0..3 {
                    let time = Time::ZERO + Duration::from_us(id);
                    let flow = Flow::new(hosts[to], id as u32, PAYLOAD);
                    network.start(time, hosts[from], flow).unwrap();
                    id += 1;
                }
            }
        }
        let (.., got) = run(network);
        let arrived = got.iter().filter_map(|(.., fate)| match fate {
            Fate::Arrived(flow) => Some(*flow),
            _ => None,
        });
        let mut through = vec![0; 900];
        for flow in arrived {
            through[flow as usize / 3] += 1;
        }
        through
    };
    let half = |salt| Match {
        pairs: 1 << 31,
        salt,
        ..Match::ALL
    };
    let (one, two) = (outcome(half(1)), outcome(half(2)));
    assert!(one.iter().chain(&two).all(|flows| [0, 3].contains(flows)));
    // 450 pairs each on average, with a deviation of 15
    let whole = |through: &[i32]| through.iter().filter(|flows| **flows == 3).count();
    assert!((390..510).contains(&whole(&one)) && (390..510).contains(&whole(&two)));
    let both = one.iter().zip(&two).filter(|(a, b)| a == b).count();
    assert!((390..510).contains(&both), "{both} pairs alike");
    // of 2,700 flows a quarter, with a deviation of 22.5
    let flows = outcome(Match {
        flows: 1 << 30,
        ..Match::ALL
    });
    let lost = 2_700 - flows.iter().sum::<i32>();
    assert!((585..765).contains(&lost), "{lost} flows lost");
    let split = flows.iter().filter(|flows| [1, 2].contains(*flows)).count();
    assert!(split > 300, "{split} pairs of which some flows are lost");
}

/// credits of packets that a fault loses come back, and what starts after it arrives
#[test]
fn a_lossless_class_goes_on_after_a_fault() {
    let mut most = 0;
    for every in 1..6 {
        let mut network = Network::new(1);
        network.buffer(Buffer {
            cbfc: Some(ue_1_1::cbfc(
                Classes::of(&[1]),
                64,
                CreditLimit::PerClass(1_000),
            )),
            alpha: Some(Alpha::new(1, 1)),
            ..Buffer::new(1 << 20)
        });
        let switch = network.switch(LATENCY);
        let hosts = [(); 3].map(|()| host(&mut network, switch));
        let at = |us| Time::ZERO + Duration::from_us(us);
        for (time, from, id, packets) in [(0, 1, 0, 1_000), (0, 2, 0, 1_000), (52, 1, 1, 100)] {
            let flow = Flow::new(hosts[0], id, packets * PAYLOAD);
            network.start(at(time), hosts[from], flow).unwrap();
        }
        let loss = LossModel::Every(NonZeroU64::new(every).unwrap());
        (network.tx_loss(at(5), (hosts[1], 0), at(40), loss)).unwrap();
        let (run, nodes, got) = run(network);
        let alone = (LATENCY + CABLE * 2) + WIRE * 2 + SLOT * 99;
        let last = (at(52) + alone, nodes.hosts[0], Fate::Arrived(1));
        assert_eq!(got.last(), Some(&last));
        let sender = run.node(nodes.hosts[1]).host().unwrap();
        assert_eq!(sender.port(0).credits_used(Time::MAX, 1).unwrap_or(0), 0);
        most = most.max(sender.port(0).counters().lost);
    }
    assert!(most > 200, "{most}");
}

/// a run takes no input that its node cannot do, and says so
#[test]
fn a_node_refuses_what_it_cannot_do() {
    let build = |is_dynamic| {
        let (mut network, ids) = fabric(1, LINK, CABLE * 200);
        if is_dynamic {
            network.dynamic_routing();
        }
        let down = LinkState::default().switch_down(ids.spines[0]);
        let routes = network.routes(&down).unwrap();
        let (inputs, nodes) = network.build().unwrap();
        (Both::with_checksum(inputs), nodes, routes, ids)
    };
    let (at, later) = (Time::from_ps(1), Time::from_ps(2));
    // a switch in two parts keeps its routes
    let (mut run, nodes, routes, ids) = build(false);
    let leaf = ids.leaves[0].0 as usize;
    let node = nodes.switches[leaf];
    let refused = Err(InputError::Refused(node));
    let reroute = |routes| Input::Reroute(routes);
    assert_eq!(run.event(at, node, reroute(routes[leaf].clone())), refused);
    // ports that are not there, and what only others do
    let port = 1 << 9;
    let flow = Flow::new(HostId(1), 0, PAYLOAD);
    let faster = Speed::gbps(1_600);
    let loss = LossModel::ALL.into();
    for input in [
        Input::LinkCut { port, until: later },
        Input::TxLoss {
            port,
            until: later,
            loss,
        },
        Input::LinkSpeed {
            port: 0,
            speed: faster,
        },
        Input::App(flow),
        Input::Rotate,
    ] {
        assert_eq!(run.event(at, node, input), refused);
    }
    let no_such = Err(NetworkError::NoSuchPort(port));
    let switch = SwitchId(leaf as u32);
    assert_eq!(
        nodes
            .link_down::<Flow, Infallible>(at, (switch, port), later)
            .map(|_| ()),
        no_such
    );
    // those of another switch
    let (mut run, nodes, routes, ids) = build(true);
    let [one, two] = [0, 1].map(|leaf| ids.leaves[leaf].0 as usize);
    let node = nodes.switches[one];
    let refused = Err(InputError::Refused(node));
    assert_eq!(run.event(at, node, reroute(routes[two].clone())), refused);
    assert_eq!(run.event(at, node, reroute(routes[one].clone())), Ok(()));
}

#[test]
fn a_retry_needs_packets_that_get_through() {
    let build = |loss| {
        let mut network = Network::new(1);
        let switch = network.switch(LATENCY);
        let sender = host(&mut network, switch);
        let link = network.link_from((sender, 0)).unwrap();
        (link.loss, link.retry) = (loss, Some(CABLE));
        network.build().err()
    };
    assert_eq!(build(LossModel::ALL), Some(NetworkError::Retry));
    assert_eq!(build(LossModel::random(0.5)), None);
}
