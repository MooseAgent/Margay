//! cables that are cut, against a list of when each is whole

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::presets::ue_1_1;
use margay::model::{
    Alpha, Buffer, CreditLimit, Device, Flow, HostId, Link, Loss, LossModel, Network, OpenLoop,
    Pfc, Queue, Random, Record, SwitchId, Xoff, open_loop,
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
    header: 64,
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
/// its first bit there to its last
#[test]
fn a_packet_needs_its_cables_whole() {
    let us = |time| Duration::from_us(time).as_ps();
    let (hop, mut hit) = (WIRE + CABLE + LATENCY, 0);
    for seed in 0..100 {
        let mut dice = Random::new(seed, 0, 7);
        let mut network = Network::new(seed);
        let switches = [(); 2].map(|()| network.switch(LATENCY));
        (network.link(switches[0], switches[1], LINK, &QUEUES)).unwrap();
        let hosts = switches.map(|switch| host(&mut network, switch));
        // cable, from, until. cable 1 is the one between the switches
        let mut cuts: Vec<(usize, u64, u64)> = Vec::new();
        for nth in 0..12 {
            let (wire, any) = (WIRE.as_ps(), dice.below(us(300)));
            let first = any / us(1) * us(1) + hop.as_ps() * dice.below(3);
            let before = first.saturating_sub(dice.below(wire));
            let mut bit = || {
                let within = dice.below(wire);
                first + [0, wire - 1, wire, within][dice.below(4) as usize]
            };
            let (from, until) = match any % 3 {
                0 if nth == 11 => (us(200) + bit() % us(100), u64::MAX),
                0 => (any, any + bit() % us(30)),
                1 => (before, bit()),
                _ => (bit(), bit()),
            };
            let which = dice.below(5) as usize;
            // the second one changes nothing
            for from in [from, from + 1] {
                let (from, until) = (Time::from_ps(from), Time::from_ps(until));
                match which {
                    0 => network.cable_down(from, (hosts[0], 0), until),
                    1 => network.cable_down(from, (switches[0], 0), until),
                    2 => network.cable_down(from, (switches[1], 1), until),
                    3 => network.switch_down(from, switches[0], until),
                    _ => network.switch_down(from, switches[1], until),
                }
                .unwrap();
            }
            let cables = [&[0][..], &[1], &[2], &[0, 1], &[1, 2]][which];
            cuts.extend(cables.iter().map(|cable| (*cable, from, until)));
        }
        let whole = |cable: usize, first: Time| {
            let (first, last) = (first.as_ps(), (first + WIRE).as_ps());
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
            if (0..3).all(|cable| whole(cable, at + hop * cable as u64)) {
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
        let gone = |record: &_| matches!(record, Record::Loss(Loss::Corrupted { .. }));
        let gone = trace.iter().filter(|(_, _, record)| gone(record)).count();
        let ports = run.nodes().flat_map(Device::ports);
        let counted: u64 = ports.map(|port| port.counters().corrupted).sum();
        assert_eq!(gone as u64, counted, "seed {seed}: {cuts:?}");
        hit += gone;
        let mut arrived = BTreeSet::new();
        for (_, _, record) in trace {
            if let Record::Transport(done) = record {
                assert_eq!(done.fct, hop * 3 - LATENCY);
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
        network.link_from(port).unwrap().loss = LossModel::LinkLayerRetry {
            chance: 1 << 31,
            turnaround,
        };
        let flow = Flow::new(hosts[1], 0, PAYLOAD);
        network.start(Time::ZERO, hosts[0], flow).unwrap();
        if let Some((from, until)) = cut {
            let [from, until] = [from, until].map(Time::from_ps);
            network.cable_down(from, port, until).unwrap();
        }
        let (inputs, nodes) = network.build().unwrap();
        let (mut run, mut trace) = (Both::with_checksum(inputs), Vec::new());
        run.run(Time::MAX, &mut trace).unwrap();
        let sender = run.node(nodes.hosts[0]).host().unwrap();
        let fct = trace.iter().find_map(|(_, _, record)| match record {
            Record::Transport(done) => Some(done.fct),
            _ => None,
        });
        (fct, sender.port(0).counters().corrupted)
    };
    let mut most = 0;
    for seed in 0..60 {
        let (whole, tries) = run(seed, None);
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
                assert_eq!(ran, (fct, tries + u64::from(is_lost)), "{from} {until}");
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
        classes: 1 << 1,
        xoff: Xoff::Bytes(xoff),
        xon_offset: xoff,
    };
    let cbfc = Some(ue_1_1::cbfc(1 << 1, 64, CreditLimit::PerClass(1_000)));
    let retry = LossModel::LinkLayerRetry {
        chance: 1,
        turnaround: CABLE * 3,
    };
    let mut hit = 0;
    for (pfc, cbfc, loss) in [
        (Some(pfc), None, LossModel::None),
        (None, cbfc, LossModel::None),
        (None, cbfc, retry),
    ] {
        for moment in 0..40 {
            let mut network = Network::new(1);
            network.buffer(Buffer {
                pfc,
                cbfc,
                alpha: Some(Alpha(1, 1)),
                ..Buffer::new(1 << 20)
            });
            let switch = network.switch(LATENCY);
            let hosts = [(); 3].map(|()| host(&mut network, switch));
            network.link_from((hosts[1], 0)).unwrap().loss = loss;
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
                .cable_down(cut, (hosts[1], 0), cut + Duration::from_us(30))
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
            assert_eq!(sender.credits_used(0, 1).unwrap_or(0), 0);
            hit += sender.port(0).counters().corrupted;
            let gone = |record: &_| matches!(record, Record::Loss(Loss::Corrupted { .. }));
            let gone = trace.iter().filter(|(_, _, record)| gone(record)).count();
            assert_eq!(gone as u64, sender.port(0).counters().corrupted);
        }
    }
    assert!((40..80).contains(&hit), "{hit}");
}
