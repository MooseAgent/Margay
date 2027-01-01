//! NegotiaToR: ToRs agree on who sends to whom, and nothing collides

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::Negotiator;
use margay::model::negotiator::{Completion, Config, Fabric};
use margay::model::presets::negotiator_2024::{LINK, PARALLEL, THIN_CLOS, without_piggybacking};
use margay::model::{Device, Flow, HostId, NodeMap, Random, Record};

type Tors = Both<Device<Negotiator>>;

/// `flows`: start in ns, from, to, bytes
fn run(
    config: Config,
    seed: u64,
    flows: &[(u64, u32, u32, u64)],
) -> (Tors, NodeMap, Vec<Completion>) {
    let mut network = Negotiator::network(config, LINK, seed).unwrap();
    for (id, &(at, from, to, size)) in (0..).zip(flows) {
        let flow = Flow::new(HostId(to), id, size);
        let start = Time::ZERO + Duration::from_ns(at);
        network.start(start, HostId(from), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let mut done: Vec<Completion> = (trace.into_iter())
        .filter_map(|(.., record)| match record {
            Record::Transport(done) => Some(done),
            Record::Loss(loss) => panic!("{loss:?}"),
            _ => None,
        })
        .collect();
    done.sort_by_key(|done| done.flow);
    (run, nodes, done)
}

/// 8 ToRs with 2 uplinks
const SMALL: Config = {
    let mut config = PARALLEL;
    (config.tors, config.uplinks) = (8, 2);
    config.predefined.slots = 4;
    config
};
const SMALL_CLOS: Config = Config {
    fabric: Fabric::ThinClos(4),
    ..SMALL
};
/// from ToR to ToR
const WAY: Duration = Duration::from_us(2);
const SLOT: Duration = Duration::from_ns(60);
const GUARD: Duration = Duration::from_ns(10);
/// of a byte at 100 Gb/s
const BYTE: Duration = Duration::from_ps(80);

/// ToR 0 meets ToR 5 in slot 2, at its uplink 0. a flow that starts before goes in that slot, and
/// one that starts as it begins waits for the next epoch
#[test]
fn a_short_flow_goes_in_the_slot_of_its_pair() {
    let slot = SLOT * 2 + GUARD;
    let wire = BYTE * (30 + 500) + WAY;
    let (_, _, done) = run(SMALL, 1, &[(100, 0, 5, 500)]);
    assert_eq!(done[0].fct, slot - Duration::from_ns(100) + wire);
    let (_, _, done) = run(SMALL, 1, &[(130, 0, 5, 500)]);
    assert_eq!(done[0].fct, SMALL.epoch() + wire);
}

/// the first 595 bytes go in the slot of the pair, with a request. in the next epoch ToR 5 grants
/// both uplinks, and in the one after it ToR 0 sends a packet from both in each slot. on thin-clos
/// one uplink leads to ToR 5
#[test]
fn a_long_flow_waits_two_epochs() {
    let phase = SMALL.epoch() * 2 + SLOT * 4;
    // the pair has had 3 slots before
    let packets = |bytes: u64| (bytes - 3 * 595).div_ceil(1_115);
    let last = |bytes: u64| (bytes - 3 * 595) % 1_115;
    let end = |slots: u64, bytes: u64| {
        phase + Duration::from_ns(90) * (slots - 1) + BYTE * (10 + last(bytes)) + WAY
    };
    let (_, _, done) = run(SMALL, 1, &[(0, 0, 5, 49_000)]);
    assert_eq!(packets(49_000), 43);
    assert_eq!(done[0].fct, end(22, 49_000));
    let (_, _, done) = run(SMALL_CLOS, 1, &[(0, 0, 5, 30_000)]);
    assert_eq!(packets(30_000), 26);
    assert_eq!(done[0].fct, end(26, 30_000));
}

/// a flow below the threshold never requests: three slots of its pair carry it
#[test]
fn a_flow_below_the_threshold_needs_no_match() {
    let (tors, nodes, done) = run(SMALL, 1, &[(0, 0, 5, 1_785)]);
    let last = SMALL.epoch() * 2 + SLOT * 2 + GUARD + BYTE * (30 + 595) + WAY;
    assert_eq!(done[0].fct, last);
    let tor = tors.node(nodes.hosts[0]).host().unwrap().transport();
    assert_eq!(tor.matches(), 0);
}

/// the first 10 kB of a flow go before the rest of another that has waited for longer
#[test]
fn short_flows_go_first() {
    let flows = [(0, 0, 5, 3_000_000), (20_000, 0, 5, 9_000)];
    let (_, _, done) = run(SMALL, 1, &flows);
    let one_queue = Config {
        demotion_thresholds: &[],
        ..SMALL
    };
    let (_, _, fifo) = run(one_queue, 1, &flows);
    assert!(done[1].fct < SMALL.epoch() * 2 + WAY, "{:?}", done[1]);
    assert!(fifo[1].fct > SMALL.epoch() * 40, "{:?}", fifo[1]);
    // and both together take as long
    let end = |done: &[Completion]| done[0].fct;
    assert!(end(&done) < end(&fifo) + SMALL.epoch() * 2);
}

/// random flows between all ToRs of either fabric arrive once. an AWGR has no buffer, so no two
/// ToRs send to the same port at a time
#[test]
fn random_flows_never_collide() {
    let mut random = Random::new(5, 0, 0);
    for (seed, config) in (0..).zip([
        SMALL,
        SMALL_CLOS,
        without_piggybacking(SMALL),
        without_piggybacking(SMALL_CLOS),
        PARALLEL,
        THIN_CLOS,
    ]) {
        let mut flows = Vec::new();
        for _ in 0..600 {
            let mut below = |n: u32| random.below(n.into()) as u32;
            let from = below(config.tors);
            let to = (from + 1 + below(config.tors - 1)) % config.tors;
            let size = 1 + (below(1 << 20) >> below(20));
            flows.push((below(40_000).into(), from, to, u64::from(size)));
        }
        flows.sort_by_key(|flow| flow.0);
        let (tors, nodes, done) = run(config, seed, &flows);
        assert_eq!(done.len(), flows.len(), "{config:?}");
        let sent: u64 = flows.iter().map(|flow| flow.3).sum();
        let tor = |host| tors.node(host).host().unwrap().transport();
        let received: u64 = nodes.hosts.iter().map(|host| tor(*host).received()).sum();
        assert_eq!(received, sent);
    }
}
