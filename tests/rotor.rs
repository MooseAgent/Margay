//! RotorLB against arithmetic: when a packet arrives, what uniform traffic gets, and what two
//! hops add for traffic that is not

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::rotor_lb::{Config, Direct, RotorLb};
use margay::model::{
    Clock, Clocked, Flow, HostId, Link, Network, Queue, Random, Record, RotorSchedule, Speed,
};
use std::sync::Arc;

const RACKS: u32 = 8;
/// per rack, one for each uplink
const HOSTS: u32 = 2;
/// 1,500 bytes take 1.2 us
const LINK: Link = Link::new(Speed::gbps(10), Duration::from_ns(500));
const SLOT: Duration = Duration::from_us(200);
const DARK: Duration = Duration::from_us(20);
const GUARD: Duration = Duration::from_us(12);
/// 168 us at 1 packet in 2.4 us: of a host in a slot, and of a host to another
const QUOTA: u64 = 70;
const EACH: u64 = QUOTA / HOSTS as u64;

const CONFIG: Config = Config {
    mss: 1_436,
    header_size: 64,
    line_rate: LINK.speed,
    guard: GUARD,
    indirect: true,
    answer_delay: Duration::from_us(5),
    class: 1,
    control_class: 0,
};

/// all racks meet once in 7 matchings. each rotor goes through all of them, and the second is
/// half a cycle and half a slot ahead of the first, so that one of them always has light
fn rotors() -> [RotorSchedule; 2] {
    let last = RACKS - 1;
    let meets = |round: u32, rack: u32| {
        let peer = (2 * round + last - rack % last) % last;
        match (rack == last, peer == rack) {
            (true, _) => round,
            (false, true) => last,
            (false, false) => peer,
        }
    };
    let matching = |round: u32| (0..RACKS).map(|rack| Some(meets(round, rack))).collect();
    [(0, SLOT), (3, Duration::from_us(100))].map(|(ahead, first)| RotorSchedule {
        first: Time::ZERO + first,
        slot: SLOT,
        matchings: (0..last).map(|n| matching((n + ahead) % last)).collect(),
    })
}

/// when each flow `(from, to, packets)` has arrived, all started at time zero
fn run(indirect: bool, flows: &[(u32, u32, u64)]) -> Vec<Duration> {
    let done = run_by_clocks(Duration::ZERO, Duration::ZERO, indirect, flows);
    done.into_iter()
        .map(|done| done.expect("it ends"))
        .collect()
}

/// the same, or none if it has lost a packet. the clocks of the hosts are off by up to `error`, and
/// the schedule allows for `allowed`
fn run_by_clocks(
    error: Duration,
    allowed: Duration,
    indirect: bool,
    flows: &[(u32, u32, u64)],
) -> Vec<Option<Duration>> {
    let mut network = Network::with_program(1, Direct::default());
    let racks: Vec<_> = (0..RACKS).map(|_| network.switch(Duration::ZERO)).collect();
    let queues = [Queue::new(1 << 30); 2];
    for rotation in rotors() {
        let ocs = network.ocs(DARK);
        for rack in &racks {
            let fiber = network.fiber(*rack, ocs, LINK, &queues, Duration::ZERO);
            fiber.unwrap();
        }
        network.rotate(ocs, rotation).unwrap();
    }
    network.clock_error(allowed);
    let circuits = Arc::new(network.circuit_schedule());
    let config = Config { indirect, ..CONFIG };
    for number in 0..RACKS * HOSTS {
        let rack = racks[(number / HOSTS) as usize];
        let clock = Clock::within(error, &mut Random::new(1, number, 1));
        let host = RotorLb::new(config, circuits.clone(), Random::new(1, number, 0));
        let host = Clocked::new(clock, host);
        let host = network.host(rack, LINK, (&queues, &queues), host, ());
        host.unwrap();
    }
    network.program(Direct(circuits));
    for (id, (from, to, packets)) in (0..).zip(flows) {
        let (dst, size) = (HostId(*to), packets * 1_436);
        let flow = Flow::new(dst, id, size);
        network.start(Time::ZERO, HostId(*from), flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    // the rotors go on for ever
    let until = Time::ZERO + Duration::from_ms(200);
    Both::new(inputs).run(until, &mut trace).unwrap();
    let mut done = vec![None; flows.len()];
    for (at, _, record) in trace {
        match record {
            Record::Transport(arrived) => done[arrived.flow as usize] = Some(at - Time::ZERO),
            Record::Loss(_) if error > allowed => {}
            other => panic!("{other:?}"),
        }
    }
    done
}

fn latest(done: Vec<Duration>) -> Duration {
    done.into_iter().max().unwrap()
}

/// one packet waits for the next circuit that begins, and takes it if it leads there. rack 0
/// meets rack 7 in round 0, and rack `2 r` or `2 r - 7` in round `r`
#[test]
fn a_packet_waits_for_its_circuit() {
    // the first rotor has round 1 from 200 us on, dark for 20. the packet crosses the link of
    // its host, the fibers to the rotor switch and from there, and the link of the receiver
    let trip = (Duration::from_ps(1_200_000) + Duration::from_ns(500)) * 3 + Duration::from_ns(500);
    let done = run(false, &[(0, 2 * HOSTS, 1)]);
    assert_eq!(done, [Duration::from_us(220) + trip]);
    // a host of its own rack needs none
    let near = (Duration::from_ps(1_200_000) + Duration::from_ns(500)) * 2;
    assert_eq!(run(false, &[(0, 1, 1)]), [near]);
}

/// every host sends the same to every host of the other racks. each circuit is full of packets
/// for the rack that it leads to, and all are done in the cycle in which the last fit
#[test]
fn uniform_traffic_takes_one_hop() {
    let hosts = RACKS * HOSTS;
    let pairs = (0..hosts).flat_map(|from| (0..hosts).map(move |to| (from, to)));
    let apart = pairs.filter(|(from, to)| from / HOSTS != to / HOSTS);
    // two rotors: every pair of racks meets twice in a cycle of 1.4 ms
    let flows: Vec<_> = apart.map(|(from, to)| (from, to, 6 * EACH)).collect();
    for indirect in [false, true] {
        let done = latest(run(indirect, &flows));
        let cycles = (RACKS - 1) as u64;
        let most = SLOT * (3 * cycles + 1);
        assert!(done < most, "{indirect}: {done:?}, want {most:?} at most");
        assert!(done > SLOT * (3 * cycles - 1), "{indirect}: {done:?}");
    }
}

/// a rack that sends to one other has a circuit to it in one slot of 7. over two hops it uses
/// all of them, 7 times as much (Section 6 of the paper). if every rack does so, a packet of
/// two hops takes the place of two, and the part that takes one is a seventh: 4/7 of the links
#[test]
fn two_hops_carry_what_is_not_uniform() {
    let packets = 60 * QUOTA;
    let one: Vec<_> = (0..HOSTS)
        .map(|host| (host, HOSTS + host, packets))
        .collect();
    let (direct, both) = (latest(run(false, &one)), latest(run(true, &one)));
    let times = direct.as_ps() as f64 / both.as_ps() as f64;
    assert!((5.5..7.1).contains(&times), "{times} {direct:?} {both:?}");
    let all: Vec<_> = (0..RACKS * HOSTS)
        .map(|host| (host, (host + HOSTS) % (RACKS * HOSTS), packets))
        .collect();
    let (direct, both) = (latest(run(false, &all)), latest(run(true, &all)));
    let times = direct.as_ps() as f64 / both.as_ps() as f64;
    assert!((3.0..4.1).contains(&times), "{times} {direct:?} {both:?}");
}

/// a host that is ahead sends before there is light, and one that is behind sends after it, once it
/// is further behind than the guard time. where the schedule allows for that nothing is lost
#[test]
fn hosts_whose_clocks_are_off_need_a_schedule_that_allows_for_it() {
    let hosts = RACKS * HOSTS;
    let pairs = (0..hosts).flat_map(|from| (0..hosts).map(move |to| (from, to)));
    let apart = pairs.filter(|(from, to)| from / HOSTS != to / HOSTS);
    let flows: Vec<_> = apart.map(|(from, to)| (from, to, 2 * EACH)).collect();
    let error = GUARD + Duration::from_us(3);
    let lost = |done: Vec<Option<Duration>>| done.iter().filter(|done| done.is_none()).count();
    assert_ne!(lost(run_by_clocks(error, Duration::ZERO, true, &flows)), 0);
    assert_eq!(lost(run_by_clocks(error, error, true, &flows)), 0);
}
