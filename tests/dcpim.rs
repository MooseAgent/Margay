//! dcPIM against arithmetic, on one switch

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::dcpim_2022::{DCPIM, FABRIC};
use margay::model::{Dcpim, Flow, HostId, Link, Network, Queue, Random, Record};

const MSS: u64 = 1_460;
const HOSTS: u32 = 4;
const LINK: Link = FABRIC.host_link;

/// of a full packet, and of a packet without data
const FULL: Duration = LINK.speed.time(1_500);
const CONTROL: Duration = LINK.speed.time(40);

fn ns(ns: u64) -> Time {
    Time::ZERO + Duration::from_ns(ns)
}

/// from a host through the switch to another
fn crosses(packet: Duration) -> Duration {
    (packet + LINK.delay) * 2
}

/// flows as (start, from, to, packets), and when the ACK of each came
fn run(flows: &[(Time, u32, u32, u64)]) -> Vec<Time> {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [Queue::new(1 << 30); 7];
    for number in 0..HOSTS {
        let dcpim = Dcpim::new(DCPIM, Random::new(1, number, 0));
        (network.host(switch, LINK, (&queues, &queues), dcpim, ())).unwrap();
    }
    for (id, (at, from, to, packets)) in (0..).zip(flows) {
        let (dst, size) = (HostId(*to), packets * MSS);
        (network.start(*at, HostId(*from), Flow::new(dst, id, size))).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(ns(1_000_000_000), &mut trace).unwrap();
    assert_eq!(run.next_event(), None);
    let mut ends = vec![None; flows.len()];
    for (time, _, record) in trace {
        if let Record::Transport(done) = record {
            assert_eq!(done.fct, time - flows[done.flow as usize].0);
            assert_eq!(ends[done.flow as usize].replace(time), None);
        }
    }
    ends.into_iter().map(|end| end.expect("it ends")).collect()
}

/// up to 49 packets go at once, behind the RTS
#[test]
fn a_short_flow_does_not_wait() {
    for packets in [1, 7, 8, 49] {
        let start = ns(1_234);
        let last = start + CONTROL + FULL * (packets - 1) + crosses(FULL);
        let done = run(&[(start, 0, 1, packets)]);
        assert_eq!(done, [last + crosses(CONTROL)], "{packets} packets");
    }
}

/// the first token of a flow is sent when the matching ends in which the first round after its
/// RTS falls
fn matched(start: Time) -> Time {
    let (rts, rounds) = (
        start + crosses(CONTROL) - Time::ZERO,
        u64::from(DCPIM.rounds),
    );
    let next = rts.as_ps() / DCPIM.round_time.as_ps() + 1;
    Time::ZERO + DCPIM.round_time * (next / rounds + 1) * rounds
}

/// the ACK of a flow whose tokens are sent every `slots` packet times from `begin` on
fn after_tokens(begin: Time, packets: u64, slots: u64) -> Time {
    begin + FULL * (slots * (packets - 1)) + crosses(CONTROL) * 2 + crosses(FULL)
}

/// with as many of the four channels as it needs. each is worth 56 packets
#[test]
fn a_long_flow_waits_for_a_matching() {
    // the RTS comes in each of the four rounds of a matching, and in the next one
    for start in [0, 7_000, 15_000, 20_000, 26_000].map(ns) {
        for (packets, slots) in [(50, 4), (57, 2), (169, 1), (224, 1)] {
            let done = run(&[(start, 0, 1, packets)]);
            let end = after_tokens(matched(start), packets, slots);
            // the accept of the last round goes ahead of the first token
            assert!(
                done[0] >= end && done[0] <= end + CONTROL,
                "{packets} packets from {start:?}: {done:?}, not {end:?}"
            );
        }
    }
}

/// a sender has flows to two receivers. in the first round of a matching it grants the shorter flow
/// what it needs, two channels, and the other what is left. both RTSs come in the last round of
/// the matching before. in a later round it would choose at random
#[test]
fn a_sender_grants_the_flow_with_the_fewest_packets_left_first() {
    let start = ns(21_000);
    let flows = [(start, 0, 1, 1_000), (start, 0, 2, 100)];
    let done = run(&flows);
    let begin = matched(start);
    // it waits for a packet of the other at most
    let alone = after_tokens(begin, 100, 2);
    assert!(done[1] >= alone && done[1] < alone + FULL * 2);
    // the longer one has two of the channels the first time, and then all
    let phase = DCPIM.round_time * u64::from(DCPIM.rounds);
    let last = after_tokens(begin + phase * 4, 1_000 - 113 - 3 * 226, 1);
    assert!(done[0] >= last && done[0] < last + phase);
}
