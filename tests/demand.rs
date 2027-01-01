//! circuits that a controller gives by demand, against arithmetic done by hand

mod common;

use common::Both;
use margay::kernel::{Duration, NodeId, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::program::demand::{Config, DemandAware, NewMatching, Rack, Start, greedy};
use margay::model::{
    Device, Flow, HostId, Link, Network, OcsCounters, OpenLoop, Queue, Random, Record, Speed,
    SwitchId, WhileDown, open_loop,
};
use std::convert::Infallible;
use std::sync::Arc;

/// 800 Gb/s
const LINK: Link = ethernet(800, Duration::from_ns(10));
const LATENCY: Duration = Duration::from_ns(250);
const ROOMY: [Queue; 2] = [Queue::new(1 << 40); 2];
/// a packet of 1,000 bytes: 936 of payload
const PAYLOAD: u64 = 936;
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: PAYLOAD as u32,
    header_size: 64,
    class: 1,
    spray: false,
};
const SLOT: Duration = Duration::from_ps(10 * 1_020);
const DARK: Duration = Duration::from_us(1);
const PERIOD: Duration = Duration::from_us(2);
const DRAIN: Duration = Duration::from_ns(300);

type Program = DemandAware;
type Trace = Vec<(
    Time,
    NodeId,
    Record<open_loop::Completion, Infallible, NewMatching>,
)>;

struct Ran {
    /// flows by sender and id, with when each had arrived
    done: Vec<(u32, u32, Time)>,
    decided: Vec<(Time, Vec<Option<u32>>)>,
    counters: OcsCounters,
    /// bytes in the VOQs of rack 0 at the end
    waiting: u64,
}

/// what goes wrong, and when in ns
#[derive(Clone, Copy)]
enum Fault {
    /// what the controller sends to rack 0 is lost, or to the circuit switch
    Rack(u64, u64),
    CircuitSwitch(u64, u64),
    /// the fiber of rack 0 is cut
    Fiber(u64, u64),
}

/// racks of one host, a controller, and for `uplinks` a packet switch between the racks.
/// each flow is a rack, another, and packets, from time zero
fn run(racks: u32, drain: Duration, uplinks: Option<Link>, flows: &[(u32, u32, u64)]) -> Ran {
    run_with(racks, drain, uplinks, flows, None)
}

fn run_with(
    racks: u32,
    drain: Duration,
    uplinks: Option<Link>,
    flows: &[(u32, u32, u64)],
    fault: Option<Fault>,
) -> Ran {
    let mut network: Network<OpenLoop, (), Program> = Network::with_program(
        1,
        DemandAware::new(Config {
            controller: (SwitchId(0), 0),
            racks: Vec::new(),
            period: PERIOD,
            drain,
            voq_size: u64::MAX,
            control_class: 0,
            matching: greedy,
        }),
    );
    let ocs = network.ocs(DARK);
    network.detect_loss_of_signal(ocs, WhileDown::Hold).unwrap();
    let controller = network.switch(LATENCY);
    let core = uplinks.map(|link| (network.switch(LATENCY), link));
    let mut plan = Vec::new();
    for at in 0..racks {
        let rack = network.switch(LATENCY);
        let host = OpenLoop::new(OPEN_LOOP);
        network
            .host(rack, LINK, (&ROOMY, &ROOMY), host, ())
            .unwrap();
        network.link(controller, rack, LINK, &ROOMY).unwrap();
        let there = network.fiber(rack, ocs, LINK, &ROOMY, Duration::ZERO);
        if let Some((core, link)) = core {
            network.link(rack, core, link, &ROOMY).unwrap();
        }
        plan.push(Rack {
            switch: rack,
            control: (1, at),
            fiber: (2, there.unwrap()),
            uplink: core.map(|_| 3),
        });
        network.program_input(Time::ZERO, rack, Start).unwrap();
    }
    network.management_link(controller, ocs, LINK).unwrap();
    let at = |ns| Time::ZERO + Duration::from_ns(ns);
    let mut lost = |port, from, until| {
        (network.tx_down(at(from), port, at(until), WhileDown::Drop)).unwrap();
    };
    match fault {
        Some(Fault::Rack(from, until)) => lost((controller, 0), from, until),
        Some(Fault::CircuitSwitch(from, until)) => lost((controller, racks), from, until),
        Some(Fault::Fiber(from, until)) => {
            let port = (plan[0].switch, plan[0].fiber.0);
            network.link_down(at(from), port, at(until)).unwrap();
        }
        None => {}
    }
    // reports are there 261 ns after they leave
    let start = Time::ZERO + Duration::from_ns(300);
    network.program_input(start, controller, Start).unwrap();
    let first_rack = plan[0].switch.0 as usize;
    network.program(DemandAware::new(Config {
        controller: (controller, racks),
        racks: plan,
        period: PERIOD,
        drain,
        voq_size: u64::MAX,
        control_class: 0,
        matching: greedy,
    }));
    for (id, (from, to, packets)) in (0..).zip(flows) {
        let flow = Flow::new(HostId(*to), id, packets * PAYLOAD);
        network.start(Time::ZERO, HostId(*from), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run: Both<Device<_, _, _>> = Both::with_checksum(inputs);
    let mut trace = Trace::new();
    run.run(Time::ZERO + Duration::from_ms(1), &mut trace)
        .unwrap();
    let mut ran = Ran {
        done: Vec::new(),
        decided: Vec::new(),
        counters: run.node(nodes.ocs[0]).ocs().unwrap().counters(),
        waiting: {
            let rack = run.node(nodes.switches[first_rack]).switch().unwrap();
            rack.program().voq_lengths().unwrap().iter().sum()
        },
    };
    for (time, _, record) in trace {
        match record {
            Record::Transport(done) => ran.done.push((done.src.0, done.flow, time)),
            Record::Program(NewMatching(circuits)) => ran.decided.push((time, circuits)),
            other => assert!(ran.counters.no_circuit > 0 || fault.is_some(), "{other:?}"),
        }
    }
    ran
}

/// 500 packets from rack 0 to rack 1, which wait for a circuit. the rack reports after 2 us:
/// 96 bytes and 8 of preamble, 10 ns of cable and 250 ns of latency, so by 2,261.04 ns the
/// controller has it. it decides at 2,300, and once the racks have stopped, at 2,600, it
/// tells the circuit switch in 72 bytes: 2,610.8. light is back 1 us later, 10 ns after
/// that rack 0 sees it, and its first packet has 10.08 ns to the circuit switch, 270 from
/// there to the last switch and 20.08 to its host. the others follow back to back
#[test]
fn a_circuit_comes_when_asked_for() {
    let ran = run(4, DRAIN, None, &[(0, 1, 500)]);
    let first = Duration::from_ps(2_610_800 + 1_000_000 + 10_000 + 10_080 + 270_000 + 20_080);
    assert_eq!(ran.done, [(0, 0, Time::ZERO + first + SLOT * 499)]);
    let circuits = vec![Some(1), Some(0), None, None];
    let decided = Time::ZERO + Duration::from_ns(2_300);
    assert_eq!(ran.decided, [(decided, circuits)]);
    assert_eq!((ran.counters.packets, ran.counters.no_circuit), (500, 0));
}

/// rack 0 does not hear of its circuit, or the circuit switch not of the command. the next
/// report of rack 0 says that it has none, and the controller says all of it again with its
/// next decision, at 4,300 ns: 72 bytes, 10 ns of cable and 250 of latency later the rack
/// sends, or everything is 2 us later than without the fault. what a fiber loses that is cut
/// from 4 to 5 us is lost, and the rest crosses
#[test]
fn what_was_missed_is_said_again() {
    let run = |fault| run_with(4, DRAIN, None, &[(0, 1, 500)], Some(fault));
    let rest = SLOT * 499;
    let ran = run(Fault::Rack(2_290, 2_400));
    let first = Duration::from_ps(4_300_000 + 720 + 260_000 + 10_080 + 270_000 + 20_080);
    assert_eq!(ran.done, [(0, 0, Time::ZERO + first + rest)]);
    let ran = run(Fault::CircuitSwitch(2_590, 2_700));
    let first = Duration::from_ps(4_610_800 + 1_000_000 + 10_000 + 10_080 + 270_000 + 20_080);
    assert_eq!(ran.done, [(0, 0, Time::ZERO + first + rest)]);
    let ran = run(Fault::Fiber(4_000, 5_000));
    let counted = (ran.counters.packets, ran.counters.no_circuit, ran.waiting);
    assert_eq!(counted, (498, 2, 0));
}

/// at the first report rack 0 holds 170 packets for rack 2, and rack 3 holds 100 for rack 1:
/// two circuits. rack 0 gets another once more waits there for rack 1. nothing is lost,
/// because racks stop before the circuits move. a controller that does not wait for them
/// loses what is under way
#[test]
fn racks_stop_before_a_circuit_moves() {
    let flows = [(0, 2, 600), (0, 1, 300), (3, 1, 100)];
    let ran = run(4, DRAIN, None, &flows);
    let mut done: Vec<_> = ran.done.iter().map(|(src, id, _)| (*src, *id)).collect();
    done.sort_unstable();
    assert_eq!(done, [(0, 0), (0, 1), (3, 2)]);
    assert_eq!(ran.decided[0].1, [Some(2), Some(3), Some(0), Some(1)]);
    assert!(ran.decided.len() > 1);
    assert_eq!((ran.counters.packets, ran.counters.no_circuit), (1_000, 0));
    let hasty = run(4, Duration::ZERO, None, &flows);
    assert!(hasty.counters.no_circuit > 0);
}

/// with a packet switch at a tenth of the speed between the racks. rack 0 sends a packet
/// that way every 102 ns, from the first at 270.08 ns to the light of its circuit at
/// 3,620.8 ns: 33. rack 2 has less for rack 1 than rack 0 has, gets no circuit, and all of
/// its packets go that way
#[test]
fn what_has_no_circuit_goes_over_packet_switches() {
    let slow = Link {
        speed: Speed::gbps(80),
        ..LINK
    };
    let ran = run(3, DRAIN, Some(slow), &[(0, 1, 5_000), (2, 1, 100)]);
    assert_eq!(ran.done.len(), 2);
    assert_eq!(ran.decided.len(), 1);
    assert_eq!(
        (ran.counters.packets, ran.counters.no_circuit),
        (5_000 - 33, 0)
    );
}

/// the racks and circuits as an input-queued switch, worked out apart from margay: by rack
/// and destination, when each packet came to its rack and when it left
struct InputQueued {
    come: Vec<Vec<Vec<Time>>>,
    left: Vec<Vec<Vec<Time>>>,
    /// by rack: where its circuit leads, since when it is lit, and when its port is free
    circuits: Vec<Option<u32>>,
    lit: Vec<Time>,
    free: Vec<Time>,
}

impl InputQueued {
    /// `sends`: by rack, the flows of its host one after another, each a rack and packets
    fn new(sends: &[Vec<(usize, u64)>]) -> InputQueued {
        let racks = sends.len();
        let mut come = vec![vec![Vec::new(); racks]; racks];
        for (come, flows) in come.iter_mut().zip(sends) {
            let mut at = Time::ZERO + Duration::from_ps(270_080);
            for (to, packets) in flows {
                for _ in 0..*packets {
                    come[*to].push(at);
                    at = at + SLOT;
                }
            }
        }
        InputQueued {
            come,
            left: vec![vec![Vec::new(); racks]; racks],
            circuits: vec![None; racks],
            lit: vec![Time::ZERO; racks],
            free: vec![Time::ZERO; racks],
        }
    }

    /// what `rack` sends over its circuit before `until`
    fn send(&mut self, rack: usize, until: Time) {
        let Some(to) = self.circuits[rack] else {
            return;
        };
        let left = &mut self.left[rack][to as usize];
        while let Some(came) = self.come[rack][to as usize].get(left.len()) {
            let begins = (*came).max(self.lit[rack]).max(self.free[rack]);
            if begins >= until {
                return;
            }
            left.push(begins);
            self.free[rack] = begins + SLOT;
        }
    }

    /// bytes `rack` holds for each other at `now`
    fn held(&self, rack: usize, now: Time) -> Arc<[u64]> {
        let before = |times: &Vec<Time>| times.partition_point(|time| *time < now) as u64;
        let come = self.come[rack].iter().zip(&self.left[rack]);
        come.map(|(come, left)| 1_000 * (before(come) - before(left)))
            .collect()
    }

    /// a report, a decision 300 ns later, and what comes of it
    fn period(&mut self, report: Time) {
        let racks = 0..self.circuits.len();
        racks.clone().for_each(|rack| self.send(rack, report));
        let held: Vec<_> = racks.clone().map(|rack| self.held(rack, report)).collect();
        let chosen = greedy(&held, &self.circuits);
        let moves: Vec<usize> = racks
            .filter(|rack| chosen[*rack] != self.circuits[*rack])
            .collect();
        let decision = report + Duration::from_ns(300);
        // 64 bytes, 8 of preamble, 8 for each circuit made or ended, and 10 ns of cable
        let once = |rack: &&usize| chosen[**rack].is_none_or(|peer| **rack < peer as usize);
        let bytes = 72 + 8 * moves.iter().filter(once).count() as u64;
        let told = decision + DRAIN + Duration::from_ps(10 * bytes) + Duration::from_ns(10);
        for rack in moves {
            // told in 72 bytes, and 260 ns
            self.send(rack, decision + Duration::from_ps(260_720));
            self.lit[rack] = told + DARK + Duration::from_ns(10);
        }
        self.circuits = chosen;
    }

    /// when flows of `packets` from one rack to another have arrived, one after another
    fn ends(mut self, sends: &[Vec<(usize, u64)>]) -> Vec<Time> {
        let packets = |by: &Vec<Vec<Vec<Time>>>| by.iter().flatten().map(Vec::len).sum::<usize>();
        let mut report = Time::ZERO;
        while packets(&self.left) < packets(&self.come) {
            report = report + PERIOD;
            self.period(report);
        }
        let arrives = Duration::from_ps(10_080 + 270_000 + 20_080);
        let mut ends = Vec::new();
        for (left, flows) in self.left.iter().zip(sends) {
            let mut last = vec![0; left.len()];
            for (to, packets) in flows {
                last[*to] += *packets as usize;
                ends.push(left[*to][last[*to] - 1] + arrives);
            }
        }
        ends
    }
}

/// six racks, each with six flows to others at random. every flow ends when it does in an
/// input-queued switch that has the same matchings and the same gaps
#[test]
fn racks_and_circuits_are_an_input_queued_switch() {
    for seed in 0..20 {
        let mut random = Random::new(seed, 0, 0);
        let mut flows = Vec::new();
        let mut sends = vec![Vec::new(); 6];
        for from in 0..6u32 {
            for _ in 0..6 {
                let to = (from + 1 + random.below(5) as u32) % 6;
                let packets = 20 + random.below(400);
                flows.push((from, to, packets));
                sends[from as usize].push((to as usize, packets));
            }
        }
        let ran = run(6, DRAIN, None, &flows);
        assert_eq!(
            (ran.done.len(), ran.counters.no_circuit),
            (36, 0),
            "seed {seed}"
        );
        let mut done = ran.done;
        done.sort_unstable_by_key(|(_, id, _)| *id);
        let ends: Vec<Time> = done.iter().map(|(.., time)| *time).collect();
        assert_eq!(ends, InputQueued::new(&sends).ends(&sends), "seed {seed}");
    }
}
