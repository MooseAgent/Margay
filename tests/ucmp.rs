//! UCMP: its paths against a search over time, and what ToRs make of them

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::open_loop::Header;
use margay::model::program::ucmp::{Config, Paths, Step, Ucmp};
use margay::model::{
    Clock, Clocked, Flow, HostId, Link, Loss, LossReason, Network, OpenLoop, Queue, Random, Record,
    RotorSchedule, Speed, SwitchId, open_loop,
};
use std::collections::BTreeSet;
use std::sync::Arc;

/// of a byte at 100 Gb/s
const BYTE: Duration = Duration::from_ps(80);
const SPEED: Speed = Speed::per_byte(BYTE);
const FIBER: Link = Link::new(SPEED, Duration::from_ns(250));
const HOST: Link = Link::new(SPEED, Duration::from_ns(10));
const SLOT: Duration = Duration::from_us(10);
const DARK: Duration = Duration::from_ns(100);
const GUARD: Duration = Duration::from_ns(250);
const PACKET: u32 = 1_000;
/// by then all is done. rotor switches never are
const END: Time = Time::from_ps(2_000_000_000);
const QUEUE: [Queue; 1] = [Queue::new(1 << 30)];

type Bytes = fn(&Header) -> u64;
type Program = Ucmp<Bytes>;

/// ToRs with a host each at port `rotors`, and by rotor switch its matchings
struct Rotors {
    network: Network<OpenLoop, (), Program>,
    matchings: Vec<Vec<Vec<Option<u32>>>>,
}

fn config(alpha: f64, bytes: Bytes) -> Config<Bytes> {
    Config {
        paths: Arc::new(Paths::default()),
        alpha,
        guard: GUARD,
        bytes,
    }
}

fn rotors(tors: u32, rotors: u32, seed: u64, config: Config<Bytes>) -> Rotors {
    let mut network = Network::with_program(seed, Ucmp::new(config));
    let all = RotorSchedule::disjoint_matchings(tors, &mut Random::new(seed, 0, 0));
    let matchings: Vec<_> = all
        .chunks((tors / rotors) as usize)
        .map(<[_]>::to_vec)
        .collect();
    let tors: Vec<SwitchId> = (0..tors).map(|_| network.switch(Duration::ZERO)).collect();
    for matchings in &matchings {
        let ocs = network.ocs(DARK);
        for tor in &tors {
            network
                .fiber(*tor, ocs, FIBER, &QUEUE, Duration::ZERO)
                .unwrap();
        }
        let rotation = RotorSchedule {
            first: Time::ZERO + SLOT,
            slot: SLOT,
            matchings: matchings.clone(),
        };
        network.rotate(ocs, rotation).unwrap();
    }
    let open_loop = open_loop::Config {
        mss: PACKET - 64,
        header_size: 64,
        class: 0,
        spray: true,
    };
    for tor in tors {
        let host = OpenLoop::new(open_loop);
        network.host(tor, HOST, (&QUEUE, &QUEUE), host, ()).unwrap();
    }
    Rotors { network, matchings }
}

impl Rotors {
    fn paths(&self) -> Paths {
        Paths::new(&self.network.circuit_schedule()).unwrap()
    }

    fn slots(&self) -> u32 {
        self.matchings[0].len() as u32
    }

    /// where a circuit of `tor` leads in `slot`
    fn peer(&self, tor: u32, rotor: u32, slot: u32) -> Option<u32> {
        self.matchings[rotor as usize][(slot % self.slots()) as usize][tor as usize]
    }

    /// where `path` leads that begins at `from` in `slot`
    fn follow(&self, from: u32, slot: u32, path: &[Step]) -> u32 {
        assert!(path.windows(2).all(|pair| pair[0].wait <= pair[1].wait));
        path.iter().fold(from, |at, step| {
            (self.peer(at, step.port, slot + step.wait)).expect("a circuit")
        })
    }
}

/// from each ToR in each slot, by number of hops: the earliest slot in which so many hops can end
/// at each ToR, and over how many last circuits. a search forward in time, where `Paths` goes
/// back from the destination
#[test]
fn a_group_has_the_earliest_path_for_each_number_of_hops() {
    for (tors, count, seed) in [(6, 2, 1), (8, 2, 2), (12, 3, 3), (15, 3, 4), (16, 4, 5)] {
        let rotors = rotors(tors, count, seed, config(0.5, |_| 0));
        let paths = rotors.paths();
        let slots = rotors.slots();
        assert_eq!(paths.slots(), slots);
        for (slot, from) in (0..slots).flat_map(|slot| (0..tors).map(move |from| (slot, from))) {
            let mut found = vec![Vec::new(); tors as usize];
            let mut least = vec![u32::MAX; tors as usize];
            let mut earliest = vec![None; tors as usize];
            earliest[from as usize] = Some(0);
            for hops in 1..=tors as usize {
                let mut next = vec![(u32::MAX, 0); tors as usize];
                for (at, since) in (0..).zip(&earliest) {
                    let Some(since) = *since else { continue };
                    for wait in since..slots {
                        for rotor in 0..count {
                            // to be at the start again gains nothing
                            let peer = rotors.peer(at, rotor, slot + wait);
                            let Some(to) = peer.filter(|to| *to != from) else {
                                continue;
                            };
                            let (least, ties) = &mut next[to as usize];
                            if wait < *least {
                                (*least, *ties) = (wait, 0);
                            }
                            *ties += u32::from(wait == *least);
                        }
                    }
                }
                for (to, (wait, ties)) in next.iter().enumerate() {
                    if *wait < least[to] {
                        least[to] = *wait;
                        found[to].push((hops, *wait, *ties));
                    }
                }
                earliest = (next.iter())
                    .map(|(wait, _)| (*wait < u32::MAX).then_some(*wait))
                    .collect();
            }
            for to in (0..tors).filter(|to| *to != from) {
                let mut group = Vec::new();
                for path in paths.group(slot, SwitchId(from), SwitchId(to)) {
                    assert_eq!(rotors.follow(from, slot, path), to);
                    let kind = (path.len(), path[path.len() - 1].wait);
                    match group.last_mut() {
                        Some((hops, wait, ties)) if (*hops, *wait) == kind => *ties += 1,
                        _ => group.push((kind.0, kind.1, 1)),
                    }
                }
                group.reverse();
                assert_eq!(
                    group, found[to as usize],
                    "{from} to {to} in {slot} of {tors}"
                );
            }
        }
    }
}

/// breadth first over the circuits of a slot
#[test]
fn a_shortest_path_is_as_short_as_the_circuits_of_its_slot_allow() {
    let (tors, count) = (20, 4);
    let rotors = rotors(tors, count, 7, config(0.5, |_| 0));
    let circuits = rotors.network.circuit_schedule();
    let paths = Paths::shortest(&circuits, &mut Random::new(1, 0, 0)).unwrap();
    for (slot, from) in (0..rotors.slots()).flat_map(|slot| (0..tors).map(move |tor| (slot, tor))) {
        let mut reached = BTreeSet::from([from]);
        for hops in 1.. {
            let next: BTreeSet<u32> = (reached.iter())
                .flat_map(|at| (0..count).filter_map(|rotor| rotors.peer(*at, rotor, slot)))
                .filter(|to| !reached.contains(to))
                .collect();
            if next.is_empty() {
                break;
            }
            for to in &next {
                let group: Vec<_> = paths.group(slot, SwitchId(from), SwitchId(*to)).collect();
                assert_eq!(group.len(), 1);
                assert_eq!(group[0].len(), hops);
                assert!(group[0].iter().all(|step| step.wait == 0));
                assert_eq!(rotors.follow(from, slot, group[0]), *to);
            }
            reached.extend(next);
        }
    }
}

/// when the last bit of a packet arrives that comes to ToR `from` at `now`, by `path` from `slot`
fn arrival(mut now: Time, slot: u32, path: &[Step]) -> Time {
    let wire = BYTE * u64::from(PACKET);
    for step in path {
        let slot = u64::from(slot + step.wait);
        let lit = match slot {
            0 => Time::ZERO,
            _ => Time::ZERO + SLOT * slot + DARK,
        };
        now = now.max(lit) + wire + FIBER.delay * 2;
    }
    now + wire + HOST.delay
}

/// one packet at a time, from every ToR to every other in every slot. it takes the path of the
/// least cost: the earliest one if hops cost nothing, a direct circuit if they cost much
#[test]
fn a_packet_takes_the_path_of_the_least_cost() {
    let (tors, count) = (9, 3);
    for (alpha, bytes) in [(0.0, 0u64), (0.5, 400_000), (0.5, 40_000_000)] {
        let count_bytes: Bytes = match bytes {
            0 => |_| 0,
            400_000 => |_| 400_000,
            _ => |_| 40_000_000,
        };
        let hop = alpha * (BYTE * bytes).as_ps() as f64;
        for (from, to) in (0..tors * tors).map(|pair| (pair / tors, pair % tors)) {
            if from == to {
                continue;
            }
            let mut config = config(alpha, count_bytes);
            let mut rotors = rotors(tors, count, 11, config.clone());
            let paths = rotors.paths();
            config.paths = Arc::new(paths.clone());
            rotors.network.program(Ucmp::new(config));
            let slots = rotors.slots();
            // the one before has arrived
            let starts: Vec<Time> = (0..u64::from(slots))
                .map(|slot| Time::ZERO + SLOT * (slot + 2 * slot * u64::from(slots)))
                .map(|slot| slot + Duration::from_us(1))
                .collect();
            for (slot, at) in (0..).zip(&starts) {
                let flow = Flow::new(HostId(to), slot, u64::from(PACKET) - 64);
                rotors.network.start(*at, HostId(from), flow).unwrap();
            }
            let (inputs, _) = rotors.network.build().unwrap();
            let mut run = Both::with_checksum(inputs);
            let mut trace = Vec::new();
            run.run(END, &mut trace).unwrap();
            let done = trace.iter().map(|(time, _, record)| match record {
                Record::Transport(done) => (done.flow, *time),
                other => panic!("{other:?}"),
            });
            let mut done: Vec<_> = done.collect();
            done.sort_unstable();
            for ((flow, time), at) in done.into_iter().zip(&starts) {
                let comes = *at + BYTE * u64::from(PACKET) + HOST.delay;
                let group = paths.group(flow, SwitchId(from), SwitchId(to));
                let cost = |path: &&[Step]| {
                    let slots = f64::from(path[path.len() - 1].wait);
                    slots * SLOT.as_ps() as f64 + path.len() as f64 * hop
                };
                // of equals any
                let group: Vec<&[Step]> = group.collect();
                let least = group.iter().map(cost).fold(f64::INFINITY, f64::min);
                let mut best = group.iter().filter(|path| cost(path) == least);
                assert!(
                    best.any(|path| arrival(comes, flow + 2 * flow * slots, path) == time),
                    "{from} to {to} in {flow} with {bytes}: {time:?}"
                );
            }
        }
    }
}

/// a burst for one ToR that waits for its circuit: one slot has room for so many packets, and the
/// rest goes another way
#[test]
fn a_circuit_takes_what_fits_its_slot() {
    let (tors, count) = (8, 2);
    let mut config = config(1.0, |_| 1 << 30);
    let mut rotors = rotors(tors, count, 3, config.clone());
    let slots = rotors.slots();
    let direct = |slot: u32| (0..count).find_map(|r| rotors.peer(0, r, slot));
    // the circuit that ToR 0 has last
    let to = direct(slots - 1).unwrap();
    config.paths = Arc::new(rotors.paths());
    rotors.network.program(Ucmp::new(config));
    let fits = (SLOT.as_ps() - DARK.as_ps() - GUARD.as_ps()) / (BYTE.as_ps() * 1_000);
    let packets = fits + 20;
    let flow = Flow::new(HostId(to), 0, packets * 936);
    rotors.network.start(Time::ZERO, HostId(0), flow).unwrap();
    let (inputs, nodes) = rotors.network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(END, &mut trace).unwrap();
    assert!(
        matches!(trace[..], [(_, _, Record::Transport(_))]),
        "{trace:?}"
    );
    let tor = run.node(nodes.switches[0]).switch().unwrap();
    let counts = tor.program().counters();
    assert_eq!((counts.routed, counts.diverted), (packets, 20));
}

/// flows between all ToRs, more than the circuits carry at times. a packet arrives or is dropped
/// where there is no room for it, and none meets a circuit that is dark
#[test]
fn random_flows_arrive_or_find_no_room() {
    let mut random = Random::new(9, 0, 0);
    let mut lost = 0;
    for (tors, count, most) in [
        (6, 2, 20_000),
        (12, 3, 40_000),
        (12, 3, 400_000),
        (16, 4, 1_000),
    ] {
        let mut config = config(0.5, |_| 200_000);
        let mut rotors = rotors(tors, count, most, config.clone());
        config.paths = Arc::new(rotors.paths());
        rotors.network.program(Ucmp::new(config));
        let mut flows = Vec::new();
        for _ in 0..300 {
            let mut below = |n: u64| random.below(n);
            let from = below(tors.into()) as u32;
            let to = (from + 1 + below(u64::from(tors) - 1) as u32) % tors;
            flows.push((below(200_000), from, to, 1 + below(most)));
        }
        flows.sort_unstable();
        let sent: u64 = flows.iter().map(|flow| flow.3.div_ceil(936)).sum();
        for (id, &(at, from, to, size)) in (0..).zip(&flows) {
            let flow = Flow::new(HostId(to), id, size);
            let at = Time::ZERO + Duration::from_ns(at);
            rotors.network.start(at, HostId(from), flow).unwrap();
        }
        let (inputs, nodes) = rotors.network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(END, &mut trace).unwrap();
        let (mut arrived, mut dropped) = (0, 0);
        for (.., record) in &trace {
            match record {
                Record::Transport(done) => arrived += done.size.div_ceil(936),
                Record::Loss(Loss {
                    reason: LossReason::QueueFull | LossReason::Program,
                    ..
                }) => dropped += 1,
                other => panic!("{other:?}"),
            }
        }
        for (id, (_, from, to, _)) in (0..).zip(&flows) {
            let host = run.node(nodes.hosts[*to as usize]).host().unwrap();
            let received = host.transport().received(HostId(*from), id);
            arrived += received.map_or(0, |received| received.packets);
        }
        assert_eq!(arrived + dropped, sent);
        lost += dropped;
    }
    assert!(lost > 0);
}

/// 2 ToRs, and by rotor switch in which slots it joins them, over and over. `packets` go at `at`
/// from the one, whose clock is `clock`, in a network that allows for `error`. returns when they had
/// all arrived, and how many were lost
fn between_two(
    rotors: &[&[bool]],
    (fiber, queue): (Link, u64),
    (clock, error): (Clock, Duration),
    (at, packets): (Duration, u64),
) -> (Option<Duration>, usize) {
    let mut config = config(0.0, |_| 0);
    let program = |config: &Config<Bytes>| Clocked::new(clock, Ucmp::new(config.clone()));
    let mut network = Network::with_program(1, program(&config));
    network.clock_error(error);
    let all: Vec<_> = rotors.iter().map(|_| network.ocs(DARK)).collect();
    for _ in 0..2 {
        let tor = network.switch(Duration::ZERO);
        for ocs in &all {
            let queues = [Queue::new(queue)];
            (network.fiber(tor, *ocs, fiber, &queues, Duration::ZERO)).unwrap();
        }
        let transport = OpenLoop::new(open_loop::Config {
            mss: PACKET - 64,
            header_size: 64,
            class: 0,
            spray: false,
        });
        (network.host(tor, HOST, (&QUEUE, &QUEUE), transport, ())).unwrap();
    }
    for (ocs, joined) in all.iter().zip(rotors) {
        let peers = |joined: &bool| [1, 0].map(|peer| joined.then_some(peer)).to_vec();
        let rotation = RotorSchedule {
            first: Time::ZERO + SLOT,
            slot: SLOT,
            matchings: joined.iter().map(peers).collect(),
        };
        network.rotate(*ocs, rotation).unwrap();
    }
    config.paths = Arc::new(Paths::new(&network.circuit_schedule()).unwrap());
    network.program(program(&config));
    let flow = Flow::new(HostId(1), 0, packets * u64::from(PACKET - 64));
    network.start(Time::ZERO + at, HostId(0), flow).unwrap();
    let mut run = Both::with_checksum(network.build().unwrap().0);
    let mut trace = Vec::new();
    run.run(END, &mut trace).unwrap();
    let is_done = |record: &Record<_>| matches!(record, Record::Transport(_));
    let done = trace.iter().find(|(.., record)| is_done(record));
    let lost = trace.iter().filter(|(.., record)| !is_done(record)).count();
    (done.map(|(time, ..)| *time - Time::ZERO), lost)
}

/// a packet that comes near the end of a slot goes in it if its last bit is at the rotor switch by
/// then, the preamble counted and by a clock that may be behind. else it waits
#[test]
fn a_packet_leaves_in_a_slot_or_waits_for_the_next() {
    let ethernet = Link {
        preamble: 8,
        ifg: 12,
        ..FIBER
    };
    let us = Duration::from_us(1);
    let to_tor = HOST.serialization(PACKET) + HOST.delay;
    for fiber in [FIBER, ethernet] {
        for (clock, error) in [
            (Clock::default(), Duration::ZERO),
            (Clock::behind(us), us),
            (Clock::ahead(us), us),
        ] {
            // when a packet has to be at its ToR to go at once
            let takes = fiber.serialization(PACKET) + fiber.delay;
            let last = clock_reads(&clock, SLOT - takes - error);
            let mut waited = [0; 2];
            for early in (0..40).map(|step| Duration::from_ps(step * 90)) {
                for (at, waits) in [
                    (last - early, false),
                    (last + early, early > Duration::ZERO),
                ] {
                    let at_once = at + takes + fiber.delay + to_tor;
                    let light = clock_reads(&clock, SLOT * 2 + DARK + error);
                    let want = match waits {
                        true => light + takes + fiber.delay + to_tor,
                        false => at_once,
                    };
                    let case = (at - to_tor, 1);
                    let got =
                        between_two(&[&[true, false]], (fiber, 1 << 30), (clock, error), case);
                    assert_eq!(got, (Some(want), 0), "{clock:?} {at:?}");
                    waited[usize::from(waits)] += 1;
                }
            }
            assert!(waited.iter().all(|count| *count > 30), "{waited:?}");
        }
    }
}

/// the time of the run at which `clock`, which has no drift, shows `reading`
fn clock_reads(clock: &Clock, reading: Duration) -> Duration {
    let at = |offset: i64| Time::from_ps(reading.as_ps().wrapping_add_signed(offset));
    let shows = |offset: &i64| clock.read(at(*offset)) == Time::ZERO + reading;
    let offset = [0, 1_000_000, -1_000_000].into_iter().find(shows);
    at(offset.unwrap()) - Time::ZERO
}

/// packets that wait for their circuits, where the queue at each of 2 rotor switches has room for one.
/// the third waits for a slot more
#[test]
fn a_packet_goes_to_no_queue_that_would_drop_it() {
    let always = [true, true];
    // circuits are not used within 1 us of their start
    let us = Duration::from_us(1);
    for (packets, slots) in [(1, 1), (2, 1), (3, 2), (4, 2)] {
        let allows = (Clock::default(), us);
        let got = between_two(&[&always, &always], (FIBER, 1_000), allows, (SLOT, packets));
        // the last 2 come to their host one after the other
        let last = HOST.interval(PACKET) * (2 - packets % 2);
        let way = FIBER.serialization(PACKET) + FIBER.delay * 2 + last + HOST.delay;
        let want = SLOT * slots + DARK + us + way;
        assert_eq!(got, (Some(want), 0), "{packets} packets");
    }
}
