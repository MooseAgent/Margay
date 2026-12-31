//! findings of the reviews of 0.0.22 and 0.0.23, each as the result that it should be

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::ieee_802_3dj_2026::ethernet;
use margay::model::program::infiniflow::{self, InfiniFlow};
use margay::model::program::ucmp::{self, Paths, Ucmp};
use margay::model::{
    Asic, Buffer, Cbfc, Clock, Clocked, CreditLimit, Descriptor, Events, Flow, Hop, HostId, Link,
    Loss, Network, OpenLoop, Program, Queue, Record, RotorSchedule, Speed, open_loop,
};
use std::convert::Infallible;
use std::sync::Arc;

const NS: fn(u64) -> Duration = Duration::from_ns;
const US: fn(u64) -> Duration = Duration::from_us;
const ROOMY: [Queue; 3] = [Queue::new(1 << 30); 3];
const PLAIN: open_loop::Config = open_loop::Config {
    mss: 936,
    header: 64,
    class: 0,
    spray: false,
};

fn whole(trace: &[(Time, margay::kernel::NodeId, Record<open_loop::Completion>)]) -> Vec<Time> {
    let done = |(time, _, record): &(Time, _, Record<_>)| {
        matches!(record, Record::Transport(_)).then_some(*time)
    };
    trace.iter().filter_map(done).collect()
}

#[test]
fn infiniflow_does_not_stall_by_a_clock() {
    let link = Link::new(Speed::gbps(100), US(1));
    let inside = Link::new(Speed::per_byte(Duration::from_ps(1)), US(1));
    let mut ends = Vec::new();
    for clock in [Clock::default(), Clock::ahead(US(1)), Clock::behind(US(1))] {
        let config = infiniflow::Config {
            channels: 8,
            buffer: 10 * 1_048,
            qmin: 3 * 1_048,
            qmax: 6 * 1_048,
            priority_class: 1,
            update_size: 30,
        };
        let mut network = Network::with_program(1, Clocked::new(clock, InfiniFlow::new(config)));
        let switch = network.switch(Duration::ZERO);
        let hosts = [(); 2].map(|_| {
            let nic = network.switch(Duration::ZERO);
            network.link(switch, nic, link, &ROOMY).unwrap();
            let config = open_loop::Config {
                mss: 1_000,
                header: 48,
                class: 2,
                spray: false,
            };
            let sender = OpenLoop::new(config);
            network
                .host(nic, inside, (&ROOMY, &ROOMY), sender, ())
                .unwrap()
        });
        network
            .start(Time::ZERO, hosts[0], Flow::new(hosts[1], 0, 5_000))
            .unwrap();
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(Time::ZERO + US(100), &mut trace).unwrap();
        ends.push(whole(&trace));
    }
    println!("{ends:?}");
    assert_eq!(ends[0].len(), 1);
    assert_eq!(ends[1], ends[0]);
    assert_eq!(ends[2], ends[0]);
}

type Bytes = fn(&open_loop::Header) -> u64;

/// 2 ToRs that a circuit joins in every second slot of 10 us, the first of them from the start. dark
/// for 100 ns. arrival times, and packets that met no circuit
fn rotor(clock: Clock, error: Duration, at: Duration, fiber: Link) -> (Vec<Time>, u64) {
    let link = Link::new(Speed::gbps(100), NS(10));
    let bytes: Bytes = |_| 0;
    let mut config = ucmp::Config {
        paths: Arc::default(),
        alpha: 0.,
        guard: fiber.delay,
        bytes,
    };
    let program = |config: &ucmp::Config<Bytes>| Clocked::new(clock, Ucmp::new(config.clone()));
    let mut network = Network::with_program(1, program(&config));
    let ocs = network.ocs(NS(100));
    for _ in 0..2 {
        let tor = network.switch(Duration::ZERO);
        network
            .fiber(tor, ocs, fiber, &ROOMY, Duration::ZERO)
            .unwrap();
        network
            .host(tor, link, (&ROOMY, &ROOMY), OpenLoop::new(PLAIN), ())
            .unwrap();
    }
    let matchings = vec![vec![Some(1), Some(0)], vec![None, None]];
    let first = Time::ZERO + US(10);
    network
        .rotate(
            ocs,
            RotorSchedule {
                first,
                slot: US(10),
                matchings,
            },
        )
        .unwrap();
    network.clock_error(error);
    config.paths = Arc::new(Paths::new(&network.circuit_schedule()).unwrap());
    network.program(program(&config));
    network
        .start(Time::ZERO + at, HostId(0), Flow::new(HostId(1), 0, 936))
        .unwrap();
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::ZERO + US(40), &mut trace).unwrap();
    let lost = run.node(nodes.ocs[0]).ocs().unwrap().counters().no_circuit;
    (whole(&trace), lost)
}

#[test]
fn ucmp_allows_for_the_error_of_clocks_at_the_end_of_a_slot() {
    let fiber = Link::new(Speed::gbps(100), NS(250));
    for (clock, error) in [
        (Clock::default(), Duration::ZERO),
        (Clock::behind(US(1)), US(1)),
        (Clock::ahead(US(1)), US(1)),
    ] {
        // every time from well within the first slot to its end
        for at in (8_000..9_900).step_by(20) {
            let (ends, lost) = rotor(clock, error, NS(at), fiber);
            assert_eq!((ends.len(), lost), (1, 0), "{clock:?} {at} ns");
        }
    }
}

#[test]
fn ucmp_leaves_time_for_the_preamble() {
    let fiber = Link {
        preamble: 8,
        ifg: 12,
        ..Link::new(Speed::gbps(100), NS(250))
    };
    for at in (9_570_000..9_582_000).step_by(160) {
        let (ends, lost) = rotor(
            Clock::default(),
            Duration::ZERO,
            Duration::from_ps(at),
            fiber,
        );
        assert_eq!((ends.len(), lost), (1, 0), "{at} ps");
    }
}

#[test]
fn ucmp_sends_nothing_to_a_queue_without_room() {
    let link = Link::new(Speed::gbps(100), NS(10));
    let fiber = Link::new(Speed::gbps(100), NS(250));
    let bytes: Bytes = |_| 0;
    let mut config = ucmp::Config {
        paths: Arc::default(),
        alpha: 0.,
        guard: NS(250),
        bytes,
    };
    let mut network = Network::with_program(1, Ucmp::new(config.clone()));
    let rotors = [(); 2].map(|_| network.ocs(US(1)));
    for _ in 0..2 {
        let tor = network.switch(Duration::ZERO);
        for ocs in rotors {
            network
                .fiber(tor, ocs, fiber, &[Queue::new(1_000)], Duration::ZERO)
                .unwrap();
        }
        network
            .host(tor, link, (&ROOMY, &ROOMY), OpenLoop::new(PLAIN), ())
            .unwrap();
    }
    for ocs in rotors {
        let matchings = vec![vec![Some(1), Some(0)]; 2];
        let first = Time::ZERO + US(10);
        network
            .rotate(
                ocs,
                RotorSchedule {
                    first,
                    slot: US(10),
                    matchings,
                },
            )
            .unwrap();
    }
    config.paths = Arc::new(Paths::new(&network.circuit_schedule()).unwrap());
    network.program(Ucmp::new(config));
    let flow = Flow::new(HostId(1), 0, 3 * 936);
    network.start(Time::ZERO + US(10), HostId(0), flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::ZERO + US(60), &mut trace).unwrap();
    println!("{trace:?}");
    assert_eq!(whole(&trace).len(), 1);
}

/// drops the first packet or holds it back, and doubles the second
#[derive(Clone, Default)]
struct Twice {
    seen: u32,
    drops: bool,
    held: Option<Descriptor>,
}

impl Program<open_loop::Header> for Twice {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();
    const EVENTS: Events = Events::NONE.ingress();

    fn ingress<X: Asic<open_loop::Header, Self>>(
        &mut self,
        _: u32,
        packet: Descriptor,
        asic: &mut X,
    ) {
        self.seen += 1;
        if self.seen == 1 {
            match self.drops {
                true => asic.drop(packet),
                false => self.held = Some(packet),
            }
            return;
        }
        let copy = asic.replicate(&packet);
        asic.forward(packet);
        asic.forward(copy);
        if let Some(first) = self.held.take() {
            asic.forward(first);
        }
    }
}

#[test]
fn open_loop_counts_no_packet_twice() {
    for drops in [true, false] {
        let mut network = Network::with_program(
            1,
            Twice {
                drops,
                ..Twice::default()
            },
        );
        let switch = network.switch(Duration::ZERO);
        let link = Link::new(Speed::gbps(100), NS(10));
        for _ in 0..2 {
            let sender = OpenLoop::new(PLAIN);
            network
                .host(switch, link, (&ROOMY, &ROOMY), sender, ())
                .unwrap();
        }
        network
            .start(Time::ZERO, HostId(0), Flow::new(HostId(1), 0, 2 * 936))
            .unwrap();
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        // 2 packets to the switch, and 2 or 3 from there, of 80 ns each, over 10 ns twice
        let want = match drops {
            true => vec![],
            false => vec![Time::ZERO + NS(2 * 80 + 3 * 80 + 20)],
        };
        assert_eq!(whole(&trace), want, "drops: {drops}");
    }
}

/// one packet from 100 ns on over a cable whose speed changes and which is cut for 1 ns
#[test]
fn a_packet_needs_its_cable_whole_at_the_speed_that_it_left_with() {
    let (mut cases, mut wrong) = (0, Vec::new());
    for (before, after) in [(100, 800), (800, 100), (400, 200)] {
        for change in [
            50_000, 99_000, 101_000, 103_000, 107_000, 120_000, 150_000, 179_000, 200_000,
        ] {
            for cut in (60_000..200_000).step_by(3_700) {
                let end = cut + 1_000;
                // a port that is down holds what it has
                if (cut..end).contains(&100_000) {
                    continue;
                }
                let mut network = Network::new(1);
                let switch = network.switch(NS(250));
                let link = ethernet(800, NS(10));
                for _ in 0..2 {
                    let sender = OpenLoop::new(PLAIN);
                    network
                        .host(switch, link, (&ROOMY, &ROOMY), sender, ())
                        .unwrap();
                }
                let cable = (HostId(0), 0);
                network
                    .cable_speed(Time::ZERO, cable, Speed::gbps(before))
                    .unwrap();
                network
                    .cable_speed(Time::from_ps(change), cable, Speed::gbps(after))
                    .unwrap();
                network
                    .cable_down(Time::from_ps(cut), cable, Time::from_ps(end))
                    .unwrap();
                let begins = 100_000;
                let flow = Flow::new(HostId(1), 0, 936);
                network
                    .start(Time::from_ps(begins), HostId(0), flow)
                    .unwrap();
                let speed = if change <= begins { after } else { before };
                let ends = begins + 1_008 * 8_000 / speed;
                let is_lost = cut < ends && begins < end;
                let (inputs, nodes) = network.build().unwrap();
                let mut run = Both::with_checksum(inputs);
                let mut trace = Vec::new();
                run.run(Time::MAX, &mut trace).unwrap();
                let corrupted = run.node(nodes.hosts[0]).port(0).counters().corrupted;
                cases += 1;
                if (whole(&trace).is_empty(), corrupted) != (is_lost, u64::from(is_lost)) {
                    wrong.push((
                        before,
                        after,
                        change,
                        cut,
                        is_lost,
                        whole(&trace).len(),
                        corrupted,
                    ));
                }
            }
        }
    }
    println!(
        "{} of {cases}: {:?}",
        wrong.len(),
        &wrong[..wrong.len().min(8)]
    );
    assert!(wrong.is_empty());
}

/// makes packets longer as they leave, and changes their class
#[derive(Clone, Copy)]
struct Rewrites {
    more: u32,
    class: u8,
}

impl<H> Program<H> for Rewrites {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = Option<Rewrites0>;
    const EVENTS: Events = Events::NONE.egress();
    const PICKS_NEXT_HOPS: bool = false;
    const FLOWS_BY_ENTROPY: bool = false;

    fn registers(&self, _: margay::model::SwitchId, _: u32) -> Self::Registers {
        Some(Rewrites0(*self))
    }

    fn egress<P: Hop<H, ()>>(rewrites: &mut Self::Registers, hop: &mut P) {
        let Rewrites { more, class } = rewrites.as_ref().unwrap().0;
        let packet = hop.packet();
        packet.set_bytes(packet.bytes() + more);
        packet.set_class(class);
    }
}

#[derive(Clone, Copy)]
struct Rewrites0(Rewrites);

/// 8 packets of 1,000 bytes come to one port at once. how many get there: a packet has its room
/// until its last bit has left, and takes in its queue what it had as it came
#[test]
fn a_queue_holds_what_came_in_whatever_leaves() {
    let mut wrong = Vec::new();
    for (more, class, queue, buffer) in [
        (0, 0, 8_192, None),
        (2_000, 0, 8_192, None),
        (2_000, 0, 7_999, None),
        (2_000, 0, 3_000, None),
        (0, 1, 4_096, None),
        (0, 1, 8_000, None),
        (2_000, 1, 5_000, None),
        (2_000, 0, 1 << 20, Some(9_000)),
        (2_000, 1, 1 << 20, Some(5_500)),
    ] {
        let mut network = Network::with_program(1, Rewrites { more, class });
        if let Some(buffer) = buffer {
            network.buffer(Buffer::new(buffer));
        }
        let switch = network.switch(NS(50));
        let link = ethernet(100, NS(1_000));
        let queues = [Queue::new(queue); 2];
        for _ in 0..9 {
            let sender = OpenLoop::new(PLAIN);
            network
                .host(switch, link, (&queues, &ROOMY), sender, ())
                .unwrap();
        }
        for from in 0..8 {
            network
                .start(Time::ZERO, HostId(from), Flow::new(HostId(8), from, 936))
                .unwrap();
        }
        let (inputs, _) = network.build().unwrap();
        let mut one = margay::kernel::Sequential::new(inputs.clone());
        let mut trace = Vec::new();
        one.run(Time::MAX, &mut trace).unwrap();
        let mut many = margay::kernel::Parallel::new(inputs, 1);
        let mut other = Vec::new();
        many.run(Time::MAX, &mut other).unwrap();
        let want = (buffer.unwrap_or(queue) / 1_000).min(8);
        let got = (whole(&trace).len() as u64, whole(&other).len() as u64);
        if got != (want, want) {
            wrong.push(((more, class, queue, buffer), want, got));
        }
    }
    println!("{wrong:#?}");
    assert!(wrong.is_empty());
}

/// 1 packet back, long after `packets` have gone the other way
#[test]
fn credit_updates_take_nothing_of_a_wire_that_is_idle() {
    let mut took = Vec::new();
    for packets in [0, 10, 1_000, 10_000] {
        let cbfc = Cbfc {
            classes: 1 << 1,
            credit_size: 64,
            overhead: 0,
            limit: CreditLimit::PerClass(1_600),
            cf_min_timer: 800,
            cc_msg_timer: US(10),
            latency: Duration::ZERO,
        };
        let mut network = Network::new(1);
        network.buffer(Buffer {
            cbfc: Some(cbfc),
            ..Buffer::new(2 * 1_600 * 64)
        });
        let switch = network.switch(NS(250));
        for _ in 0..2 {
            let sender = OpenLoop::new(open_loop::Config { class: 1, ..PLAIN });
            let link = ethernet(800, NS(10));
            network
                .host(switch, link, (&ROOMY, &ROOMY), sender, ())
                .unwrap();
        }
        if packets > 0 {
            network
                .start(
                    Time::ZERO,
                    HostId(0),
                    Flow::new(HostId(1), 0, packets * 936),
                )
                .unwrap();
        }
        let at = Time::ZERO + Duration::from_ms(10);
        network
            .start(at, HostId(1), Flow::new(HostId(0), 0, 936))
            .unwrap();
        let (inputs, _) = network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Vec::new();
        run.run(Time::MAX, &mut trace).unwrap();
        took.push(*whole(&trace).last().unwrap() - at);
    }
    println!("{took:?}");
    // twice the wire and the cable, and the switch
    assert_eq!(
        took,
        [Duration::from_ps(2 * (10_080 + 10_000) + 250_000); 4]
    );
}

#[test]
fn losses_are_there() {
    // `Loss` is used by the reader of the traces
    let _ = |loss: Loss| matches!(loss, Loss::Dropped { .. });
}
