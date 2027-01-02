//! every field of every configuration, one after the other, at the edges of its type. a value is
//! refused before the run, in words that name the field, or 24 flows get by with it. a field that
//! is missing here does not compile

mod common;

use common::Both;
use margay::kernel::{Duration, Inputs, Node, Sequential, Time};
use margay::model::paths::{Repathing, Spray, Spraying, hermes};
use margay::model::presets::{
    abm_2022, bbr_2016, bfc_2022, bolt_2023, conga_2014, conweave_ns3_236a801 as conweave_ns3,
    csg_htsim_841d9e7 as csg, dcpim_2022, hermes_2017, homa_2018, hpcc_2019, infiniflow_2026,
    linkguardian_2023, linux_6_18, low_2000, negotiator_2024, ns2_xpass_f4e38bc as ns2_xpass,
    ns3_datacenter_4dd55d8 as ns3, phost_2015, reverie_2024, rfc_9438, shoal_2019, sird_2025,
    ue_1_1, uet_htsim_65ea315 as htsim,
};
use margay::model::program::{
    abm, bfc, bolt, conga, conweave, csig, demand, drill, flowlet, infiniflow, linkguardian, mmu,
    telemetry::Telemetry, ucmp,
};
use margay::model::roce::{self, FixedRate, dcqcn, dctcp, hpcc, powertcp, swift, timely};
use margay::model::tcp::{self, Algorithm, Bbr, Bbr3, Cubic, Tcp, Vegas, mptcp};
use margay::model::uet::{self, Nscc, Uet, nscc, rccc};
use margay::model::{
    Alpha, Buffer, Cbfc, Classes, CreditLimit, Dcpim, ExpressPass, Fastpass, Flow, Homa, HostId,
    Link, LossModel, Managed, MarkAt, Marking, MessageHandler, Mptcp, Ndp, Negotiator, Network,
    OpenLoop, Pfc, Phost, Program, Queue, QueueDiscipline, Random, Rate, Roce, RotorLb,
    RotorSchedule, RoundRobin, Shaper, Shoal, Sird, Speed, SwitchId, Transport, Trimming,
    WhileDown, Xoff, dcpim, expresspass, fastpass, homa, ndp, negotiator, open_loop, phost,
    rotor_lb, shoal, sird,
};
use std::convert::identity;
use std::fmt::Debug;
use std::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

/// what a run goes through at most
const EVENTS: u64 = 5_000;
/// and where it ends: something that waits for a day comes to the end of time after 106 events
const END: Time = Time::from_ps(1 << 62);
const HOSTS: u32 = 4;
const FLOWS: u32 = 24;
const SPEED: Speed = Speed::gbps(100);
const LINK: Link = Link::new(SPEED, Duration::from_us(1));
/// of a full packet of 4 KB and its answer
const BASE_RTT: Duration = Duration::from_ns(4_674);
const BDP: u64 = SPEED.bytes(BASE_RTT);

const MARKING: Marking = Marking {
    kmin: 30_000,
    kmax: 60_000,
    pmax: Marking::ALWAYS,
    at: MarkAt::Dequeue,
    last_hop: true,
};
const SHORT: Queue = Queue {
    marking: Some(MARKING),
    ..Queue::new(150_000)
};
const DEEP: Queue = Queue::new(1 << 30);
/// of every class that a port can have
const QUEUES: [Queue; 32] = {
    let mut queues = [SHORT; 32];
    queues[0] = DEEP;
    queues
};

/// values to try in place of one, each with what it is called
type Cases<T> = Vec<(String, T)>;

/// the edges of a type
trait Edges: Clone {
    fn edges() -> Cases<Self>;
}

fn named<T: Debug>(values: impl IntoIterator<Item = T>) -> Cases<T> {
    let name = |value| (format!(" {value:?}"), value);
    values.into_iter().map(name).collect()
}

/// of a field whose values mean nothing one by one
fn none<T>() -> Cases<T> {
    Vec::new()
}

fn edges<T: Edges>(_: &T) -> Cases<T> {
    T::edges()
}

/// each edge of `T` in a value of another type
fn within<T: Edges, U: Debug>(wrap: impl Fn(T) -> U) -> Cases<U> {
    named(T::edges().into_iter().map(|(_, value)| wrap(value)))
}

/// of a configuration inside of another
fn inside<T, U>(cases: Cases<T>, wrap: impl Fn(T) -> U) -> Cases<U> {
    let wrapped = |(name, value)| (format!(".{name}"), wrap(value));
    cases.into_iter().map(wrapped).collect()
}

macro_rules! whole {
    ($($t:ident),*) => {$(impl Edges for $t {
        fn edges() -> Cases<$t> {
            named([0, 1, 2, 1 << ($t::BITS / 2), 1 << ($t::BITS - 1), $t::MAX])
        }
    })*};
}
whole!(u8, u16, u32, u64);

impl Edges for bool {
    fn edges() -> Cases<bool> {
        named([false, true])
    }
}

impl Edges for f64 {
    fn edges() -> Cases<f64> {
        let (least, most) = (f64::MIN_POSITIVE, f64::MAX);
        let odd = [f64::INFINITY, f64::NAN];
        let values = [-1.0, 0.0, least, 0.5, 1.0, 2.0, 1e12, most];
        named(values.into_iter().chain(odd))
    }
}

impl Edges for Duration {
    fn edges() -> Cases<Duration> {
        let day = Duration::from_s(86_400);
        let ps = Duration::from_ps;
        let values = [0, 1, 1_000, 1_000_000_000_000].map(ps);
        named(values.into_iter().chain([day, day + ps(1), Duration::MAX]))
    }
}

impl Edges for Rate {
    fn edges() -> Cases<Rate> {
        named([0, 1, 1_000_000_000, 1_000_000_000_000_000, u64::MAX].map(Rate))
    }
}

impl Edges for Speed {
    fn edges() -> Cases<Speed> {
        let times = [1, 64_000, 1_000_000_000].map(Duration::from_ps);
        named(times.map(Speed::per_8_bytes))
    }
}

impl Edges for Alpha {
    fn edges() -> Cases<Alpha> {
        let of = |numerator| [1, u16::MAX].map(|denominator| Alpha::new(numerator, denominator));
        named([0, 1, u16::MAX].into_iter().flat_map(of))
    }
}

impl Edges for Classes {
    fn edges() -> Cases<Classes> {
        named([
            Classes::default(),
            Classes::of(&[0]),
            Classes::of(&[1]),
            Classes::ALL,
        ])
    }
}

impl<T: Edges> Edges for Option<T> {
    fn edges() -> Cases<Option<T>> {
        let some = (T::edges().into_iter()).map(|(name, value)| (name, Some(value)));
        std::iter::once((" None".into(), None))
            .chain(some)
            .collect()
    }
}

/// a copy of `$base` for each edge of each field. a field with cases of its own takes those
macro_rules! each {
    ($base:expr => $($config:ident)::+ { $($field:ident $(: $cases:expr)?),* $(,)? }) => {{
        let base = $base;
        let $($config)::+ { $($field: _),* } = base.clone();
        let mut all = vec![(String::new(), base.clone())];
        $(for (name, value) in each!(@ base.$field $(, $cases)?) {
            let mut config = base.clone();
            config.$field = value;
            all.push((format!("{}{name}", stringify!($field)), config));
        })*
        all
    }};
    (@ $value:expr) => { edges(&$value) };
    (@ $value:expr, $cases:expr) => { $cases };
}

/// runs the network of each configuration, or sees it refused
fn check<C, T, S, E: ToString>(
    name: &str,
    cases: Cases<C>,
    network: impl Fn(C) -> Result<Network<T, (), S>, E>,
) where
    T: Transport<Record: Clone + PartialEq + Debug, Timer: Clone> + Clone,
    T: MessageHandler<<S as Program<<T as Transport>::Header>>::Message>,
    S: Program<T::Header, Record: Clone + PartialEq + Debug, Input: Clone>,
{
    let mut wrong = Vec::new();
    for (case, config) in cases {
        let made = catch_unwind(AssertUnwindSafe(|| {
            let network = network(config).map_err(|error| error.to_string())?;
            network.build().map_err(|error| error.to_string())
        }));
        let refusal = match made {
            Ok(Ok(_)) if case.contains("NaN") => Some("not refused".into()),
            Ok(Ok((inputs, _))) => catch_unwind(AssertUnwindSafe(|| run(inputs)))
                .err()
                .map(said),
            Ok(Err(error)) => Some(error).filter(|error| !names(error, &case)),
            Err(panic) => Some(said(panic)).filter(|panic| !names(panic, &case)),
        };
        wrong.extend(refusal.map(|refusal| format!("{name} {case}: {refusal}")));
    }
    let count = wrong.len();
    assert!(wrong.is_empty(), "{count} cases\n{}", wrong.join("\n"));
}

/// the field stands before the value, and of a field in a field it is the last one
fn names(refusal: &str, case: &str) -> bool {
    let field = case.split(' ').next().unwrap_or_default();
    let field = field.rsplit('.').next().unwrap_or_default();
    !field.is_empty() && refusal.contains(field)
}

fn said(panic: Box<dyn std::any::Any + Send>) -> String {
    let text = panic.downcast_ref::<String>().cloned();
    let text = text.or_else(|| panic.downcast_ref::<&str>().map(|text| (*text).into()));
    text.unwrap_or_default()
}

/// time by time, since something that waits 1 ps has many events in a little
fn run<N>(inputs: Inputs<N>)
where
    N: Node + Clone + Send,
    N::Message: Send,
    N::Body: Clone + Send,
    N::Input: Clone + Send,
    N::Record: Clone + Send + PartialEq + Debug,
{
    let mut one = Sequential::new(inputs.clone());
    while let Some(next) = one.next_event().filter(|next| *next < END)
        && one.events() < EVENTS
    {
        one.run(next, &mut ()).unwrap();
    }
    let until = one.now();
    Both::on(inputs, &[2]).run(until, &mut ()).unwrap();
}

/// starts flows of a byte to 300 kB within 40 us, half of them to host 0
fn start<T: Transport, S: Program<T::Header>>(network: &mut Network<T, (), S>, hosts: u32) {
    let mut dice = Random::new(1, 0, 1);
    let mut starts: Vec<u64> = (0..FLOWS).map(|_| 2 * dice.below(20)).collect();
    starts.sort_unstable();
    for (id, us) in (0..).zip(starts) {
        let others = u64::from(hosts) - 1;
        let (from, to) = match dice.below(2) {
            0 => (1 + dice.below(others) as u32, 0),
            _ => {
                let from = dice.below(hosts.into()) as u32;
                (from, (from + 1 + dice.below(others) as u32) % hosts)
            }
        };
        let most = [100, 5_000, 40_000, 300_000][dice.below(4) as usize];
        let flow = Flow::new(HostId(to), id, 1 + dice.below(most));
        let start = Time::ZERO + Duration::from_us(us);
        network.start(start, HostId(from), flow).unwrap();
    }
}

type Made<T, S = ()> = Result<Network<T, (), S>, String>;

/// 4 hosts at one switch
fn star<T, S>(program: S, queues: &[Queue], transport: impl Fn(u32) -> T) -> Made<T, S>
where
    T: Transport,
    S: Program<T::Header>,
{
    let mut network = Network::with_program(1, program);
    let switch = network.switch(Duration::ZERO);
    for number in 0..HOSTS {
        let host = network.host(switch, LINK, (queues, queues), transport(number), ());
        host.map_err(|error| error.to_string())?;
    }
    start(&mut network, HOSTS);
    Ok(network)
}

/// 2 hosts at each of 2 leaves, which have 2 spines between them
fn leaves<T, S>(program: S, queues: &[Queue], transport: impl Fn(u32) -> T) -> Made<T, S>
where
    T: Transport,
    S: Program<T::Header>,
{
    let mut network = Network::with_program(1, program);
    let leaves = [(); 2].map(|()| network.switch(Duration::ZERO));
    for _ in 0..2 {
        let spine = network.switch(Duration::ZERO);
        for leaf in leaves {
            network.link(leaf, spine, LINK, queues).unwrap();
        }
    }
    for number in 0..HOSTS {
        let (leaf, host) = (leaves[number as usize % 2], transport(number));
        (network.host(leaf, LINK, (queues, queues), host, ())).unwrap();
    }
    start(&mut network, HOSTS);
    Ok(network)
}

/// racks that `count` rotor switches connect
fn rotors<T: Transport, S: Program<T::Header>>(
    network: &mut Network<T, (), S>,
    racks: &[SwitchId],
    count: u32,
) {
    let mut random = Random::new(1, 0, 0);
    let matchings = RotorSchedule::disjoint_matchings(racks.len() as u32, &mut random);
    for matchings in matchings.chunks(racks.len() / count as usize) {
        let ocs = network.ocs(Duration::from_us(1));
        for rack in racks {
            (network.fiber(*rack, ocs, LINK, &QUEUES, Duration::ZERO)).unwrap();
        }
        let rotation = RotorSchedule {
            first: Time::ZERO + Duration::from_us(20),
            slot: Duration::from_us(20),
            matchings: matchings.to_vec(),
        };
        network.rotate(ocs, rotation).unwrap();
    }
}

fn open_loop_in(class: u8) -> OpenLoop {
    OpenLoop::new(open_loop::Config {
        mss: 1_000,
        header_size: 48,
        class,
        spray: true,
    })
}

#[test]
fn open_loop() {
    let base = open_loop::Config {
        mss: 1_000,
        header_size: 64,
        class: 1,
        spray: true,
    };
    let cases = each!(base => open_loop::Config { mss, header_size, class, spray });
    check("open_loop", cases, |config| {
        star((), &QUEUES, |_| OpenLoop::new(config))
    });
}

#[test]
fn dcpim() {
    let base = dcpim::Config {
        packet_time: SPEED.time(1_500),
        round_time: BASE_RTT * 2,
        token_window: 80,
        window_timeout: SPEED.time(1_500) * 40,
        resend_timeout: SPEED.time(1_500) * 40,
        token_expiry: BASE_RTT,
        ..dcpim_2022::DCPIM
    };
    let cutoffs: [&'static [u32]; 5] = [&[], &[0], &[2, 1], &[1; 30], &[1; 31]];
    let cases = each!(base => dcpim::Config {
        mss, header_size, control_size, packet_time, channels, rounds, round_time,
        short_flow_packets, token_window, window_timeout, resend_timeout, token_expiry,
        cutoffs: named(cutoffs),
    });
    check("dcpim", cases, |config| {
        star((), &QUEUES, |n| Dcpim::new(config, Random::new(1, n, 2)))
    });
}

#[test]
fn expresspass() {
    let base = expresspass::Config {
        rto: BASE_RTT * 3,
        ..ns2_xpass::expresspass(SPEED)
    };
    let cases = each!(base => expresspass::Config {
        mss, header_size, control_size, credit_size, credit_spread, max_rate, alpha, alpha_packets,
        w_init, w_min, w_max, w_step, target_loss, jitter, rto,
    });
    let [credits, _] = ns2_xpass::queues(SPEED);
    check("expresspass", cases, |config| {
        star((), &[credits, SHORT], |n| {
            ExpressPass::new(config, Random::new(1, n, 2))
        })
    });
}

#[test]
fn fastpass() {
    let cases = each!(phost_2015::fastpass(SPEED) => fastpass::Config {
        mss, header_size, timeslot, batch, class,
    });
    check("fastpass", cases, |config| {
        let mut network = star((), &QUEUES, |_| Fastpass::endpoint(config, HostId(4)))?;
        let (arbiter, queues) = (Fastpass::arbiter(config), &QUEUES[..]);
        let host = network.host(SwitchId(0), LINK, (queues, queues), arbiter, ());
        host.unwrap();
        Ok::<_, String>(network)
    });
}

#[test]
fn homa() {
    let base = homa::Config {
        unscheduled_bytes: BDP,
        rtt_bytes: BDP,
        resend_timeout: Some(BASE_RTT * 3),
        ..homa_2018::homa(6)
    };
    let cutoffs = [vec![], vec![0], vec![2, 1], vec![1; 31], vec![u64::MAX]];
    let cases = each!(base => homa::Config {
        mss, header_size, control_size, unscheduled_bytes, rtt_bytes,
        cutoffs: named(cutoffs.map(Arc::from)),
        by_bytes_left, scheduled_classes, resend_timeout,
    });
    check("homa", cases, |config| {
        star((), &QUEUES, |_| Homa::new(config.clone()))
    });
}

#[test]
fn ndp() {
    let cases = each!(csg::ndp(SPEED) => ndp::Config {
        mss, header_size, initial_window, pull_interval, class,
    });
    let trimming = Some(Trimming {
        size: 64,
        class: 0,
        newest: true,
        last_hop: false,
    });
    let mut queues = QUEUES.map(|queue| Queue { trimming, ..queue });
    queues[0] = DEEP;
    check("ndp", cases, |config| {
        star((), &queues, |n| Ndp::new(config, Random::new(1, n, 2)))
    });
}

#[test]
fn negotiator() {
    use negotiator::{Config, Fabric, Phase};
    let mut base = negotiator_2024::PARALLEL;
    (base.tors, base.uplinks) = (8, 2);
    base.predefined.slots = 4;
    let phase =
        |phase: Phase| each!(phase => Phase { slots, slot, guard, header_size, payload_size });
    let fabrics = [0, 1, 3, 4, u32::MAX].map(Fabric::ThinClos);
    let thresholds: [&'static [u64]; 4] = [&[], &[0], &[2, 1], &[u64::MAX]];
    let cases = each!(base => Config {
        tors, uplinks,
        fabric: named(fabrics),
        predefined: inside(phase(base.predefined), identity),
        scheduled: inside(phase(base.scheduled), identity),
        request_threshold,
        demotion_thresholds: named(thresholds),
    });
    check("negotiator", cases, |config| {
        let network = Negotiator::network(config, negotiator_2024::LINK, 1);
        let mut network = network.map_err(|error| error.to_string())?;
        start(&mut network, config.tors);
        Ok::<_, String>(network)
    });
}

#[test]
fn phost() {
    let cases = each!(phost_2015::phost(SPEED) => phost::Config {
        mss, header_size, control_size, packet_time, token_expiry, free_tokens, token_window,
        window_timeout, resend_timeout, short_flow_packets, control_class, short_flow_class,
        long_flow_class,
    });
    check("phost", cases, |config| {
        star((), &QUEUES, |_| Phost::new(config))
    });
}

#[test]
fn rotor_lb() {
    let base = rotor_lb::Config {
        mss: 1_436,
        header_size: 64,
        line_rate: LINK.speed,
        guard: Duration::from_us(2),
        indirect: true,
        answer_delay: Duration::from_us(5),
        class: 1,
        control_class: 0,
    };
    let cases = each!(base => rotor_lb::Config {
        mss, header_size, line_rate, guard, indirect, answer_delay, class, control_class,
    });
    check("rotor_lb", cases, |config| {
        use rotor_lb::Direct;
        let mut network = Network::with_program(1, Direct::default());
        let racks: Vec<_> = (0..8).map(|_| network.switch(Duration::ZERO)).collect();
        rotors(&mut network, &racks, 2);
        let circuits = Arc::new(network.circuit_schedule());
        for (number, rack) in (0..).zip(&racks) {
            let random = Random::new(1, number, 0);
            let host = RotorLb::new(config, circuits.clone(), random);
            (network.host(*rack, LINK, (&QUEUES, &QUEUES), host, ())).unwrap();
        }
        network.program(Direct(circuits));
        start(&mut network, 8);
        Ok::<_, String>(network)
    });
}

#[test]
fn shoal() {
    let base = shoal::Config {
        nodes: 8,
        ..shoal_2019::SHOAL
    };
    let cases = each!(base => shoal::Config {
        nodes: named([0, 1, 2, 3, 8]),
        slot, guard, cell_size, header_size, slow_start,
    });
    check("shoal", cases, |config| {
        let network = Shoal::network(config, shoal_2019::LINK, 1);
        let mut network = network.map_err(|error| error.to_string())?;
        start(&mut network, config.nodes);
        Ok::<_, String>(network)
    });
}

#[test]
fn sird() {
    let base = sird::Config {
        line_rate: SPEED,
        bdp: BDP,
        max_credit: BDP * 3 / 2,
        unscheduled_threshold: BDP,
        sender_threshold: BDP / 2,
        min_sender_limit: BDP / 10,
        min_network_limit: BDP / 10,
        resend_timeout: Some(BASE_RTT * 3),
        ..sird_2025::SIRD
    };
    let cases = each!(base => sird::Config {
        mss, header_size, control_size, wire_overhead, line_rate, bdp, max_credit,
        unscheduled_threshold, sender_threshold, gain, min_sender_limit, min_network_limit,
        every_packet, unscheduled_class, scheduled_class, resend_timeout,
    });
    check("sird", cases, |config| {
        star((), &QUEUES, |_| Sird::new(config))
    });
}

fn roce() -> roce::Config {
    roce::Config {
        rto: Some(Duration::from_us(200)),
        nack_interval: BASE_RTT,
        cnp_with_nack: false,
        ..ns3::roce(48, 60, true)
    }
}

/// with this congestion control
fn with_roce<C, S>(program: S, config: roce::Config, control: C) -> Made<Roce<C>, S>
where
    C: roce::CongestionControl<Telemetry: Send> + Send,
    S: Program<roce::Header<C::Telemetry>>,
{
    star(program, &QUEUES, |_| Roce::new(config, control.clone()))
}

#[test]
fn rocev2() {
    let irn = roce::Irn {
        bdp_cap: 40,
        rto_low_packets: 3,
        rto_low: Duration::from_us(100),
    };
    let irn = each!(irn => roce::Irn { bdp_cap, rto_low_packets, rto_low });
    let cases = each!(roce() => roce::Config {
        mss, header_size, ack_size, class, classes, ack_class, ack_every, nack_interval,
        cnp_with_nack, rto, irn: inside(irn, Some), reschedule,
    });
    check("roce", cases, |config| {
        let control = hpcc_2019::dctcp(Rate::of(SPEED), BASE_RTT);
        with_roce(Telemetry, config, dctcp::Dctcp::new(control))
    });
}

#[test]
fn roce_bolt() {
    let base = bolt_2023::bolt(SPEED, BASE_RTT, 1_048);
    let cases = each!(base => roce::bolt::Config { line_rate, base_rtt, initial_window });
    check("roce::bolt", cases, |config| {
        let program = bolt::Bolt::new(bolt_2023::switch(1_048));
        with_roce(program, roce(), roce::bolt::Bolt::new(config))
    });
}

#[test]
fn roce_dcqcn() {
    use dcqcn::Cut;
    let cuts = [within(Cut::Every), within(Cut::OnCnp)].concat();
    let mut cases = each!(hpcc_2019::dcqcn(Rate::of(SPEED)) => dcqcn::Config {
        line_rate, min_rate, gain, alpha_interval, cut: cuts, clamp_target, increase_timer,
        byte_counter, fast_recovery_steps, additive_increase, hyper_increase, window_rtt,
    });
    // it takes a step for each interval that has gone by, which are many of 1 ps
    let steps = ["alpha_interval", "cut", "increase_timer"];
    let is_slow = |name: &str| steps.iter().any(|field| name.starts_with(field));
    cases.retain(|(name, _)| !(is_slow(name) && name.contains("Duration(1)")));
    check("roce::dcqcn", cases, |config| {
        with_roce(Telemetry, roce(), dcqcn::Dcqcn::new(config))
    });
}

#[test]
fn roce_dctcp() {
    let base = hpcc_2019::dctcp(Rate::of(SPEED), BASE_RTT);
    let cases = each!(base => dctcp::Config {
        line_rate, min_rate, gain, additive_increase, window_rtt,
    });
    check("roce::dctcp", cases, |config| {
        with_roce(Telemetry, roce(), dctcp::Dctcp::new(config))
    });
}

#[test]
fn roce_hpcc() {
    let base = hpcc_2019::hpcc(Rate::of(SPEED), BASE_RTT);
    let cases = each!(base => hpcc::Config {
        line_rate, min_rate, base_rtt, target_utilization, max_stage, additive_increase,
    });
    check("roce::hpcc", cases, |config| {
        with_roce(Telemetry, roce(), hpcc::Hpcc::new(config))
    });
}

#[test]
fn roce_powertcp() {
    use powertcp::Variant;
    for variant in [Variant::Telemetry, Variant::Delay] {
        let base = powertcp::Config {
            base_rtt: BASE_RTT,
            variant,
            ..ns3::powertcp(Rate::of(SPEED))
        };
        let cases = each!(base => powertcp::Config {
            line_rate, min_rate, base_rtt, variant: none(), gain, additive_increase,
            target_utilization, min_current,
        });
        check("roce::powertcp", cases, |config| {
            with_roce(Telemetry, roce(), powertcp::PowerTcp::new(config))
        });
    }
}

#[test]
fn roce_swift() {
    let scaling = swift::FlowScaling {
        range: BASE_RTT,
        min_cwnd: 0.1,
        max_cwnd: 100.0,
    };
    let base = swift::Config {
        base_target: BASE_RTT * 2,
        flow_scaling: Some(scaling),
        ..csg::swift(Rate::of(SPEED))
    };
    let scaling = each!(scaling => swift::FlowScaling { range, min_cwnd, max_cwnd });
    let cases = each!(base => swift::Config {
        line_rate, initial_window, additive_increase, decrease_factor, max_decrease, min_cwnd,
        max_cwnd, base_target, hop_target, flow_scaling: inside(scaling, Some),
    });
    check("roce::swift", cases, |config| {
        with_roce(Telemetry, roce(), swift::Swift::new(config))
    });
}

#[test]
#[should_panic(expected = "flow_scaling.max_cwnd 1.0000000000000002, and their roots are the same")]
fn bounds_of_flow_scaling_differ_enough_for_a_slope() {
    let base = csg::swift(Rate::of(SPEED));
    swift::Swift::new(swift::Config {
        flow_scaling: base.flow_scaling.map(|scaling| swift::FlowScaling {
            min_cwnd: 1.0,
            max_cwnd: 1.0f64.next_up(),
            ..scaling
        }),
        ..base
    });
}

#[test]
fn roce_timely() {
    let base = timely::Config {
        low_rtt: BASE_RTT * 2,
        high_rtt: BASE_RTT * 5,
        min_rtt: BASE_RTT,
        ..hpcc_2019::timely(Rate::of(SPEED))
    };
    let cases = each!(base => timely::Config {
        line_rate, min_rate, gain, decrease_factor, low_rtt, high_rtt, min_rtt, additive_increase,
        hyper_increase, hyper_after, window_rtt,
    });
    check("roce::timely", cases, |config| {
        with_roce(Telemetry, roce(), timely::Timely::new(config))
    });
}

fn tcp() -> tcp::Config {
    tcp::Config {
        min_rto: Duration::from_ms(1),
        ..linux_6_18::TCP_DCTCP
    }
}

fn reno(_: u32) -> Tcp {
    Tcp::new(tcp(), linux_6_18::RENO)
}

fn with_tcp(config: tcp::Config, algorithm: Algorithm) -> Made<Tcp> {
    star((), &[SHORT; 32], |_| Tcp::new(config, algorithm))
}

#[test]
fn tcp_with_rack() {
    tcp_with(tcp::Recovery::Rack);
}

#[test]
fn tcp_with_sack() {
    tcp_with(tcp::Recovery::Sack);
}

#[test]
fn tcp_with_timeouts_alone() {
    tcp_with(tcp::Recovery::Timeout);
}

fn tcp_with(recovery: tcp::Recovery) {
    use tcp::{Dctcp, EcnMode, Handshake, IdleRestart, Pacing, Rank, RtoRule};
    let handshake = Handshake {
        timeout: Duration::from_ms(1),
        max_syns: 3,
    };
    let pacing = Pacing {
        slow_start: 200,
        avoidance: 120,
    };
    let handshakes = each!(handshake => Handshake { timeout, max_syns });
    let pacings = each!(pacing => Pacing { slow_start, avoidance });
    let ecn = each!(linux_6_18::DCTCP => Dctcp {
        shift_g, initial_alpha, reduction: none(), min_cwnd, whole_segments,
    });
    let thresholds: [&'static [u64]; 5] = [&[], &[0], &[2, 1], &[1; 31], &[1; 32]];
    let base = tcp::Config {
        recovery,
        handshake: Some(handshake),
        ..tcp()
    };
    let cases = each!(base => tcp::Config {
        mss, header_size, initial_window,
        persistent_connections: named([None, Some(IdleRestart::Ns2)]),
        handshake: inside(handshakes, Some),
        handshake_rtt, receive_window, min_rto, max_rto,
        rto_rule: named([RtoRule::Rfc6298]),
        timer_margin,
        ecn: inside(ecn, EcnMode::Dctcp),
        recovery: none(),
        probe_mode_after,
        pacing: inside(pacings, Some),
        delayed_ack, max_burst, limited_transmit, ack_duplicates, tdns, class, ack_class,
        demotion_thresholds: named(thresholds),
        rank: named([Rank::None, Rank::Srpt]),
        protective_reroute,
    });
    check("tcp", cases, |config| with_tcp(config, linux_6_18::RENO));
}

/// a flow of this class, from which the thresholds lead on to the 2 after it
fn asks_for(class: u8) {
    let config = tcp::Config {
        demotion_thresholds: &[10_000, 20_000],
        ..tcp()
    };
    let mut network = with_tcp(config, linux_6_18::RENO).unwrap();
    let flow = Flow {
        class: Some(class),
        ..Flow::new(HostId(0), FLOWS, 100_000)
    };
    let start = Time::ZERO + Duration::from_us(40);
    network.start(start, HostId(1), flow).unwrap();
    run(network.build().unwrap().0);
}

/// what an application asks for is known once it does
#[test]
#[should_panic(expected = "flow 24 asks for class 32, and the classes of a port are 0 to 31")]
fn a_flow_has_a_class_that_a_port_can_have() {
    asks_for(32);
}

#[test]
#[should_panic(expected = "demotion_thresholds leads from class 30 to 32")]
fn a_flow_has_room_for_the_classes_after_its_own() {
    asks_for(29);
    asks_for(30);
}

fn with_bbr(algorithm: Algorithm) -> Made<Tcp> {
    let config = tcp::Config {
        min_rto: Duration::from_ms(1),
        ..bbr_2016::TCP
    };
    with_tcp(config, algorithm)
}

#[test]
fn tcp_bbr() {
    use tcp::bbr::Config;
    let base = Config {
        high_gain: 2_885,
        pacing_margin: 10,
        bw_rounds: 10,
        min_rtt_window: Duration::from_us(200),
        probe_rtt: Duration::from_us(20),
        quanta: 3,
        seed: 1,
    };
    let cases = each!(base => Config {
        high_gain, pacing_margin, bw_rounds, min_rtt_window, probe_rtt, quanta, seed,
    });
    check("tcp::bbr", cases, |config| {
        with_bbr(Algorithm::Bbr(Bbr::new(config)))
    });
}

#[test]
fn tcp_bbr3() {
    use tcp::bbr3::Config;
    let base = Config {
        pacing_margin: 10,
        loss_threshold: 20,
        beta: 700,
        headroom: 150,
        full_loss_count: 6,
        min_probe_wait: Duration::from_us(20),
        max_probe_wait: Duration::from_us(30),
        probe_rounds: 63,
        min_rtt_window: Duration::from_us(200),
        probe_rtt: Duration::from_us(20),
        seed: 1,
    };
    let cases = each!(base => Config {
        pacing_margin, loss_threshold, beta, headroom, full_loss_count, min_probe_wait,
        max_probe_wait, probe_rounds, min_rtt_window, probe_rtt, seed,
    });
    check("tcp::bbr3", cases, |config| {
        with_bbr(Algorithm::Bbr3(Bbr3::new(config)))
    });
}

#[test]
fn tcp_window_algorithms() {
    use tcp::{Increase, LinuxCubic, Reno, cubic, vegas};
    let cases = each!(rfc_9438::PARAMETERS => cubic::Config { c, beta, fast_convergence });
    check("tcp::cubic", cases.clone(), |config| {
        with_tcp(tcp(), Algorithm::Cubic(Cubic::new(config)))
    });
    check("tcp::cubic::linux", cases, |config| {
        with_tcp(tcp(), Algorithm::LinuxCubic(LinuxCubic::new(config, true)))
    });
    for rtt in [vegas::Rtt::Min, vegas::Rtt::Mean] {
        let base = vegas::Config {
            alpha: 2,
            beta: 4,
            gamma: 1,
            rtt,
        };
        let cases = each!(base => vegas::Config { alpha, beta, gamma, rtt: none() });
        check("tcp::vegas", cases, |config| {
            let tcp = tcp::Config {
                min_rto: Duration::from_ms(1),
                ..low_2000::TCP
            };
            with_tcp(tcp, Algorithm::Vegas(Vegas::new(config)))
        });
    }
    let limits = u32::edges().into_iter();
    let limits = limits.map(|(name, limit)| (format!("abc_limit{name}"), limit));
    check("tcp::reno", limits.collect(), |limit| {
        with_tcp(tcp(), Algorithm::Reno(Reno::new(Increase::PerAck, limit)))
    });
}

#[test]
fn mptcp() {
    let config = tcp::Config {
        protective_reroute: false,
        ..tcp()
    };
    let cases = each!(mptcp::Config::new(config, 4) => mptcp::Config {
        tcp: none(), subflows, entropy: none(), reinjection,
    });
    check("mptcp", cases, |config| {
        star((), &[SHORT], |_| Mptcp::new(config, Algorithm::RENO))
    });
}

#[test]
fn paths_hermes() {
    use hermes::{Config, Decay, Hermes};
    let base = hermes_2017::hermes(BASE_RTT, SPEED);
    let decay = each!(base.decay => Decay { period, share });
    let cases = each!(base => Config {
        ecn_threshold, low_rtt, high_rtt, ecn_margin, rtt_margin, sent_threshold, rate_threshold,
        line_rate, decay: inside(decay, identity), gain, probe_interval, max_timeouts,
        loss_threshold, loss_period, reordering_window, ack_flowlet_gap,
    });
    check("paths::hermes", cases, |config| {
        leaves((), &[SHORT], |n| {
            let paths = Hermes::new(config, Random::new(1, n, 2));
            Tcp::with_paths(tcp(), linux_6_18::RENO, paths)
        })
    });
}

#[test]
fn paths_repathing() {
    let cases = each!(linux_6_18::PLB => Repathing {
        congestion_threshold, rounds, idle_rounds, suspend_after_rto,
    });
    check("paths::Repathing", cases, |config| {
        leaves((), &[SHORT], |_| {
            Tcp::with_paths(tcp(), linux_6_18::RENO, Some(config))
        })
    });
}

#[test]
fn paths_spray() {
    const SOME: Duration = Duration::from_us(10);
    let fields = [
        ("kept", within(|kept| Spraying::Reps { kept, freeze: SOME })),
        (
            "freeze",
            within(|freeze| Spraying::Reps { kept: 8, freeze }),
        ),
        (
            "probes",
            within(|probes| Spraying::Retire {
                probes,
                interval: SOME,
            }),
        ),
        (
            "interval",
            within(|interval| Spraying::Retire {
                probes: 3,
                interval,
            }),
        ),
    ];
    let of = |(field, cases): (&'static str, Cases<Spraying>)| {
        (cases.into_iter()).map(move |(name, spraying)| (format!("{field}{name}"), (spraying, 16)))
    };
    let evs = u16::edges().into_iter();
    let evs = evs.map(|(name, evs)| (format!("evs{name}"), (Spraying::Bitmap, evs)));
    let cases = fields.into_iter().flat_map(of).chain(evs);
    check("paths::Spray", cases.collect(), |(spraying, evs)| {
        let mut network = leaves((), &QUEUES, |n| {
            let spray = Spray::new(spraying, evs, Random::new(1, n, 2));
            Uet::new(htsim::uet(SPEED, 150_000), None::<Nscc>, spray)
        })?;
        // packets are lost, so that EVs are given up
        let loss = LossModel::Every(NonZeroU64::new(50).unwrap());
        network.link_from((SwitchId(0), 0)).unwrap().loss = loss;
        Ok::<_, String>(network)
    });
}

fn with_uet(config: uet::Config, control: Option<Nscc>) -> Made<Uet<Option<Nscc>>> {
    star((), &QUEUES, |number| {
        let spray = Spray::new(htsim::SPRAYING, htsim::EVS, Random::new(1, number, 2));
        Uet::new(config, control.clone(), spray)
    })
}

#[test]
fn uet_itself() {
    let early = uet::EarlyLoss {
        reordering_window: BASE_RTT,
        tail_loss_time: BASE_RTT * 2,
    };
    let early = each!(early => uet::EarlyLoss { reordering_window, tail_loss_time });
    let cases = each!(htsim::uet(SPEED, 150_000) => uet::Config {
        mss, header_size, class, rtx_class, rccc: none(), start_psn, ack_gen_trigger,
        ack_gen_min_pkt_add, rto, rto_doublings, early_loss: inside(early, Some), probe_interval,
    });
    check("uet", cases, |config| {
        with_uet(config, Some(Nscc::new(htsim::nscc(SPEED, BASE_RTT, false))))
    });
}

#[test]
fn uet_nscc() {
    for trimming in [false, true] {
        let cases = each!(htsim::nscc(SPEED, BASE_RTT, trimming) => nscc::Config {
            base_rtt, line_rate, max_wnd, target_qdelay, qa_threshold, gamma, max_md_jump, fi,
            fi_scale, eta, alpha, adjust_bytes, adjust_period, qa_gate, quick_adapt,
            fast_increase_below, delay_gain, drained_delay, average_for_invalid,
        });
        check("uet::nscc", cases, |config| {
            with_uet(htsim::uet(SPEED, 150_000), Some(Nscc::new(config)))
        });
    }
}

#[test]
fn uet_rccc() {
    for base in [
        ue_1_1::rccc(SPEED, BASE_RTT, 4_150),
        htsim::rccc(SPEED, BASE_RTT),
    ] {
        let cases = each!(base => rccc::Config {
            max_wnd, grant_size, grant_interval, splits_demand, eqds,
        });
        check("uet::rccc", cases, |rccc| {
            let config = uet::Config {
                rccc: Some(rccc),
                ..htsim::uet(SPEED, 150_000)
            };
            with_uet(config, None)
        });
    }
}

#[test]
fn program_abm() {
    let half = Alpha::new(1, 2);
    let alphas = [
        vec![],
        vec![half],
        vec![Alpha::new(0, 1)],
        vec![half; 32],
        vec![half; 33],
    ];
    let cases = each!(abm_2022::abm() => abm::Config {
        alphas: named(alphas.map(Arc::from)),
        is_unscheduled: none(), unscheduled_alpha, interval, congested: none(),
    });
    check("program::abm", cases, |config| {
        let mut network = star(Managed::new((), abm::Abm::new(config)), &[SHORT], reno)?;
        network.buffer(Buffer::new(300_000));
        Ok::<_, String>(network)
    });
}

#[test]
fn program_bfc() {
    let cases = each!(bfc_2022::BFC => bfc::Config {
        first_class, pause_threshold, pause_single, sticky_time,
        flow_table_entries: named([0, 1, 1 << 10, (1 << 20) + 1, usize::MAX]),
    });
    check("program::bfc", cases, |config| {
        star(bfc::Bfc::new(config), &bfc_2022::queues(1_048), |_| {
            Roce::new(bfc_2022::ROCE, FixedRate(Rate::of(SPEED)))
        })
    });
}

#[test]
fn program_bolt() {
    let cases = each!(bolt_2023::switch(1_048) => bolt::Config {
        congestion_threshold, mtu, notification_size, notification_class, proactive_ramp_up,
        supply_matching,
    });
    check("program::bolt", cases, |config| {
        let control = bolt_2023::bolt(SPEED, BASE_RTT, 1_048);
        with_roce(
            bolt::Bolt::new(config),
            roce(),
            roce::bolt::Bolt::new(control),
        )
    });
}

#[test]
fn program_conga() {
    let cases = each!(conga_2014::CONGA => conga::Config { period, share, bits, aging_time });
    check("program::conga", cases, |config| {
        let flowlets = flowlet::FlowletTable::new(Duration::from_us(5), 1 << 10);
        leaves(conga::Conga::new(config, flowlets), &[SHORT], reno)
    });
}

#[test]
fn program_conweave() {
    let base = conweave::Config {
        paths: 2,
        reply: Duration::from_us(8),
        inactive: Duration::from_us(300),
        path_busy: Duration::from_us(16),
        ..conweave_ns3::CONWEAVE
    };
    let cases = each!(base => conweave::Config {
        classes, paths, reply, inactive, path_busy, resume_extra, resume_default, control_class,
        control_size,
    });
    check("program::conweave", cases, |config| {
        leaves(conweave::ConWeave::new(config), &QUEUES, |_| {
            let config = roce::Config { class: 1, ..roce() };
            Roce::new(config, FixedRate(Rate::of(SPEED)))
        })
    });
}

#[test]
fn program_csig() {
    for signal in [csig::SignalType::MinAbw, csig::SignalType::MinRelativeAbw] {
        let base = csig::Csig {
            signal,
            interval: Duration::from_us(10),
        };
        let cases = each!(base => csig::Csig { signal: none(), interval });
        check("program::csig", cases, |config| {
            star(config, &[SHORT], reno)
        });
    }
}

#[test]
fn program_tables() {
    use flowlet::{FlowletTable, LetFlow};
    let gaps = Duration::edges().into_iter();
    let gaps = gaps.map(|(name, gap)| (format!("gap{name}"), (gap, 64)));
    let sizes = named([0, 1, 3, (1 << 24) + 1, usize::MAX]).into_iter();
    let sizes = sizes.map(|(name, size)| (format!("size{name}"), (Duration::from_us(1), size)));
    check(
        "program::flowlet",
        gaps.chain(sizes).collect(),
        |(gap, size)| leaves(LetFlow(FlowletTable::new(gap, size)), &[SHORT], reno),
    );
    let (samples, memory) = (u32::edges().into_iter(), u32::edges().into_iter());
    let samples = samples.map(|(name, samples)| (format!("samples{name}"), (samples, 0)));
    let memory = memory.map(|(name, memory)| (format!("memory{name}"), (0, memory)));
    check(
        "program::drill",
        samples.chain(memory).collect(),
        |(samples, memory)| leaves(drill::Drill::new(samples, memory), &[SHORT], reno),
    );
}

#[test]
fn program_infiniflow() {
    let base = infiniflow::Config {
        channels: 8,
        buffer_size: 100_000,
        qmin: 3_000,
        qmax: 6_000,
        priority_class: 1,
        update_size: 30,
    };
    let preset = infiniflow_2026::infiniflow(8, 100_000);
    let mut cases = each!(base => infiniflow::Config {
        channels, buffer_size, qmin, qmax, priority_class, update_size,
    });
    cases.push((String::new(), preset));
    check("program::infiniflow", cases, |config| {
        let program = infiniflow::InfiniFlow::new(config);
        leaves(program, &[DEEP; 32], |_| open_loop_in(2))
    });
}

fn links() -> Cases<Link> {
    let link = Link {
        retry: Some(Duration::from_us(4)),
        loss: LossModel::Every(NonZeroU64::new(50).unwrap()),
        ..LINK
    };
    each!(link => Link { speed, preamble, ifg, delay, loss: none(), retry })
}

#[test]
fn program_linkguardian() {
    use linkguardian::{Config, LinkGuardian, Reordering};
    let base = Config {
        loopback: LINK,
        ..linkguardian_2023::LINKGUARDIAN
    };
    let reordering = each!(linkguardian_2023::REORDERING_100G => Reordering {
        timeout, pause_threshold, resume_threshold,
    });
    let loopback = links().into_iter().map(|(name, link)| {
        let loss = LossModel::None;
        (
            name,
            Link {
                loss,
                retry: None,
                ..link
            },
        )
    });
    let cases = each!(base => Config {
        copies, loopback: inside(loopback.collect(), identity),
        reordering: inside(reordering, Some),
        dummies, header_size, control_size, first_class, last_class,
    });
    check("program::linkguardian", cases, |config| {
        let links = [(SwitchId(0), 0), (SwitchId(2), 0)];
        let program = LinkGuardian::new(config, &links);
        let mut network = leaves(program, &QUEUES, |_| open_loop_in(3))?;
        let loss = LossModel::Every(NonZeroU64::new(50).unwrap());
        network.link_from((SwitchId(0), 0)).unwrap().loss = loss;
        Ok::<_, String>(network)
    });
}

#[test]
fn program_mmu() {
    use mmu::{Config, Mmu, Sharing};
    let base = Config {
        size: 400_000,
        lossless: Classes::of(&[1]),
        lossy: Classes::of(&[0]),
        headroom: 20_000,
        alpha: Alpha::new(1, 1),
        is_unscheduled: |_| false,
        unscheduled_alpha: Alpha::new(1, 1),
        sharing: Sharing::Sonic {
            lossy: Alpha::new(4, 5),
        },
        xon_offset: 2_000,
        xon: 1_000,
    };
    let sharing = [
        ("lossy", within(|lossy| Sharing::Sonic { lossy })),
        (
            "gamma",
            within(|gamma| Sharing::Reverie {
                gamma,
                congested: 20_000,
            }),
        ),
        (
            "congested",
            within(|congested| Sharing::Reverie {
                gamma: 0.9,
                congested,
            }),
        ),
    ];
    let of = |(field, cases): (&'static str, Cases<Sharing>)| {
        cases
            .into_iter()
            .map(move |(name, sharing)| (format!(".{field}{name}"), sharing))
    };
    let sharing: Cases<Sharing> = sharing.into_iter().flat_map(of).collect();
    let cases = each!(base => Config {
        size: named([0, 1 << 40, (1 << 40) + 1, u64::MAX]),
        lossless, lossy,
        headroom: named([0, 1, 90_000, (1 << 40) + 1, u64::MAX]),
        alpha, is_unscheduled: none(), unscheduled_alpha,
        sharing: sharing,
        xon_offset, xon,
    });
    check("program::mmu", cases, |config| {
        let program = Managed::new((), Mmu::new(config));
        star(program, &[Queue::new(1 << 40); 32], |number| {
            open_loop_in(number as u8 % 2)
        })
    });
    let preset = vec![(String::new(), reverie_2024::reverie())];
    check("program::mmu", preset, |config| {
        let program = Managed::new((), Mmu::new(config));
        star(program, &reverie_2024::QUEUES, |_| {
            Tcp::new(reverie_2024::TCP, linux_6_18::CUBIC)
        })
    });
}

#[test]
fn program_ucmp() {
    use ucmp::{Config, Paths, Ucmp};
    type Bytes = fn(&open_loop::Header) -> u64;
    let base: Config<Bytes> = Config {
        paths: Arc::new(Paths::default()),
        alpha: 0.5,
        guard: Duration::from_ns(250),
        bytes: |_| 10_000,
    };
    let cases = each!(base => Config { paths: none(), alpha, guard, bytes: none() });
    check("program::ucmp", cases, |config| {
        let mut network = Network::with_program(1, Ucmp::new(config.clone()));
        let racks: Vec<_> = (0..8).map(|_| network.switch(Duration::ZERO)).collect();
        rotors(&mut network, &racks, 2);
        let paths = Arc::new(Paths::new(&network.circuit_schedule()).unwrap());
        network.program(Ucmp::new(Config { paths, ..config }));
        for rack in racks {
            (network.host(rack, LINK, (&QUEUES, &QUEUES), open_loop_in(1), ())).unwrap();
        }
        start(&mut network, 8);
        Ok::<_, String>(network)
    });
}

#[test]
fn program_demand() {
    use demand::{Config, DemandAware, Rack, greedy};
    let base = Config {
        controller: (SwitchId(0), 0),
        racks: Vec::new(),
        period: Duration::from_us(20),
        drain: Duration::from_us(1),
        voq_size: 1 << 20,
        control_class: 0,
        matching: greedy,
    };
    let cases = each!(base => Config {
        controller: none(), racks: none(), period, drain, voq_size, control_class,
        matching: none(),
    });
    check("program::demand", cases, |config| {
        let mut network = Network::with_program(1, DemandAware::new(config.clone()));
        let ocs = network.ocs(Duration::from_us(1));
        network.detect_loss_of_signal(ocs, WhileDown::Hold).unwrap();
        let controller = network.switch(Duration::ZERO);
        let mut racks = Vec::new();
        for number in 0..4 {
            let switch = network.switch(Duration::ZERO);
            (network.host(switch, LINK, (&QUEUES, &QUEUES), open_loop_in(1), ())).unwrap();
            network.link(controller, switch, LINK, &QUEUES).unwrap();
            let fiber = network.fiber(switch, ocs, LINK, &QUEUES, Duration::ZERO);
            racks.push(Rack {
                switch,
                control: (1, number),
                fiber: (2, fiber.unwrap()),
                uplink: None,
            });
            (network.program_input(Time::ZERO, switch, demand::Start)).unwrap();
        }
        network.management_link(controller, ocs, LINK).unwrap();
        let start_at = Time::ZERO + Duration::from_us(5);
        (network.program_input(start_at, controller, demand::Start)).unwrap();
        network.program(DemandAware::new(Config {
            controller: (controller, 4),
            racks,
            ..config
        }));
        start(&mut network, 4);
        Ok::<_, String>(network)
    });
}

/// 4 hosts at one switch, with ports like this
fn ports(link: Link, queues: &[Queue], buffer: Option<Buffer>) -> Made<OpenLoop> {
    let mut network = Network::new(1);
    if let Some(buffer) = buffer {
        network.buffer(buffer);
    }
    let switch = network.switch(Duration::ZERO);
    let own = vec![DEEP; queues.len()];
    for _ in 0..HOSTS {
        let host = network.host(switch, link, (queues, &own), open_loop_in(1), ());
        host.map_err(|error| error.to_string())?;
    }
    start(&mut network, HOSTS);
    Ok(network)
}

#[test]
fn links_and_queues() {
    check("Link", links(), |link| ports(link, &QUEUES, None));
    let marking = each!(MARKING => Marking {
        kmin, kmax, pmax, at: named([MarkAt::Enqueue, MarkAt::Port]), last_hop,
    });
    let trimming = Trimming {
        size: 64,
        class: 0,
        newest: true,
        last_hop: false,
    };
    let trimming = each!(trimming => Trimming { size, class, newest, last_hop });
    let shaper = Shaper {
        rate: Rate::gbps(50),
        burst: 10_000,
    };
    // a burst lets the longest packet through
    let shaper = each!(shaper => Shaper { rate, burst: named([0, 1_048, u32::MAX]) });
    let queues = each!(SHORT => Queue {
        size,
        marking: inside(marking, Some),
        trimming: inside(trimming, Some),
        discipline: named([QueueDiscipline::Pfabric]),
        round_robin: within(|bytes| Some(RoundRobin::Deficit(bytes))),
        shaper: inside(shaper, Some),
    });
    check("Queue", queues, |queue| {
        let mut queues = QUEUES;
        queues[1] = queue;
        ports(LINK, &queues, None)
    });
}

#[test]
fn buffers() {
    let pfc = Pfc {
        classes: Classes::of(&[1]),
        xoff: Xoff::Bytes(30_000),
        xon_offset: 2_000,
    };
    // what an `Alpha` multiplies has a limit, for a queue and for a pause
    let alpha = Alpha::new(u16::MAX, 1);
    let shares = Buffer {
        alpha: Some(alpha),
        ..Buffer::new(400_000)
    };
    let pauses = Buffer {
        pfc: Some(Pfc {
            xoff: Xoff::Free(alpha),
            ..pfc
        }),
        ..Buffer::new(400_000)
    };
    let sizes = |base: Buffer| {
        each!(base => Buffer {
            size, alpha: none(), pfc: none(), cbfc: none(), watermark: none(),
        })
    };
    let pfc = each!(pfc => Pfc {
        classes, xoff: [within(Xoff::Bytes), within(Xoff::Free)].concat(), xon_offset,
    });
    let buffers = each!(Buffer::new(400_000) => Buffer {
        size, alpha, pfc: inside(pfc, Some), cbfc: none(), watermark,
    });
    let buffers = [buffers, sizes(shares), sizes(pauses)].concat();
    check("Buffer", buffers, |buffer| {
        ports(LINK, &[DEEP; 32], Some(buffer))
    });
    // the longest packet takes less than the limit in credits of 1 byte, and 1 of the 4 KB
    let base = ue_1_1::cbfc(Classes::of(&[1]), 4_096, CreditLimit::PerClass(20_000));
    let cbfc = each!(base => Cbfc {
        classes, credit_size, overhead: named([i32::MIN, -1, 0, 1, i32::MAX]),
        limit: [within(CreditLimit::PerClass), within(CreditLimit::PerPort)].concat(),
        cf_min_timer, cc_msg_timer, latency,
    });
    let cbfc = inside(cbfc, |cbfc| Buffer {
        cbfc: Some(cbfc),
        ..Buffer::new(1 << 40)
    });
    check("Buffer.cbfc", cbfc, |buffer| {
        ports(LINK, &[DEEP; 32], Some(buffer))
    });
}
