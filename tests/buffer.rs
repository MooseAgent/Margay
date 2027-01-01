//! a buffer shared by the queues of a switch, dynamic thresholds and PFC, against arithmetic

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::open_loop::Header;
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::ue_1_1;
use margay::model::program::abm::{self, Abm};
use margay::model::{
    Alpha, Buffer, Classes, CreditLimit, Device, Flow, HostId, Link, Managed, Network, NodeMap,
    OpenLoop, Pfc, PortCounters, Program, Queue, QueueDiscipline, Random, Record, RoundRobin,
    Speed, Trimming, WhileDown, Xoff, open_loop,
};
use std::convert::Infallible;
use std::fmt::Debug;
use std::sync::Arc;

/// 800 Gb/s, 2 m
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
/// bytes of a full packet, and of its payload
const PACKET: u64 = 1_000;
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 1,
    spray: false,
};
/// from one packet's first bit to the next packet's
const SLOT: Duration = Duration::from_ps(10 * 1_020);
/// one packet from host to host through the switch
const ACROSS: Duration = Duration::from_ps(2 * 10 * 1_008 + 2 * 10_000 + 250_000);
const QUEUES: [Queue; 2] = [Queue {
    round_robin: Some(RoundRobin::Deficit(1_000)),
    ..Queue::new(1 << 40)
}; 2];

struct Ran<S: Program<Header, Message = Infallible> = ()> {
    run: Both<Device<OpenLoop, (), S>>,
    nodes: NodeMap,
    /// when each flow had arrived in full
    done: Vec<Time>,
}

/// hosts on one switch with this buffer. each `(from, to, packets)` is a flow from time zero
fn run(hosts: u32, buffer: Buffer, flows: &[(u32, u32, u64)], until: Time) -> Ran {
    run_program((), &vec![1; hosts as usize], buffer, flows, until)
}

/// `classes`: that of what each host sends
fn run_program<S>(
    program: S,
    classes: &[u8],
    buffer: Buffer,
    flows: &[(u32, u32, u64)],
    until: Time,
) -> Ran<S>
where
    S: Program<Header, Message = Infallible, Record: Copy + PartialEq + Debug>,
    S: Program<Header>,
{
    let mut network = Network::with_program(1, program);
    network.buffer(buffer);
    let switch = network.switch(LATENCY);
    for class in classes {
        let host = OpenLoop::new(open_loop::Config {
            class: *class,
            ..OPEN_LOOP
        });
        let queues = (&QUEUES[..], &QUEUES[..]);
        network.host(switch, LINK, queues, host, ()).unwrap();
    }
    for (id, (from, to, packets)) in (0..).zip(flows) {
        let flow = Flow::new(HostId(*to), id, packets * PAYLOAD);
        network.start(Time::ZERO, HostId(*from), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(until, &mut trace).unwrap();
    let ended = |(time, _, record): &(Time, _, Record<_, _, _>)| match record {
        Record::Transport(_) => Some(*time),
        _ => None,
    };
    let done = trace.iter().filter_map(ended).collect();
    Ran { run, nodes, done }
}

impl Ran {
    fn port(&self, port: u32) -> (PortCounters, u64) {
        let port = self.run.node(self.nodes.switches[0]).port(port);
        (port.counters(), port.queue_length())
    }

    fn peak(&self) -> u64 {
        let switch = self.run.node(self.nodes.switches[0]);
        switch.switch().unwrap().buffer_watermark().unwrap()
    }

    fn pauses(&self, host: usize) -> u64 {
        let host = self.run.node(self.nodes.hosts[host]).host().unwrap();
        host.port(0).counters().pauses
    }
}

/// `k` ports, each offered twice what it sends, settle at `alpha B / (1 + k alpha)` bytes
/// each (Choudhury and Hahne, 1998)
#[test]
fn congested_queues_share_a_buffer_by_dynamic_thresholds() {
    let size = 1_000_000;
    for (alpha, share) in [
        (Alpha::new(1, 1), 1.0),
        (Alpha::new(1, 4), 0.25),
        (Alpha::new(8, 1), 8.0),
    ] {
        for k in [1u32, 2, 4] {
            let buffer = Buffer {
                alpha: Some(alpha),
                watermark: true,
                ..Buffer::new(size)
            };
            // hosts 0..k receive, two of the rest send to each
            let flows: Vec<_> = (0..k)
                .flat_map(|to| [(k + 2 * to, to, 9_999), (k + 2 * to + 1, to, 9_999)])
                .collect();
            let ran = run(3 * k, buffer, &flows, Time::ZERO + Duration::from_us(90));
            let want = share * size as f64 / (1.0 + f64::from(k) * share);
            for port in 0..k {
                let (counters, queued) = ran.port(port);
                assert!(counters.dropped > 0, "{alpha:?}, {k} ports");
                // one packet more or less at every port moves the threshold by alpha k packets
                let step = 2.0 + f64::from(k) * share;
                let off = (queued as f64 - want).abs() / PACKET as f64;
                assert!(off <= step, "{alpha:?}, {k} ports: {queued}, want {want}");
            }
        }
    }
}

/// ABM bounds what a class holds, however many of its queues are congested: `k` of them hold
/// together what one would, `alpha B / (1 + alpha)`. and where two classes share a link, each
/// queue drains at half of its speed and may hold half
#[test]
fn abm_gives_the_queues_of_a_class_what_one_would_have() {
    let (size, alpha) = (1_000_000, 0.5);
    let abm = |congested: fn(u64, u64) -> u64| {
        let abm = Abm::new(abm::Config {
            alphas: Arc::new([Alpha::new(1, 2); 2]),
            is_unscheduled: |_: &Header| false,
            unscheduled_alpha: Alpha::new(0, 1),
            interval: Duration::from_us(2),
            congested,
        });
        Managed::new((), abm)
    };
    let until = Time::ZERO + Duration::from_us(90);
    // of its link a queue fills 1,000 bytes in 1,020
    let line = PACKET as f64 * 10.0 / SLOT.as_ps() as f64;
    let share = |queued: u64, threshold: u64| 1_024 * u64::from(queued * 10 >= threshold * 9);
    let bytes = |queued: u64, _: u64| queued.min(20_000) * 1_024 / 20_000;
    for (name, congested) in [
        ("0.9 of the threshold", share as fn(_, _) -> _),
        ("20 kB", bytes),
    ] {
        for k in [1u32, 2, 4] {
            let flows: Vec<_> = (0..k)
                .flat_map(|to| [(k + 2 * to, to, 9_999), (k + 2 * to + 1, to, 9_999)])
                .collect();
            let classes = vec![1; 3 * k as usize];
            let buffer = Buffer::new(size);
            let ran = run_program(abm(congested), &classes, buffer, &flows, until);
            let want = alpha * line * size as f64 / (1.0 + alpha * line) / f64::from(k);
            let switch = ran.run.node(ran.nodes.switches[0]);
            for port in 0..k {
                let queued = switch.port(port).queue_length() as f64;
                let off = (queued - want).abs() / PACKET as f64;
                assert!(off <= 4.0, "{name}, {k}: {queued}, want {want}");
            }
        }
        // four senders to one host, two in each class
        let flows = [(1, 0, 9_999), (2, 0, 9_999), (3, 0, 9_999), (4, 0, 9_999)];
        let classes = [1, 0, 0, 1, 1];
        let ran = run_program(abm(congested), &classes, Buffer::new(size), &flows, until);
        let share = alpha * line / 2.0;
        let want = share * size as f64 / (1.0 + 2.0 * share);
        let port = ran.run.node(ran.nodes.switches[0]).port(0);
        for class in [0, 1] {
            let queued = port.class_queue_length(class) as f64;
            let off = (queued - want).abs() / PACKET as f64;
            assert!(off <= 4.0, "{name}, class {class}: {queued}, want {want}");
        }
    }
}

/// two hosts send to one. nothing is lost, the receiver's link never idles, and a port
/// holds at most `xoff` and what comes before the pause has taken effect: the pause frame
/// and its cable, the packet the host is sending then, that cable and the switch's latency
#[test]
fn a_pause_keeps_what_an_ingress_port_holds_within_its_headroom() {
    let (xoff, each) = (100 * PACKET, 2_000);
    let buffer = Buffer {
        pfc: Some(Pfc {
            classes: Classes::of(&[1]),
            xoff: Xoff::Bytes(xoff),
            xon_offset: 10 * PACKET,
        }),
        watermark: true,
        ..Buffer::new(1 << 20)
    };
    let ran = run(3, buffer, &[(1, 0, each), (2, 0, each)], Time::MAX);
    let (counters, _) = ran.port(0);
    assert_eq!((counters.packets, counters.dropped), (2 * each, 0));
    assert_eq!(ran.done.len(), 2);
    let last = Time::ZERO + ACROSS + SLOT.times(2 * each - 1);
    assert_eq!(ran.done[1], last, "the link to the receiver was idle");
    // 72 bytes of pause, two cables, the latency, and a packet that had just begun
    let feedback = 720 + 2 * 10_000 + 250_000 + 10 * 1_020;
    let headroom = PACKET * (feedback as u64).div_ceil(SLOT.as_ps());
    assert!(ran.peak() <= 2 * (xoff + headroom), "{} bytes", ran.peak());
    assert!(ran.peak() > 2 * xoff);
    assert!(ran.pauses(1) > 1 && ran.pauses(2) > 1);
    assert_eq!(ran.pauses(0), 0);
}

/// a switch whose class `data` is lossless, with these queues
fn lossless(queues: &[Queue], credits: bool) -> std::thread::Result<()> {
    let cbfc = ue_1_1::cbfc(Classes::of(&[1]), 64, CreditLimit::PerClass(1_000));
    let pfc = Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Bytes(0),
        xon_offset: 0,
    };
    std::panic::catch_unwind(|| {
        let mut network: Network<OpenLoop> = Network::new(1);
        network.buffer(Buffer {
            cbfc: credits.then_some(cbfc),
            pfc: (!credits).then_some(pfc),
            watermark: true,
            ..Buffer::new(1 << 20)
        });
        let switch = network.switch(LATENCY);
        let transport = OpenLoop::new(OPEN_LOOP);
        (network.host(switch, LINK, (queues, queues), transport, ())).unwrap();
        network.build().unwrap();
    })
}

/// a packet that leaves from the middle of a queue, or that goes from one class to another,
/// is not one that PFC or credits can tell the ingress port of
#[test]
fn a_lossless_class_is_fifo_and_not_trimmed() {
    let queue = Queue::new(1 << 20);
    let trims = |class| Queue {
        trimming: Some(Trimming {
            size: 64,
            class,
            newest: false,
            last_hop: false,
        }),
        ..queue
    };
    let ranked = Queue {
        discipline: QueueDiscipline::Pfabric,
        ..queue
    };
    for credits in [false, true] {
        let good = [
            [queue, queue, queue],
            [queue, queue, trims(0)],
            [ranked, queue, ranked],
        ];
        for queues in good {
            assert!(lossless(&queues, credits).is_ok(), "{queues:?}");
        }
        let bad = [
            [queue, ranked, queue],
            [queue, trims(0), queue],
            [queue, queue, trims(1)],
        ];
        for queues in bad {
            let refused = lossless(&queues, credits).unwrap_err();
            let why = refused.downcast_ref::<&str>().unwrap();
            assert!(why.starts_with("a lossless class is first in"), "{why}");
        }
    }
}

/// PFC stops a class, not a flow: what a paused host sends elsewhere waits as well, though
/// its own path is empty. without PFC it does not wait, and the congested flows lose packets
#[test]
fn a_pause_stops_flows_that_meet_no_congestion() {
    let buffer = |pfc| Buffer {
        pfc,
        watermark: true,
        ..Buffer::new(200 * PACKET)
    };
    let pfc = Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Free(Alpha::new(1, 8)),
        xon_offset: 2 * PACKET,
    };
    // host 1 and 2 send to 0. host 1 sends to 3 after that
    let flows = [(1, 0, 3_000), (2, 0, 3_000), (1, 3, 100)];
    let lossless = run(4, buffer(Some(pfc)), &flows, Time::MAX);
    assert_eq!(lossless.port(0).0.dropped, 0);
    let lossy = run(4, buffer(None), &flows, Time::MAX);
    assert!(lossy.port(0).0.dropped > 0);
    // host 1 is done with both flows after 3,100 slots, as if it were alone
    let alone = Time::ZERO + ACROSS + SLOT.times(3_100 - 1);
    assert_eq!(lossy.done[0], alone);
    assert!(lossless.done.iter().max() > Some(&(Time::ZERO + SLOT.times(5_900))));
}

/// a dynamic `xoff` falls as the buffer fills: with `n` ingress ports held at it, each holds
/// about `alpha B / (1 + n alpha)`
#[test]
fn ingress_ports_share_a_buffer_by_dynamic_xoff() {
    let size = 2_000_000u64;
    for senders in [2u32, 4, 8] {
        let buffer = Buffer {
            pfc: Some(Pfc {
                classes: Classes::of(&[1]),
                xoff: Xoff::Free(Alpha::new(1, 8)),
                xon_offset: 0,
            }),
            watermark: true,
            ..Buffer::new(size)
        };
        let flows: Vec<_> = (1..=senders).map(|from| (from, 0, 9_999)).collect();
        let ran = run(
            senders + 1,
            buffer,
            &flows,
            Time::ZERO + Duration::from_us(80),
        );
        let (counters, queued) = ran.port(0);
        assert_eq!(counters.dropped, 0);
        let n = f64::from(senders);
        let want = n * 0.125 * size as f64 / (1.0 + n * 0.125);
        // each port runs over by what comes before its pause takes effect, 29 packets
        let above = queued as f64 - want;
        assert!(
            above.abs() <= n * 29.0 * PACKET as f64,
            "{senders}: {queued}, want {want}"
        );
    }
}

/// a switch serves its ports one after the other in every visit in which the buffer can only
/// count, and in order of time in the others. `Sequential` has one order. bursts to one host
/// fill the buffer now and then, among traffic that leaves it nearly empty
#[test]
fn a_buffer_fares_the_same_in_both_orders() {
    const HOSTS: u32 = 24;
    let buffer = Buffer {
        alpha: Some(Alpha::new(1, 2)),
        pfc: Some(Pfc {
            classes: Classes::of(&[1]),
            xoff: Xoff::Free(Alpha::new(1, 4)),
            xon_offset: 20_000,
        }),
        watermark: true,
        ..Buffer::new(1_500_000)
    };
    let mut network = Network::new(1);
    network.buffer(buffer);
    let switch = network.switch(LATENCY);
    for host in 0..HOSTS {
        let host = OpenLoop::new(open_loop::Config {
            class: host as u8 % 2,
            ..OPEN_LOOP
        });
        let queues = (&QUEUES[..], &QUEUES[..]);
        network.host(switch, LINK, queues, host, ()).unwrap();
    }
    let mut dice = Random::new(7, 0, 0);
    let mut time = 0;
    for id in 0..2_000 {
        time += dice.below(2 * 8 * SLOT.as_ps());
        let to = dice.below(HOSTS.into()) as u32;
        let burst = id % 400 == 399;
        for from in 0..if burst { HOSTS } else { 1 } {
            let from = if burst {
                from
            } else {
                dice.below(HOSTS.into()) as u32
            };
            let packets = if burst { 100 } else { 1 + dice.below(30) };
            let flow = Flow::new(HostId(to), id * HOSTS + from, packets * PAYLOAD);
            network
                .start(Time::from_ps(time), HostId(from), flow)
                .unwrap();
        }
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut ports = Vec::new();
    while run.next_event().is_some() {
        let until = run.now() + Duration::from_us(5);
        run.run(until, &mut Vec::new()).unwrap();
        ports = run.each(|node| {
            let ports = node
                .ports()
                .map(|port| (port.counters(), port.queue_length()));
            let peak = node.switch().and_then(|switch| switch.buffer_watermark());
            (ports.collect::<Vec<_>>(), peak)
        });
    }
    let count = |what: fn(&PortCounters) -> u64| {
        let ports = ports.iter().flat_map(|(ports, _)| ports);
        ports.map(|(port, _)| what(port)).sum::<u64>()
    };
    let (dropped, pauses) = (count(|port| port.dropped), count(|port| port.pauses));
    assert!(dropped > 100 && pauses > 20, "{dropped} {pauses}");
}

/// a receiver at a tenth of the speed. the first packet is on its wire for 3.2 us, longer than
/// a visit of the switch, and the next two come meanwhile. room for 2 is left: the queue counts
/// the packet on the wire
#[test]
fn a_packet_on_the_wire_takes_room_in_a_later_visit() {
    let mut network = Network::new(1);
    network.buffer(Buffer::new(10_000));
    let switch = network.switch(LATENCY);
    let queues = [Queue::new(1 << 40)];
    let slow = ethernet(10, Duration::from_ns(10));
    for link in [slow, LINK, LINK, LINK] {
        let host = OpenLoop::new(open_loop::Config {
            mss: 3_936,
            class: 0,
            ..OPEN_LOOP
        });
        let queues = (&queues[..], &queues[..]);
        network.host(switch, link, queues, host, ()).unwrap();
    }
    for (from, ns) in [(1, 0), (2, 2_000), (3, 2_100)] {
        let flow = Flow::new(HostId(0), from, 3_936);
        let start = Time::ZERO + Duration::from_ns(ns);
        network.start(start, HostId(from), flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let (_, step) = run.pass();
    assert!(step < Duration::from_ns(1_000), "a visit ends before");
    run.run(Time::MAX, &mut ()).unwrap();
    let dropped = run.each(|node| {
        let ports = node.switch().map(|_| node.ports());
        ports.map_or(0, |ports| ports.map(|port| port.counters().dropped).sum())
    });
    assert_eq!(dropped.iter().sum::<u64>(), 1);
}

/// 100 packets come within 8.1 us to a port that sends one a microsecond, to an optical circuit
/// switch: 91 are queued when the last has come. at 15 us the light is gone, and the port drops
/// the 85 it has left. later as many come again
#[test]
fn a_port_without_light_gives_its_buffer_back() {
    let mut network = Network::new(1);
    network.buffer(Buffer {
        watermark: true,
        ..Buffer::new(1 << 40)
    });
    let queues = [Queue::new(1 << 24)];
    let ocs = network.ocs(Duration::ZERO);
    let ten = Duration::from_ns(10);
    let fiber = Link::new(Speed::gbps(8), ten);
    let hosts = [(); 2].map(|()| {
        let switch = network.switch(LATENCY);
        let lock = Duration::ZERO;
        network.fiber(switch, ocs, fiber, &queues, lock).unwrap();
        let host = OpenLoop::new(open_loop::Config {
            class: 0,
            ..OPEN_LOOP
        });
        let link = ethernet(100, ten);
        let queues = (&queues[..], &queues[..]);
        network.host(switch, link, queues, host, ()).unwrap()
    });
    network.connect(ocs, 0, 1).unwrap();
    network.detect_loss_of_signal(ocs, WhileDown::Drop).unwrap();
    let us = |us| Time::ZERO + Duration::from_us(us);
    network.reconfigure(us(15), ocs, 0, None).unwrap();
    network.reconfigure(us(20), ocs, 0, Some(1)).unwrap();
    for (id, start) in [(0, us(0)), (1, us(200))] {
        let flow = Flow::new(hosts[1], id, 100 * PAYLOAD);
        network.start(start, hosts[0], flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    for stop in [14, 25, 199, 400] {
        run.run(us(stop), &mut ()).unwrap();
        run.each(|node| {
            let ports = node
                .ports()
                .map(|port| (port.counters(), port.queue_length()));
            let peak = node.switch().and_then(|switch| switch.buffer_watermark());
            (ports.collect::<Vec<_>>(), peak)
        });
        let switch = run.node(nodes.switches[0]).switch().unwrap();
        assert_eq!(switch.buffer_watermark(), Some(91 * PACKET), "at {stop} us");
    }
    let dropped = run.node(nodes.switches[0]).ports();
    assert_eq!(dropped.map(|port| port.counters().dropped).sum::<u64>(), 85);
}
