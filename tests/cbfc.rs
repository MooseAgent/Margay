//! credit-based flow control of UE 1.1 against arithmetic

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::{hpcc_2019, ieee_802_3dj_2026::ethernet};
use margay::model::roce::FixedRate;
use margay::model::{
    Buffer, Cbfc, Classes, CreditLimit, Device, Flow, HostId, LeafSpine, Link, Loss, LossModel,
    LossReason, Network, NetworkError, NodeMap, OpenLoop, Pfc, PortId, Queue, Random, Rate, Record,
    Roce, RoundRobin, Speed, SwitchId, Xoff, open_loop,
};
use std::num::NonZeroU64;

/// 800 Gb/s, 2 m: a byte takes 10 ps
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
/// bytes of a full packet, and of its header
const PACKET: u32 = 1_000;
const HEADER: u32 = 64;
const PAYLOAD: u64 = (PACKET - HEADER) as u64;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PACKET - HEADER,
    header_size: HEADER,
    class: 1,
    spray: false,
};
/// from one packet's first bit to the next packet's, in ps
const SLOT: u64 = 10 * 1_020;
/// from a packet's first bit at the host to when it can leave the switch, in ps
const TO_SWITCH: u64 = 10 * 1_008 + 10_000 + 250_000;
/// from there to its last bit at the other host
const TO_HOST: u64 = 10 * 1_008 + 10_000;
/// of a CF_Update, in ps
const UPDATE: u64 = 10 * 8 + 10_000;
const QUEUES: [Queue; 3] = [Queue::new(1 << 40); 3];
/// of the random test, in ps
const CABLE: u64 = 10_000_000;
const CROSSING: u64 = 250_000_000;

/// a packet takes 16 credits
fn cbfc(classes: &[u8], limit: CreditLimit) -> Cbfc {
    Cbfc {
        classes: Classes::of(classes),
        credit_size: 64,
        overhead: 0,
        limit,
        cf_min_timer: 800,
        cc_msg_timer: Duration::from_us(10),
        latency: Duration::ZERO,
    }
}

struct Ran {
    run: Both<Device<OpenLoop>>,
    nodes: NodeMap,
    /// sender, flow, when it had arrived in full
    done: Vec<(HostId, u32, Time)>,
    /// packets corrupted, and dropped
    lost: (usize, usize),
}

fn finish(network: Network<OpenLoop>) -> Ran {
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let mut ran = Ran {
        run,
        nodes,
        done: Vec::new(),
        lost: (0, 0),
    };
    for (time, _, record) in trace {
        match record {
            Record::Transport(open_loop::Completion { src, flow, .. }) => {
                ran.done.push((src, flow, time));
            }
            Record::Loss(Loss {
                reason: LossReason::Corrupted,
                ..
            }) => ran.lost.0 += 1,
            Record::Loss(_) => ran.lost.1 += 1,
            _ => panic!("{record:?}"),
        }
    }
    ran
}

/// host `n` sends flows of class `classes[n]` on one switch with `buffer`
fn hosts(buffer: Buffer, classes: &[u8]) -> Network<OpenLoop> {
    hosts_with(&QUEUES, buffer, classes)
}

fn hosts_with(queues: &[Queue], buffer: Buffer, classes: &[u8]) -> Network<OpenLoop> {
    let mut network = Network::new(1);
    network.buffer(buffer);
    let switch = network.switch(LATENCY);
    for class in classes {
        let host = OpenLoop::new(open_loop::Config {
            class: *class,
            ..OPEN_LOOP
        });
        network
            .host(switch, LINK, (queues, queues), host, ())
            .unwrap();
    }
    network
}

fn start(network: &mut Network<OpenLoop>, from: u32, to: u32, id: u32, size: u64) {
    let dst = HostId(to);
    let flow = Flow::new(dst, id, size);
    network.start(Time::ZERO, HostId(from), flow).unwrap();
}

fn with(cbfc: Cbfc, ports: u64) -> Buffer {
    let credits = match cbfc.limit {
        CreditLimit::PerClass(credits) => u64::from(credits) * cbfc.classes.iter().count() as u64,
        CreditLimit::PerPort(credits) => credits.into(),
        other => panic!("{other:?}"),
    };
    Buffer {
        cbfc: Some(cbfc),
        ..Buffer::new(ports * credits * u64::from(cbfc.credit_size))
    }
}

/// with credits for `w` packets the host sends `w` in each loop of the credits: what a packet
/// takes to the switch, whose port is free, and its CF_Update back. until `w` fill the loop
#[test]
fn a_port_sends_what_its_credits_last_for() {
    let credit_loop = TO_SWITCH + UPDATE;
    for (w, spare) in [(1, 0), (2, 15), (5, 0), (27, 3), (28, 0), (60, 0)] {
        let limit = CreditLimit::PerClass(16 * w + spare);
        let mut network = hosts(with(cbfc(&[1], limit), 2), &[1, 1]);
        start(&mut network, 0, 1, 0, 1_000 * PAYLOAD);
        let ran = finish(network);
        let last = match u64::from(w) * SLOT < credit_loop {
            true => 999 / u64::from(w) * credit_loop + 999 % u64::from(w) * SLOT,
            false => 999 * SLOT,
        };
        let end = Time::from_ps(last + TO_SWITCH + TO_HOST);
        assert_eq!((ran.done[0].2, ran.lost), (end, (0, 0)), "{w} packets");
    }
}

/// when each packet arrives, worked out packet by packet: a host sends `sizes` to a host
/// whose link is slower, over a switch of latency `CROSSING`, each link `CABLE` long. ps a byte
/// takes: from the first host, to the second, and on the way of the updates. none if a packet
/// leaves the switch as an update does: the order of the two is a rule of the kernel
fn reference(sizes: &[u32], cbfc: Cbfc, [fast, slow, back]: [u64; 3]) -> Option<Vec<u64>> {
    let CreditLimit::PerClass(limit) = cbfc.limit else {
        unreachable!();
    };
    let gap = back * u64::from(cbfc.cf_min_timer);
    let latency = cbfc.latency.as_ps();
    // of the updates sent so far: when each reached the host, and the credits freed by then
    let mut updates: Vec<(u64, u32)> = Vec::new();
    // when the next update leaves the switch, if one is due, and when the last left
    let (mut due, mut last): (Option<u64>, Option<u64>) = (None, None);
    let (mut used, mut freed) = (0, 0);
    let (mut host_free, mut port_free) = (0u64, 0u64);
    let mut ends = Vec::new();
    // packets on the way or queued: when the switch has the credits of each back, and how many
    let mut leaves: std::collections::VecDeque<(u64, u32)> = std::collections::VecDeque::new();
    for bytes in sizes {
        let credits = cbfc.credits(*bytes);
        used += credits;
        // lets the switch run until the host has the credits
        let begins = loop {
            let had = updates.iter().find(|(_, freed)| used - *freed <= limit);
            if used <= limit {
                break host_free;
            }
            if let Some((at, _)) = had {
                break host_free.max(*at);
            }
            // the next thing at the switch: an update that is due, or a packet that leaves
            let left = leaves.front().map(|(at, _)| *at);
            if due.is_some() && due == left {
                return None;
            }
            match (due, left) {
                (Some(at), left) if left.is_none_or(|left| at < left) => {
                    updates.push((at + back * 8 + CABLE + latency, freed));
                    (due, last) = (None, Some(at));
                }
                (_, Some(at)) => {
                    freed += leaves.pop_front().unwrap().1;
                    due = due.or(Some(last.map_or(at, |last| at.max(last + gap))));
                }
                _ => unreachable!("credits come back"),
            }
        };
        host_free = begins + fast * u64::from(20 + bytes);
        let arrives = begins + fast * u64::from(8 + bytes) + CABLE + CROSSING;
        let sent = arrives.max(port_free);
        port_free = sent + slow * u64::from(20 + bytes);
        leaves.push_back((sent + latency, credits));
        ends.push(sent + slow * u64::from(8 + bytes) + CABLE);
    }
    Some(ends)
}

#[test]
fn random_packets_leave_as_a_model_of_one_link_says() {
    let mut compared = 0;
    for seed in 0..60 {
        let mut random = Random::new(seed, 0, 0);
        // odd, so that two events seldom fall on one picosecond
        let bytes = [
            10_007,
            [10_009, 20_011, 40_009][random.below(3) as usize],
            7_001,
        ];
        let cbfc = Cbfc {
            credit_size: [32, 64, 256][random.below(3) as usize],
            overhead: random.below(29) as i32 - 16,
            cf_min_timer: 400 + random.below(3_000) as u32,
            latency: Duration::from_ps([0, random.below(300_000)][random.below(2) as usize]),
            ..cbfc(&[1], CreditLimit::PerClass(0))
        };
        let most = cbfc.credits(PACKET);
        let limit = most + random.below(40 * u64::from(most)) as u32;
        let cbfc = Cbfc {
            limit: CreditLimit::PerClass(limit),
            ..cbfc
        };
        let mut network = Network::new(1);
        network.buffer(with(cbfc, 2));
        let switch = network.switch(Duration::from_ps(CROSSING));
        let link = |byte| Link {
            speed: Speed::per_byte(Duration::from_ps(byte)),
            delay: Duration::from_ps(CABLE),
            ..LINK
        };
        for links in [[bytes[2], bytes[0]], [bytes[1], bytes[2]]] {
            let host = OpenLoop::new(OPEN_LOOP);
            let queues = (&QUEUES[..], &QUEUES[..]);
            let host = network.host(switch, links.map(link), queues, host, ());
            host.unwrap();
        }
        // a flow is one packet
        let sizes: Vec<u32> = (0..400)
            .map(|_| HEADER + 1 + random.below(PAYLOAD) as u32)
            .collect();
        for (id, bytes) in (0..).zip(&sizes) {
            start(&mut network, 0, 1, id, (bytes - HEADER).into());
        }
        let ran = finish(network);
        let ends: Vec<u64> = ran.done.iter().map(|(.., time)| time.as_ps()).collect();
        let Some(expected) = reference(&sizes, cbfc, bytes) else {
            continue;
        };
        let first = ends.iter().zip(&expected).position(|(a, b)| a != b);
        assert_eq!((ends.len(), first), (400, None), "seed {seed}");
        assert_eq!(ran.lost, (0, 0));
        compared += 1;
    }
    assert!(compared > 50, "{compared}");
}

/// a class out of credits keeps no other from sending, unless they share the limit of the port.
/// hosts 0 and 1 send to host 2, in classes 1 and 2, over a link of a tenth of the speed. host
/// 3, in class 2 as well, has the switch to itself
#[test]
fn a_class_without_credits_blocks_no_other() {
    let slot = |limit| {
        let mut network = Network::new(1);
        network.buffer(with(cbfc(&[1, 2], limit), 4));
        let [near, far] = [LATENCY; 2].map(|latency| network.switch(latency));
        let queues = (&QUEUES[..], &QUEUES[..]);
        for class in [1, 2] {
            let host = OpenLoop::new(open_loop::Config { class, ..OPEN_LOOP });
            network.host(near, LINK, queues, host, ()).unwrap();
        }
        network.link(near, far, LINK, &QUEUES).unwrap();
        for speed in [80, 800] {
            let link = Link {
                speed: Speed::gbps(speed),
                ..LINK
            };
            let host = OpenLoop::new(OPEN_LOOP);
            network.host(far, [link, LINK], queues, host, ()).unwrap();
        }
        // class 1 to the slow host, class 2 to the fast one, over the same link between the two
        start(&mut network, 0, 2, 0, 500 * PAYLOAD);
        start(&mut network, 1, 3, 0, 500 * PAYLOAD);
        let ran = finish(network);
        assert_eq!(ran.lost, (0, 0));
        let of = |host| ran.done.iter().find(|(src, ..)| *src == HostId(host));
        of(1).unwrap().2.as_ps() / SLOT / 500
    };
    // alone it would take one slot a packet, and beside class 1 at a tenth, 1.1
    assert_eq!(slot(CreditLimit::PerClass(16 * 40)), 1);
    // class 1 takes the credits of the port, and the other goes at its pace
    assert!(slot(CreditLimit::PerPort(16 * 40)) >= 9);
}

/// one update tells of two classes, and what its timer lets through is less than four need: each
/// has its turn. one host sends to four others, each class to one, and all end together
#[test]
fn no_class_waits_for_the_updates_of_others() {
    let shared = Queue {
        round_robin: Some(RoundRobin::Packet),
        ..Queue::new(1 << 40)
    };
    for timer in [800, 5_000, 20_000] {
        let cbfc = Cbfc {
            cf_min_timer: timer,
            ..cbfc(&[1, 2, 3, 4], CreditLimit::PerClass(16 * 30))
        };
        let mut network = hosts_with(&[shared; 5], with(cbfc, 5), &[0, 1, 2, 3, 4]);
        for from in 1..5 {
            start(&mut network, from, 0, 0, 1_000 * PAYLOAD);
        }
        let done = finish(network).done;
        let times = done.iter().map(|(.., time)| time.as_ps());
        let (first, last) = (times.clone().min().unwrap(), times.max().unwrap());
        assert!(last - first < 60 * SLOT, "{timer}: {first} to {last}");
    }
}

/// host 0 sends to a host with a tenth of its link in one class, and to one with all of it in
/// another. the second flow takes what the first leaves: once that is out of credits, the host
/// hands over none of its packets
#[test]
fn a_flow_without_credits_holds_up_no_other_of_its_host() {
    let slow = Link::new(Speed::gbps(80), Duration::from_ns(10));
    let config = hpcc_2019::roce(48, 60, false, false);
    let mut network = Network::<Roce<FixedRate>>::new(1);
    network.buffer(with(cbfc(&[1, 2], CreditLimit::PerClass(2_000)), 3));
    let switch = network.switch(LATENCY);
    let hosts = [LINK, slow, LINK].map(|link| {
        let transport = Roce::new(config, FixedRate(Rate::of(LINK.speed)));
        (network.host(switch, link, (&QUEUES, &QUEUES), transport, ())).unwrap()
    });
    for id in 0..2 {
        let flow = Flow {
            class: Some(1 + id as u8),
            ..Flow::new(hosts[1 + id as usize], id, 1 << 40)
        };
        network.start(Time::ZERO, hosts[0], flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    let mut until = |us| {
        let end = Time::ZERO + Duration::from_us(us);
        run.run(end, &mut trace).unwrap();
        [1, 2].map(|port| run.node(nodes.switches[0]).port(port).counters().bytes)
    };
    let (before, after) = (until(100), until(200));
    let gbps = [0, 1].map(|port| (after[port] - before[port]) * 8 / 100_000);
    assert!((70..=80).contains(&gbps[0]), "{gbps:?}");
    assert!((680..=720).contains(&gbps[1]), "{gbps:?}");
}

/// with a loss every second packet and credits for one, by hand. a corrupted packet leaves no
/// credits until the next CC_Update, at a multiple of 10 us
#[test]
fn a_cc_update_brings_back_the_credits_of_corrupted_packets() {
    let mut network = hosts(with(cbfc(&[1], CreditLimit::PerClass(16)), 2), &[1, 1]);
    network.link_from((HostId(0), 0)).unwrap().loss = LossModel::Every(NonZeroU64::new(2).unwrap());
    for id in 0..5 {
        start(&mut network, 0, 1, id, PAYLOAD);
    }
    let ran = finish(network);
    let credit_loop = TO_SWITCH + UPDATE;
    // packet 1 of a pair arrives, 2 is corrupted at `credit_loop` after it. then the CC_Update
    // takes 64 bytes to the switch, the CF_Update comes back, and the next pair begins
    let back = (8 + 64) * 10 + 10_000 + 250_000 + UPDATE;
    let begins = [0, 10_000_000 + back, 20_000_000 + back];
    let ends = begins.map(|time| Time::from_ps(time + TO_SWITCH + TO_HOST));
    let done: Vec<_> = ran
        .done
        .iter()
        .map(|(_, flow, time)| (*flow, *time))
        .collect();
    assert_eq!(done, [(0, ends[0]), (2, ends[1]), (4, ends[2])]);
    assert!(credit_loop < 10_000_000);
    assert_eq!(ran.lost, (2, 0));
}

/// 200 random flows on eight hosts under two spines, with credits for two to nine packets a
/// port: none is dropped, no port holds more than its credits, and in the end every port has
/// all its credits back. in classes with credits and one without
#[test]
fn no_packet_is_dropped_and_every_credit_comes_back() {
    for seed in 0..20 {
        let mut random = Random::new(seed, 0, 0);
        let packets = 2 + random.below(8) as u32;
        let limit = match random.below(2) {
            0 => CreditLimit::PerClass(16 * packets),
            _ => CreditLimit::PerPort(32 * packets),
        };
        let buffer = with(cbfc(&[1, 2], limit), 6);
        let mut network = Network::new(seed);
        network.buffer(Buffer {
            size: buffer.size + 100_000_000,
            ..buffer
        });
        let fabric = LeafSpine {
            leaves: 2,
            spines: 2,
            hosts_per_leaf: 4,
            planes: 1,
            latency: LATENCY,
            host_link: LINK,
            fabric_link: LINK,
            switch_queues: &QUEUES,
            host_queues: &QUEUES,
        }
        .build(&mut network, |host| {
            (
                OpenLoop::new(open_loop::Config {
                    class: host as u8 % 3,
                    spray: true,
                    ..OPEN_LOOP
                }),
                (),
            )
        })
        .unwrap();
        let mut times: Vec<u64> = (0..200).map(|_| random.below(20_000_000)).collect();
        times.sort_unstable();
        for (id, time) in (0..).zip(times) {
            let from = random.below(8) as usize;
            let to = (from + 1 + random.below(7) as usize) % 8;
            let flow = Flow::new(fabric.hosts[to], id, 1 + random.below(20 * PAYLOAD));
            (network.start(Time::from_ps(time), fabric.hosts[from], flow)).unwrap();
        }
        let ran = finish(network);
        assert_eq!((ran.done.len(), ran.lost), (200, (0, 0)), "seed {seed}");
        for (hosts, node) in [(false, &ran.nodes.switches[0]), (true, &ran.nodes.hosts[0])] {
            let used = |port, class| match hosts {
                true => ran
                    .run
                    .node(*node)
                    .host()
                    .unwrap()
                    .credits_used(port, class),
                false => ran
                    .run
                    .node(*node)
                    .switch()
                    .unwrap()
                    .credits_used(port, class),
            };
            assert_eq!(
                [used(0, 0), used(0, 1), used(0, 2)],
                [None, Some(0), Some(0)]
            );
        }
        for node in &ran.nodes.switches {
            let switch = ran.run.node(*node).switch().unwrap();
            for port in 0..switch.ports().len() as u32 {
                assert_eq!(
                    (switch.credits_used(port, 1), switch.credits_used(port, 2)),
                    (Some(0), Some(0))
                );
            }
        }
    }
}

/// packets come the other way, `after` later. a CF_Update waits until 256 bytes of the one on
/// the wire have left. a packet soon after makes up for its 8 bytes
#[test]
fn an_update_goes_into_a_packet_after_its_first_256_bytes() {
    let (mut waited, mut went) = (0, 0);
    for after in (100..SLOT).step_by(500) {
        let buffer = with(cbfc(&[1], CreditLimit::PerClass(16)), 3);
        let size = buffer.size + 1_000_000;
        let mut network = hosts(Buffer { size, ..buffer }, &[1, 0, 1]);
        // host 0 has credits for one packet at a time. host 1 sends in a class without credits
        start(&mut network, 0, 2, 0, 3 * PAYLOAD);
        let (dst, size) = (HostId(0), 100 * PAYLOAD);
        let flow = Flow::new(dst, 0, size);
        let at = Time::from_ps(after);
        network.start(at, HostId(1), flow).unwrap();
        let ran = finish(network);
        // the first update finds the port idle and takes nothing. the second is due this long after
        // a packet has begun with its 8 bytes of preamble
        let on_wire = (TO_SWITCH + UPDATE - after) % SLOT;
        let wait = (10 * (8 + 256)).max(on_wire) - on_wire;
        let third = 2 * (TO_SWITCH + UPDATE) + wait;
        let of = |host| ran.done.iter().find(|(src, ..)| *src == HostId(host));
        let end = |time| Time::from_ps(time + TO_SWITCH + TO_HOST);
        assert_eq!(of(0).unwrap().2, end(third), "after {after} ps");
        assert_eq!(of(1).unwrap().2, end(after + 99 * SLOT + 2 * 80));
        (waited, went) = (waited + u32::from(wait > 0), went + u32::from(wait == 0));
    }
    assert!(waited > 3 && went > 3, "{waited} {went}");
}

/// as above, with packets of 200 bytes and nothing between them. an update goes behind the one on
/// the wire, though the next is due at that moment
#[test]
fn an_update_goes_behind_a_short_packet_and_ahead_of_the_next() {
    let link = Link::new(LINK.speed, LINK.delay);
    let to_switch = 10 * u64::from(PACKET) + 10_000 + 250_000;
    let short = 200;
    for after in (0..10 * short).step_by(250) {
        let buffer = with(cbfc(&[1], CreditLimit::PerClass(16)), 3);
        let size = buffer.size + 1_000_000;
        let mut network = Network::new(1);
        network.buffer(Buffer { size, ..buffer });
        let switch = network.switch(LATENCY);
        for (class, bytes) in [(1, PACKET), (0, short as u32), (1, PACKET)] {
            let host = OpenLoop::new(open_loop::Config {
                mss: bytes - HEADER,
                class,
                ..OPEN_LOOP
            });
            let queues = (&QUEUES[..], &QUEUES[..]);
            network.host(switch, link, queues, host, ()).unwrap();
        }
        // host 0 has credits for one packet at a time
        start(&mut network, 0, 2, 0, 3 * PAYLOAD);
        let back = Flow::new(HostId(0), 0, 1_000 * (short - u64::from(HEADER)));
        network
            .start(Time::from_ps(after), HostId(1), back)
            .unwrap();
        let ran = finish(network);
        let of = |host| ran.done.iter().find(|(src, ..)| *src == HostId(host));
        let to_host = 10 * u64::from(PACKET) + 10_000;
        let earliest = 2 * (to_switch + UPDATE) + to_switch + to_host;
        let late = of(0).unwrap().2.as_ps() - earliest;
        assert!(late <= 2 * 10 * short, "{late} ps for start {after}");
        // 3 updates have gone between its packets, 8 bytes each
        let end = after + 10 * short * 1_000 + 10_000 + 250_000 + 10 * short + 10_000;
        assert_eq!(of(1).unwrap().2.as_ps() - end, 3 * 80, "start {after}");
    }
}

/// credits stand for room that a switch must have, and neither they nor pauses reach through
/// a circuit switch
#[test]
fn a_network_that_cannot_be_lossless_is_refused() {
    let credits = cbfc(&[1], CreditLimit::PerClass(160));
    let mut buffer = with(credits, 2);
    assert!(hosts(buffer, &[1, 1]).build().is_ok());
    buffer.size -= 1;
    let refused = hosts(buffer, &[1, 1]).build();
    assert!(matches!(
        refused,
        Err(NetworkError::Lossless(SwitchId(0), _))
    ));
    let pfc = Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Bytes(0),
        xon_offset: 0,
    };
    let paused = Buffer {
        pfc: Some(pfc),
        ..Buffer::new(1 << 20)
    };
    for (buffer, lossless) in [
        (with(credits, 3), true),
        (paused, true),
        (Buffer::new(1 << 20), false),
    ] {
        let mut network = hosts(buffer, &[1, 1]);
        let ocs = network.ocs(Duration::ZERO);
        let fiber = network.fiber(SwitchId(0), ocs, LINK, &QUEUES, Duration::ZERO);
        assert_eq!(fiber, Ok(0));
        let refused = matches!(network.build(), Err(NetworkError::Lossless(SwitchId(0), _)));
        assert_eq!(refused, lossless);
    }
    let _: PortId = (SwitchId(0), 1).into();
}

/// a packet goes back long after others have gone the other way. the CF_Updates for them went over
/// a wire that was idle, and take nothing of it
#[test]
fn updates_on_an_idle_wire_cost_no_packet_anything() {
    for packets in [0, 1, 10, 1_000, 10_000] {
        // the last update leaves by then, and a packet goes back up to 2 us after it
        let last = TO_SWITCH + packets * SLOT;
        for after in [1_000, 50_000, 300_000, 2_000_000] {
            let buffer = with(cbfc(&[1], CreditLimit::PerClass(1_600)), 2);
            let mut network = hosts(buffer, &[1, 1]);
            if packets > 0 {
                start(&mut network, 0, 1, 0, packets * PAYLOAD);
            }
            let at = Time::from_ps(last + after);
            let flow = Flow::new(HostId(0), 0, PAYLOAD);
            network.start(at, HostId(1), flow).unwrap();
            let done = finish(network).done;
            let back = done.iter().find(|(src, ..)| *src == HostId(1));
            let took = back.unwrap().2 - at;
            assert_eq!(took.as_ps(), TO_SWITCH + TO_HOST, "{packets}, {after}");
        }
    }
}
