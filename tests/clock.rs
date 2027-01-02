//! nodes whose clocks do not agree

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::presets::{negotiator_2024, shoal_2019};
use margay::model::program::infiniflow::{self, InfiniFlow};
use margay::model::program::scheduled::ScheduledRouting;
use margay::model::program::{Asic, Events, Hop, Program};
use margay::model::{
    Application, Clock, Clocked, Flow, Host, HostId, Link, Negotiator, Network, OpenLoop, Queue,
    Random, Record, RotorSchedule, Shoal, Speed, SwitchId, Transport, negotiator, open_loop, shoal,
};
use std::convert::Infallible;
use std::fmt::Debug;
use std::sync::Arc;

const NS: fn(u64) -> Duration = Duration::from_ns;
const US: fn(u64) -> Duration = Duration::from_us;
/// 1,000 bytes take 80 ns
const LINK: Link = Link::new(Speed::gbps(100), NS_10);
const NS_10: Duration = Duration::from_ns(10);
const QUEUES: [Queue; 2] = [Queue::new(1 << 30); 2];
const OPEN_LOOP: open_loop::Config = open_loop::Config {
    mss: 936,
    header_size: 64,
    class: 1,
    spray: false,
};

/// a packet every 100 ns from rack 0 to rack 1, whose only way is a circuit of a rotor in one slot
/// of three: 90 us of light in every 300, 4 times. how many arrive, and how many meet no circuit, if
/// the racks have `clock` and the schedule allows for `error`
fn over_a_rotor(clock: Clock, error: Duration) -> (u64, u64) {
    let mut network = Network::with_program(1, Clocked::new(clock, ScheduledRouting::default()));
    let ocs = network.ocs(US(10));
    let hosts = [0; 4].map(|_| {
        let rack = network.switch(Duration::ZERO);
        let transport = OpenLoop::new(OPEN_LOOP);
        let host = network.host(rack, LINK, (&QUEUES, &QUEUES), transport, ());
        (network.fiber(rack, ocs, LINK, &QUEUES, Duration::ZERO)).unwrap();
        host.unwrap()
    });
    let matchings = [[1, 0, 3, 2], [2, 3, 0, 1], [3, 2, 1, 0]];
    let rotation = RotorSchedule {
        first: Time::ZERO + US(100),
        slot: US(100),
        matchings: matchings.map(|peers| peers.map(Some).to_vec()).to_vec(),
    };
    network.rotate(ocs, rotation).unwrap();
    network.clock_error(error);
    // the last bit of a packet is at the circuit switch 90 ns after the first has left
    let schedule = Arc::new(network.routing_schedule(NS(90)).unwrap());
    network.program(Clocked::new(clock, ScheduledRouting(schedule)));
    for id in 0..12_000 {
        let at = Time::ZERO + US(300) + NS(100) * u64::from(id);
        (network.start(at, hosts[0], Flow::new(hosts[1], id, 936))).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(Time::ZERO + US(1_600), &mut trace).unwrap();
    let arrived = |record: &Record<open_loop::Completion>| matches!(record, Record::Transport(_));
    let arrived = trace.iter().filter(|(_, _, record)| arrived(record));
    let ocs = run.node(nodes.ocs[0]).ocs().unwrap().counters();
    (arrived.count() as u64, ocs.no_circuit)
}

/// 899 packets fit in 90 us, the last of them wholly. a rack that is 1 us ahead sends 9 of them
/// before there is light, and one that is behind sends 10 after it. a schedule that leaves 1 us
/// unused at both ends loses neither, and costs 20 packets
#[test]
fn a_schedule_allows_for_the_error_of_clocks() {
    let clocks = [Clock::default(), Clock::ahead(US(1)), Clock::behind(US(1))];
    let lit = clocks.map(|clock| over_a_rotor(clock, Duration::ZERO));
    assert_eq!(
        lit,
        [(899, 0), (890, 9), (889, 10)].map(|(a, b)| (4 * a, 4 * b))
    );
    for clock in clocks {
        assert_eq!(over_a_rotor(clock, US(1)), (4 * 879, 0), "{clock:?}");
    }
    // it is 0.7 us behind in the first of them and 0.4 us ahead in the last
    let (arrived, dark) = over_a_rotor(Clock::behind(US(1)).drift(1_000_000), US(1));
    assert!(
        (4 * 878..=4 * 880).contains(&arrived) && dark == 0,
        "{arrived} {dark}"
    );
}

/// at a switch, whose ports write down when a packet leaves, and at a host
#[derive(Clone)]
struct Ticks;

const PERIOD: Duration = Duration::from_us(1);

impl<H> Program<H> for Ticks {
    type Shim = ();
    type Message = Infallible;
    type Timer = ();
    type Input = ();
    /// what the clock shows, and when the last packet left port 1 by it
    type Record = (Time, Time);
    type Registers = Time;

    const EVENTS: Events = Events::NONE.egress();

    fn egress<P: Hop<H, ()>>(last: &mut Time, hop: &mut P) {
        *last = hop.now();
    }

    fn input<X: Asic<H, Self>>(&mut self, (): (), asic: &mut X) {
        asic.timer(PERIOD, ());
    }

    fn timer<X: Asic<H, Self>>(&mut self, (): (), asic: &mut X) {
        let seen = (asic.now(), *asic.registers(1));
        asic.record(|| seen);
        asic.timer(PERIOD, ());
    }

    fn registers(&self, _: SwitchId, port: u32) -> Time {
        Time::from_ps(port.into())
    }
}

impl<M> Application<M> for Ticks {
    type Timer = ();
    type Input = Option<Flow>;
    type Record = Time;

    fn input<H: Host<Ticks, M>>(&mut self, flow: Option<Flow>, host: &mut H) {
        match flow {
            Some(flow) => host.start(flow),
            None => host.timer(PERIOD, ()),
        }
    }

    fn timer<H: Host<Ticks, M>>(&mut self, (): (), host: &mut H) {
        let now = host.now();
        host.record(|| now);
        host.timer(PERIOD, ());
    }
}

/// a clock that gains a tenth ticks every 1/1.1 us
#[test]
fn timers_and_times_go_by_the_clock() {
    let clocks = [Clock::ahead(NS(5)), Clock::behind(NS(5))].map(|clock| clock.drift(100_000_000));
    let mut network = Network::with_program(1, Clocked::new(clocks[0], Ticks));
    let switch = network.switch(Duration::ZERO);
    let hosts = [0; 2].map(|_| {
        let app = Clocked::new(clocks[1], Ticks);
        let transport = OpenLoop::new(OPEN_LOOP);
        (network.host(switch, LINK, (&QUEUES, &QUEUES), transport, app)).unwrap()
    });
    (network.program_input(Time::ZERO, switch, ())).unwrap();
    network.start(Time::ZERO, hosts[0], None).unwrap();
    let flow = Some(Flow::new(hosts[1], 0, 936));
    let sent = Time::ZERO + US(10);
    network.start(sent, hosts[0], flow).unwrap();
    let (inputs, nodes) = network.build().unwrap();
    let mut trace = Vec::new();
    let until = Time::ZERO + US(20);
    Both::with_checksum(inputs).run(until, &mut trace).unwrap();
    let left = clocks[0].read(sent + NS(90));
    let (mut at_switch, mut at_host) = (Vec::new(), Vec::new());
    for (time, node, record) in trace {
        match record {
            Record::Program((shown, last)) => {
                assert_eq!(shown, clocks[0].read(time));
                let has_left = time >= sent + NS(90);
                assert_eq!(last, if has_left { left } else { Time::from_ps(1) });
                at_switch.push(shown);
            }
            Record::App(shown) => {
                assert_eq!((node, shown), (nodes.hosts[0], clocks[1].read(time)));
                at_host.push(shown);
            }
            _ => {}
        }
    }
    // every us of its own from what it showed at the start, never early and at most 1 ps late
    let first = |clock: &Clock| clock.read(Time::ZERO);
    for (clock, ticks) in clocks.iter().zip([at_switch, at_host]) {
        assert_eq!(ticks.len(), 21, "{clock:?}");
        for (count, shown) in (1..).zip(ticks) {
            let late = shown - (first(clock) + PERIOD * count);
            assert!(late <= Duration::from_ps(2 * count), "{count} {late:?}");
        }
    }
}

/// how many of 100 flows arrive between 4 hosts, each with a link to every one of some switches.
/// the clocks of all are 25% fast and never show a multiple of 5 ps, so timers for one come late
fn by_fast_clocks<T>(links: &[Link], transport: impl Fn(u32) -> T) -> usize
where
    T: Transport<Record: Copy + PartialEq + Debug> + Clone,
{
    let clock = Clock::ahead(Duration::from_ps(1)).drift(250_000_000);
    let mut network = Network::new(1);
    network.cut_through(0);
    let switches: Vec<_> = (links.iter().map(|_| network.switch(Duration::ZERO))).collect();
    let queues = [Queue::new(1 << 30)];
    let queues = (&queues[..], &queues[..]);
    for number in 0..4 {
        let transport = Clocked::new(clock, transport(number));
        let host = (network.host(switches[0], links[0], queues, transport, ())).unwrap();
        for (switch, link) in switches.iter().zip(links).skip(1) {
            (network.attach(host, *switch, *link, queues)).unwrap();
        }
    }
    for id in 0..100 {
        let (from, to) = (id % 4, (id + 1 + id % 3) % 4);
        let flow = Flow::new(HostId(to), id, 20_000);
        let start = Time::ZERO + US(id.into());
        network.start(start, HostId(from), flow).unwrap();
    }
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(network.build().unwrap().0);
    run.run(Time::ZERO + US(10_000), &mut trace).unwrap();
    let arrived = |record: &Record<T::Record>| matches!(record, Record::Transport(_));
    (trace.iter().filter(|(.., record)| arrived(record))).count()
}

/// of links twice as fast, since the slots are as much shorter as the clocks are faster
#[test]
fn slots_go_by_a_fast_clock() {
    let speed = Speed::gbps(200);
    let config = shoal::Config {
        nodes: 4,
        ..shoal_2019::SHOAL
    };
    let link = Link {
        speed,
        ..shoal_2019::LINK
    };
    assert_eq!(by_fast_clocks(&[link], |_| Shoal::new(config)), 100);
    let config = negotiator::Config {
        tors: 4,
        uplinks: 2,
        ..negotiator_2024::PARALLEL
    };
    let link = Link {
        speed,
        ..negotiator_2024::LINK
    };
    let tor = |number| Negotiator::new(config, Random::new(1, number, 0));
    assert_eq!(by_fast_clocks(&[link; 2], tor), 100);
}

/// 5 packets over 2 NICs and a switch whose program asks whether a port is idle. what the clocks of
/// the switches show changes nothing
#[test]
fn a_port_is_idle_by_every_clock() {
    let fiber = Link::new(Speed::gbps(100), US(1));
    let inside = Link::new(Speed::per_byte(Duration::from_ps(1)), US(1));
    let queues = [Queue::new(1 << 30); 3];
    let ends = [Clock::default(), Clock::ahead(US(1)), Clock::behind(US(1))].map(|clock| {
        let program = InfiniFlow::new(infiniflow::Config {
            channels: 8,
            buffer_size: 10 * 1_000,
            qmin: 3 * 1_000,
            qmax: 6 * 1_000,
            priority_class: 1,
            update_size: 30,
        });
        let mut network = Network::with_program(1, Clocked::new(clock, program));
        let switch = network.switch(Duration::ZERO);
        let hosts = [(); 2].map(|()| {
            let nic = network.switch(Duration::ZERO);
            network.link(switch, nic, fiber, &queues).unwrap();
            let class = 2;
            let transport = OpenLoop::new(open_loop::Config { class, ..OPEN_LOOP });
            let host = network.host(nic, inside, (&queues, &queues), transport, ());
            host.unwrap()
        });
        let flow = Flow::new(hosts[1], 0, 5 * 936);
        network.start(Time::ZERO, hosts[0], flow).unwrap();
        let mut run = Both::with_checksum(network.build().unwrap().0);
        let mut trace = Vec::new();
        run.run(Time::ZERO + US(100), &mut trace).unwrap();
        trace.iter().map(|(time, ..)| *time).collect::<Vec<_>>()
    });
    // a packet leaves each NIC at once, and the last waits for 4 others at 100 Gb/s
    let took = Duration::from_ps(2 * 1_000) + NS(6 * 80) + US(4);
    assert_eq!(ends, [(); 3].map(|()| vec![Time::ZERO + took]));
}
