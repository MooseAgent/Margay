//! cables that are cut, against a list of when each is whole

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::ue_1_1;
use margay::model::{
    Alpha, Buffer, Classes, CreditLimit, Device, Flow, HostId, LeafSpine, Link, Loss, LossModel,
    LossReason, Network, NetworkError, OpenLoop, Pfc, PortCounters, PortId, Queue, Random, Record,
    Speed, SwitchId, Xoff, open_loop,
};
use std::collections::BTreeSet;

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

fn host(network: &mut Network<OpenLoop>, at: SwitchId) -> HostId {
    let transport = OpenLoop::new(OPEN_LOOP);
    let host = network.host(at, LINK, (&QUEUES, &QUEUES), transport, ());
    host.unwrap()
}

/// two hosts, each on a switch of its own. cables and switches fail at random and together, half
/// of them as a packet goes by. every packet is alone, and arrives if each cable is whole from
/// its first bit there to its last. in every second case the cables go on at lower speeds
#[test]
fn a_packet_needs_its_cables_whole() {
    let us = |time| Duration::from_us(time).as_ps();
    let mut hit = 0;
    for seed in 0..200 {
        let mut dice = Random::new(seed, 0, 7);
        let mut network = Network::new(seed);
        let switches = [(); 2].map(|()| network.switch(LATENCY));
        (network.link(switches[0], switches[1], LINK, &QUEUES)).unwrap();
        let hosts = switches.map(|switch| host(&mut network, switch));
        let ports = [
            PortId::from((hosts[0], 0)),
            (switches[1], 0).into(),
            (switches[1], 1).into(),
        ];
        let speeds = &mut Random::new(seed, 0, 8);
        let slower = ports.map(|_| 1 << (speeds.below(3) * (seed % 2)));
        for (port, slower) in ports.into_iter().zip(slower) {
            let speed = Speed::per_byte(LINK.speed.time(1) * slower);
            network.link_speed(Time::ZERO, port, speed).unwrap();
        }
        let wires = slower.map(|slower| WIRE * slower);
        // when a packet begins at each cable
        let hops = wires.map(|wire| wire + CABLE + LATENCY);
        let begins = [Duration::ZERO, hops[0], hops[0] + hops[1]];
        // cable, from, until. cable 1 is the one between the switches
        let mut cuts: Vec<(usize, u64, u64)> = Vec::new();
        for nth in 0..12 {
            let (any, cable) = (dice.below(us(300)), dice.below(3) as usize);
            let wire = wires[cable].as_ps();
            let first = any / us(1) * us(1) + begins[cable].as_ps();
            let before = first.saturating_sub(dice.below(wire));
            let mut bit = || {
                let within = dice.below(wire);
                first + [0, wire - 1, wire, within][dice.below(4) as usize]
            };
            let (from, until) = match any % 3 {
                0 if nth == 11 => (us(200) + bit() % us(100), u64::MAX),
                0 => (any, any + bit() % us(30)),
                1 => (before, bit()),
                _ => {
                    let from = bit();
                    (from, from + dice.below(wire))
                }
            };
            let which = match dice.below(5) as usize {
                0..3 => cable,
                switch => switch,
            };
            // the second one changes nothing
            for from in [from, from + 1] {
                let (from, until) = (Time::from_ps(from), Time::from_ps(until));
                match which {
                    0 => network.link_down(from, (hosts[0], 0), until),
                    1 => network.link_down(from, (switches[0], 0), until),
                    2 => network.link_down(from, (switches[1], 1), until),
                    3 => network.switch_down(from, switches[0], until),
                    _ => network.switch_down(from, switches[1], until),
                }
                .unwrap();
            }
            let cables = [&[0][..], &[1], &[2], &[0, 1], &[1, 2]][which];
            cuts.extend(cables.iter().map(|cable| (*cable, from, until)));
        }
        let whole = |cable: usize, first: Time| {
            let (first, last) = (first.as_ps(), (first + wires[cable]).as_ps());
            let cut = |(at, from, until): &(usize, u64, u64)| {
                *at == cable && from < until && *from < last && first < *until
            };
            !cuts.iter().any(cut)
        };
        let mut want = BTreeSet::new();
        for id in 0..350 {
            let at = Time::ZERO + Duration::from_us(id.into());
            let flow = Flow::new(hosts[1], id, PAYLOAD);
            network.start(at, hosts[0], flow).unwrap();
            if (0..3).all(|cable| whole(cable, at + begins[cable])) {
                want.insert(id);
            }
        }
        assert!(
            (50..350).contains(&want.len()),
            "seed {seed}: {}",
            want.len()
        );
        let mut run = Both::with_checksum(network.build().unwrap().0);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        let gone = |record: &_| {
            matches!(
                record,
                Record::Loss(Loss {
                    reason: LossReason::LinkCut,
                    ..
                })
            )
        };
        let gone = trace.iter().filter(|(_, _, record)| gone(record)).count();
        let ports = run.nodes().flat_map(Device::ports);
        let counted: u64 = ports.map(|port| port.counters().lost).sum();
        assert_eq!(gone as u64, counted, "seed {seed}: {cuts:?}");
        hit += gone;
        let mut arrived = BTreeSet::new();
        for (_, _, record) in trace {
            if let Record::Transport(done) = record {
                assert_eq!(done.fct, begins[2] + hops[2] - LATENCY);
                arrived.insert(done.flow);
            }
        }
        assert_eq!(arrived, want, "seed {seed}: {cuts:?}");
    }
    assert!(hit > 30, "{hit}");
}

/// one packet over a cable with link layer retry, which is cut once. it is lost if that is so as
/// it goes for the last time
#[test]
fn a_retry_needs_its_cable_whole() {
    let turnaround = Duration::from_ns(30);
    let run = |seed, cut: Option<(u64, u64)>| {
        let mut network = Network::new(seed);
        let switch = network.switch(LATENCY);
        let hosts = [(); 2].map(|()| host(&mut network, switch));
        let port = (hosts[0], 0);
        let link = network.link_from(port).unwrap();
        (link.loss, link.retry) = (LossModel::Bernoulli(1 << 31), Some(turnaround));
        let flow = Flow::new(hosts[1], 0, PAYLOAD);
        network.start(Time::ZERO, hosts[0], flow).unwrap();
        if let Some((from, until)) = cut {
            let [from, until] = [from, until].map(Time::from_ps);
            network.link_down(from, port, until).unwrap();
        }
        let (inputs, nodes) = network.build().unwrap();
        let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
        run.run(Time::MAX, &mut trace).unwrap();
        let sender = run.node(nodes.hosts[0]).host().unwrap();
        let fct = trace.iter().find_map(|(_, _, record)| match record {
            Record::Transport(done) => Some(done.fct),
            _ => None,
        });
        let PortCounters {
            corrupted, lost, ..
        } = sender.port(0).counters();
        (fct, corrupted, lost)
    };
    let mut most = 0;
    for seed in 0..60 {
        let (whole, tries, lost) = run(seed, None);
        assert_eq!(lost, 0);
        let first = ((WIRE + turnaround) * tries).as_ps();
        let last = first + WIRE.as_ps();
        let alone = LATENCY + (CABLE + WIRE) * 2;
        assert_eq!(whole, Some(Duration::from_ps(first) + alone));
        // the port has the packet before the cable is cut
        let ends = [1, first.max(1), first + 1, last - 1, last, u64::MAX];
        for (nth, from) in ends[..5].iter().enumerate() {
            for until in &ends[nth..] {
                let is_lost = from < until && *from < last && first < *until;
                let fct = whole.filter(|_| !is_lost);
                let ran = run(seed, Some((*from, *until)));
                assert_eq!(ran, (fct, tries, is_lost.into()), "{from} {until}");
            }
        }
        most = most.max(tries);
    }
    assert!(most > 3);
}

/// two hosts fill the link of a third, in a class that is lossless by PFC or by credits, with link
/// layer retry or without. the cable of one is cut at some moment, paused or not, and is whole
/// again once the buffer is empty. what the host starts after that arrives. the credits of a
/// packet that was on the cable come back
#[test]
fn a_lossless_class_goes_on_after_a_cut() {
    let xoff = 100_000;
    let pfc = Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Bytes(xoff),
        xon_offset: xoff,
    };
    let cbfc = Some(ue_1_1::cbfc(
        Classes::of(&[1]),
        64,
        CreditLimit::PerClass(1_000),
    ));
    let retry = (LossModel::Bernoulli(1), Some(CABLE * 3));
    let mut hit = 0;
    for (pfc, cbfc, (loss, retry)) in [
        (Some(pfc), None, (LossModel::None, None)),
        (None, cbfc, (LossModel::None, None)),
        (None, cbfc, retry),
    ] {
        for moment in 0..40 {
            let mut network = Network::new(1);
            network.buffer(Buffer {
                pfc,
                cbfc,
                alpha: Some(Alpha::new(1, 1)),
                ..Buffer::new(1 << 20)
            });
            let switch = network.switch(LATENCY);
            let hosts = [(); 3].map(|()| host(&mut network, switch));
            let link = network.link_from((hosts[1], 0)).unwrap();
            (link.loss, link.retry) = (loss, retry);
            let mut start = |at, from: usize, id, packets| {
                let flow = Flow::new(hosts[0], id, packets * PAYLOAD);
                network.start(at, hosts[from], flow).unwrap();
            };
            // no CC_Update is due then
            let after = Time::ZERO + Duration::from_us(52);
            start(Time::ZERO, 1, 0, 1_000);
            start(Time::ZERO, 2, 0, 1_000);
            start(after, 1, 1, 100);
            let cut = Time::ZERO + Duration::from_ns(5_000 + 137 * moment);
            network
                .link_down(cut, (hosts[1], 0), cut + Duration::from_us(30))
                .unwrap();
            let (inputs, nodes) = network.build().unwrap();
            let mut run = Both::with_checksum(inputs);
            let mut trace = Vec::new();
            run.run(Time::MAX, &mut trace).unwrap();
            let last = trace.iter().rev().find_map(|(_, _, record)| match record {
                Record::Transport(done) => Some((done.src, done.flow, done.fct)),
                _ => None,
            });
            let alone = (LATENCY + CABLE * 2) + WIRE * 2 + SLOT * 99;
            assert_eq!(last, Some((hosts[1], 1, alone)), "cut at {cut:?}");
            let device: &Device<OpenLoop> = run.node(nodes.switches[0]);
            assert_eq!(device.port(0).queue_length(), 0);
            let sender = run.node(nodes.hosts[1]).host().unwrap();
            assert_eq!(sender.port(0).credits_used(Time::MAX, 1).unwrap_or(0), 0);
            hit += sender.port(0).counters().lost;
            let gone = |record: &_| {
                matches!(
                    record,
                    Record::Loss(Loss {
                        reason: LossReason::LinkCut,
                        ..
                    })
                )
            };
            let gone = trace.iter().filter(|(_, _, record)| gone(record)).count();
            assert_eq!(gone as u64, sender.port(0).counters().lost);
        }
    }
    assert!((40..80).contains(&hit), "{hit}");
}

/// three cables from host to host at 800 Gb/s, which go on at a half, a quarter or an eighth of
/// that at random, and at all of it again. a packet leaves at the speed that its cable has as it
/// begins. a switch that cuts through hears of it after 64 bytes, but at a lower speed after all of
/// it
#[test]
fn a_cable_goes_on_at_another_speed() {
    let mut arrivals = [0; 2];
    for (seed, cuts_through) in (0..60).map(|seed| (seed, seed % 2 == 1)) {
        let mut dice = Random::new(seed, 0, 8);
        let mut network = Network::new(seed);
        if cuts_through {
            network.cut_through(64);
        }
        let switches = [(); 2].map(|()| network.switch(LATENCY));
        (network.link(switches[0], switches[1], LINK, &QUEUES)).unwrap();
        let hosts = switches.map(|switch| host(&mut network, switch));
        let ports = [
            PortId::from((hosts[0], 0)),
            (switches[0], 0).into(),
            (switches[1], 1).into(),
        ];
        // a port of a link that may corrupt packets sends in a way of its own
        for port in ports.iter().filter(|_| seed % 4 > 1) {
            network.link_from(*port).unwrap().loss = LossModel::Bernoulli(0);
        }
        // from when on, and how many times slower than it was made
        let mut speeds = ports.map(|_| vec![(Time::ZERO, 1)]);
        for _ in 0..8 {
            let (cable, slower) = (dice.below(3) as usize, 1 << dice.below(4));
            let latest = speeds[cable].last().unwrap().0;
            let time = latest + Duration::from_ps(1 + dice.below(3_000_000));
            speeds[cable].push((time, slower));
            let speed = Speed::per_byte(LINK.speed.time(1) * slower);
            network.link_speed(time, ports[cable], speed).unwrap();
        }
        let (mut free, mut want) = ([Time::ZERO; 3], Vec::new());
        for id in 0..600 {
            let mut at = Time::ZERO + SLOT * id;
            (network.start(at, hosts[0], Flow::new(hosts[1], id as u32, PAYLOAD))).unwrap();
            let began = at;
            for (cable, (free, speeds)) in free.iter_mut().zip(&speeds).enumerate() {
                let begins = at.max(*free);
                let now = speeds.iter().rev().find(|(from, _)| *from <= begins);
                let slower = now.unwrap().1;
                let time = |bytes: u64| LINK.speed.time(bytes) * slower;
                *free = begins + time(1_020);
                let heard = match cuts_through && cable < 2 && slower == 1 {
                    true => time(8 + 64),
                    false => time(1_008),
                };
                at = begins + heard + CABLE + if cable < 2 { LATENCY } else { Duration::ZERO };
            }
            want.push((at, at - began));
        }
        let mut trace = Vec::new();
        let mut run = Both::with_checksum(network.build().unwrap().0);
        run.run(Time::MAX, &mut trace).unwrap();
        let done = trace.iter().map(|(time, _, record)| match record {
            Record::Transport(done) => (*time, done.fct),
            other => panic!("{other:?}"),
        });
        assert_eq!(done.collect::<Vec<_>>(), want, "seed {seed}: {speeds:?}");
        arrivals[usize::from(cuts_through)] += want.len();
    }
    assert_eq!(arrivals, [18_000; 2]);
}

/// margay computes bounds for a run from the speeds that its cables are made with
#[test]
fn a_cable_gets_no_faster_than_it_was_made() {
    let mut network = Network::new(1);
    let switch = network.switch(LATENCY);
    let port = PortId::from((host(&mut network, switch), 0));
    let faster = Speed::gbps(1_600);
    network.link_speed(Time::ZERO, port, faster).unwrap();
    assert_eq!(network.build().err(), Some(NetworkError::LinkSpeed(port)));
    let mut network = Network::<OpenLoop>::new(1);
    let (switch, ocs) = (network.switch(LATENCY), network.ocs(Duration::ZERO));
    (network.fiber(switch, ocs, LINK, &QUEUES, Duration::ZERO)).unwrap();
    let refused = network.link_speed(Time::ZERO, (switch, 0), LINK.speed);
    assert_eq!(refused, Err(NetworkError::LinkSpeed((switch, 0).into())));
}

/// one packet from 100 ns on, over a cable that goes on at another speed and is cut for 1 ns. the
/// packet is lost if the cut comes before its last bit has left, by the speed at which it began
#[test]
fn a_packet_goes_on_as_it_began_when_its_cable_is_cut() {
    let mut lost = [0; 2];
    let begins = 100_000;
    for (before, after) in [(1, 8), (8, 1), (2, 4)] {
        for change in [
            50_000, 99_000, 101_000, 103_000, 107_000, 120_000, 150_000, 200_000,
        ] {
            for cut in (60_000..200_000).step_by(3_700) {
                // a port that is down holds what it has
                if (cut..cut + 1_000).contains(&begins) {
                    continue;
                }
                let mut network = Network::new(1);
                let switch = network.switch(LATENCY);
                let hosts = [(); 2].map(|()| host(&mut network, switch));
                let port = PortId::from((hosts[0], 0));
                for (time, slower) in [(0, before), (change, after)] {
                    let speed = Speed::per_byte(LINK.speed.time(1) * slower);
                    (network.link_speed(Time::from_ps(time), port, speed)).unwrap();
                }
                let [from, until] = [cut, cut + 1_000].map(Time::from_ps);
                network.link_down(from, port, until).unwrap();
                let flow = Flow::new(hosts[1], 0, PAYLOAD);
                (network.start(Time::from_ps(begins), hosts[0], flow)).unwrap();
                let slower = if change <= begins { after } else { before };
                let is_lost = begins <= cut && cut < begins + WIRE.as_ps() * slower;
                let (inputs, nodes) = network.build().unwrap();
                let mut run = Both::with_checksum(inputs);
                let mut trace = Vec::new();
                run.run(Time::MAX, &mut trace).unwrap();
                let [(.., record)] = &trace[..] else {
                    panic!("{trace:?}");
                };
                let counted = run.node(nodes.hosts[0]).port(0).counters().lost;
                let is_there = matches!(record, Record::Transport(_));
                let case = (before, after, change, cut);
                assert_eq!((is_there, counted), (!is_lost, is_lost.into()), "{case:?}");
                lost[usize::from(is_lost)] += 1;
            }
        }
    }
    assert!(lost.iter().all(|count| *count > 100), "{lost:?}");
}

/// a run divides the leaves of a fabric whose hosts are further away than its spines. cables on
/// both sides of a leaf get other speeds and are cut, and every executor does the same
#[test]
fn a_switch_in_two_parts_hears_of_a_new_speed() {
    let mut lost = 0;
    for seed in 0..60 {
        let dice = &mut Random::new(seed, 0, 7);
        let mut network = Network::new(seed);
        let queues = [Queue::new(20_000); 2];
        let fabric = LeafSpine {
            leaves: 4,
            spines: 3,
            hosts_per_leaf: 4,
            planes: 1,
            latency: LATENCY,
            host_link: Link {
                delay: CABLE * 100,
                ..LINK
            },
            fabric_link: LINK,
            switch_queues: &queues,
            host_queues: &QUEUES,
        };
        let ids = (fabric.build(&mut network, |_| (OpenLoop::new(OPEN_LOOP), ()))).unwrap();
        let span = 40_000_000;
        let mut starts: Vec<_> = (0..400).map(|_| dice.below(span)).collect();
        starts.sort();
        for (id, time) in (0..).zip(starts) {
            let from = dice.below(16);
            let to = HostId(((from + 1 + dice.below(15)) % 16) as u32);
            let flow = Flow::new(to, id, (1 + dice.below(40)) * PAYLOAD);
            (network.start(Time::from_ps(time), HostId(from as u32), flow)).unwrap();
        }
        for nth in 0..12 {
            let time = Time::from_ps(dice.below(span));
            let leaf = ids.leaves[dice.below(4) as usize];
            let port = (leaf, dice.below(7) as u32);
            let speed = Speed::per_byte(LINK.speed.time(1) * (1 + dice.below(4)));
            network.link_speed(time, port, speed).unwrap();
            if nth % 2 == 0 {
                continue;
            }
            // some at once, so that a packet of the old speed is on the cable
            let cut = time + Duration::from_ps(dice.below(3) * dice.below(20_000));
            let until = cut + Duration::from_ns(dice.below(3_000));
            network.link_down(cut, port, until).unwrap();
        }
        let (inputs, _) = network.build().unwrap();
        let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
        run.run(Time::MAX, &mut trace).unwrap();
        let gone =
            |record: &_| matches!(record, Record::Loss(loss) if loss.reason == LossReason::LinkCut);
        lost += trace.iter().filter(|(_, _, record)| gone(record)).count();
    }
    assert!(lost > 100, "{lost} packets on a cable as it was cut");
}
