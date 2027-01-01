//! RoCEv2 against arithmetic: pacing, go-back-N, PFC beneath it, and what each congestion
//! control settles at

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::Rate;
use margay::model::presets::ns3_datacenter_4dd55d8 as preset;
use margay::model::presets::{bolt_2023, csg_htsim_841d9e7, hpcc_2019};
use margay::model::program::telemetry::{HopMetadata, PathMetadata, Telemetry, TelemetryHeader};
use margay::model::roce::bolt::{self, Bolt};
use margay::model::roce::swift::{self, FlowScaling, Hops, Swift};
use margay::model::roce::{Config, Irn, Record, dcqcn, dctcp, hpcc, powertcp, timely};
use margay::model::roce::{CongestionControl, Feedback, FixedRate};
use margay::model::{
    self, Alpha, Buffer, Device, Flow, HostId, Link, LossModel, Network, Pfc, Queue, Roce, Speed,
    Xoff,
};
use std::num::NonZeroU64;
use std::panic::{AssertUnwindSafe, catch_unwind};

/// 100 Gb/s, 1 us, no preamble and no gap
const LINK: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
const LINE: Rate = Rate::gbps(100);
/// 1,000 bytes of payload in 1,048, which take 83.84 ns, and an ACK of 60
const CONFIG: Config = preset::roce(48, 60, false);
const PACKET: Duration = Duration::from_ps(1_048 * 80);
const ACK: Duration = Duration::from_ps(60 * 80);
/// a packet to the receiver and its ACK back, through one switch
const RTT: Duration = Duration::from_ps(2 * (1_048 + 60) * 80 + 4_000_000);

struct Ran<C: CongestionControl> {
    run: Both<Device<Roce<C>, (), Telemetry>>,
    hosts: Vec<margay::kernel::NodeId>,
    trace: Vec<(Time, Record)>,
}

/// senders 1.. to host 0 on one switch, `(start, bytes)` each. `loss`: on the links from
/// host 0, which has the ACKs, and from the first sender
fn run<C: CongestionControl + Send>(
    (config, control): (Config, C),
    flows: &[(Duration, u64)],
    (queue, buffer, loss): (Queue, Option<Buffer>, [LossModel; 2]),
    until: Time,
) -> Ran<C>
where
    C::Telemetry: Send,
{
    let mut network = Network::with_program(1, Telemetry);
    if let Some(buffer) = buffer {
        network.buffer(buffer);
    }
    let switch = network.switch(Duration::ZERO);
    let queues = [queue; 2];
    for host in 0..=flows.len() {
        let from = Link {
            loss: *loss.get(host).unwrap_or(&LossModel::None),
            ..LINK
        };
        let transport = Roce::new(config, control.clone());
        let links = [LINK, from];
        (network.host(switch, links, (&queues, &queues), transport, ())).unwrap();
    }
    for (host, (start, size)) in (1..).zip(flows) {
        let flow = Flow::new(HostId(0), 0, *size);
        network
            .start(Time::ZERO + *start, HostId(host), flow)
            .unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Both::with_checksum(inputs);
    let mut trace = Vec::new();
    run.run(until, &mut trace).unwrap();
    let transport = |(time, _, record): (Time, _, model::Record<Record, _, _>)| match record {
        model::Record::Transport(record) => Some((time, record)),
        _ => None,
    };
    Ran {
        run,
        hosts: nodes.hosts,
        trace: trace.into_iter().filter_map(transport).collect(),
    }
}

impl<C: CongestionControl + Send> Ran<C>
where
    C::Telemetry: Send,
{
    fn done(&self) -> Vec<Duration> {
        let done = |(_, record): &(Time, Record)| match record {
            Record::Completion { fct, .. } => Some(*fct),
            _ => None,
        };
        self.trace.iter().filter_map(done).collect()
    }

    /// of each flow that is done
    fn retransmits(&self) -> Vec<u32> {
        let done = |(_, record): &(Time, Record)| match record {
            Record::Completion { retransmits, .. } => Some(*retransmits),
            _ => None,
        };
        self.trace.iter().filter_map(done).collect()
    }

    fn went_back(&self) -> usize {
        self.trace.len() - self.done().len()
    }

    /// what the switch sent to the receiver, and what waits there: packets, bytes, bytes
    fn receiver(&self) -> (u64, u64, u64) {
        let port = self.run.node(margay::kernel::NodeId(0)).port(0);
        (
            port.counters().packets,
            port.counters().bytes,
            port.queue_length(),
        )
    }

    fn sender(&self, host: usize) -> &Roce<C> {
        self.run.node(self.hosts[host]).host().unwrap().transport()
    }
}

const LOSSLESS: [LossModel; 2] = [LossModel::None; 2];
const ROOMY: (Queue, Option<Buffer>, [LossModel; 2]) = (Queue::new(1 << 40), None, LOSSLESS);

const fn every(nth: u64) -> LossModel {
    LossModel::Every(NonZeroU64::new(nth).unwrap())
}

/// the link's rate, and at most this many bytes in flight
#[derive(Clone)]
struct Window(u64);

impl CongestionControl for Window {
    type Telemetry = ();

    fn start(&mut self, _: &Start) {}

    fn on_ack(&mut self, _: &Feedback<()>) {}

    fn rate(&mut self, _: Time) -> Rate {
        LINE
    }

    fn window(&self) -> Option<u64> {
        Some(self.0)
    }
}

/// at line rate packets leave back to back, at a quarter of it one in four
#[test]
fn a_flow_is_paced_at_its_rate() {
    for (rate, gap) in [(LINE, 1), (Rate::gbps(25), 4)] {
        let ran = run(
            (CONFIG, FixedRate(rate)),
            &[(Duration::ZERO, 100_000)],
            ROOMY,
            Time::MAX,
        );
        assert_eq!(ran.done(), [PACKET.times(99 * gap) + RTT]);
    }
}

/// the port of a host picks the class, not the transport: a flow of the class that goes first
/// waits for the packet on the wire alone, and the other for all of it
#[test]
fn a_flow_of_a_higher_class_goes_first() {
    let mut network = Network::<Roce<FixedRate>>::new(1);
    let switch = network.switch(Duration::ZERO);
    let queues = [Queue::new(1 << 40); 3];
    let config = Config {
        ack_class: 0,
        ..CONFIG
    };
    let hosts = [(); 3].map(|()| {
        let transport = Roce::new(config, FixedRate(LINE));
        (network.host(switch, LINK, (&queues, &queues), transport, ())).unwrap()
    });
    let half = Duration::from_ps(PACKET.as_ps() / 2);
    for (id, (class, start)) in [(2, Duration::ZERO), (1, PACKET.times(10) + half)]
        .into_iter()
        .enumerate()
    {
        let flow = Flow {
            class: Some(class),
            ..Flow::new(hosts[1 + id], id as u32, 100_000)
        };
        network.start(Time::ZERO + start, hosts[0], flow).unwrap();
    }
    let mut run = Both::with_checksum(network.build().unwrap().0);
    let mut trace = Vec::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let fct = trace.iter().map(|(.., record)| match record {
        model::Record::Transport(Record::Completion { flow, fct, .. }) => (*flow, *fct),
        _ => panic!("{record:?}"),
    });
    let fct: Vec<_> = fct.collect();
    assert_eq!(
        fct,
        [
            (1, half + PACKET.times(99) + RTT),
            (0, PACKET.times(199) + RTT)
        ]
    );
}

/// one packet in 50 is lost. after a loss the receiver answers the next packet with a NACK,
/// which is back at the sender a round trip after that packet left: until then packets are
/// sent in vain, and all of them again
#[test]
fn a_loss_sends_a_flow_back() {
    let link = (ROOMY.0, None, [LossModel::None, every(50)]);
    let ran = run(
        (CONFIG, FixedRate(LINE)),
        &[(Duration::ZERO, 60_000)],
        link,
        Time::MAX,
    );
    assert_eq!(ran.went_back(), 1);
    // the 60 packets of the flow. packet 50 is lost, 51 to 60 come too soon, and 50 to 60
    // are sent again
    let (packets, ..) = ran.receiver();
    assert_eq!(packets, 49 + 10 + 11);
    // packet 51 left after 50 others
    let nack = PACKET.times(50) + RTT;
    assert_eq!(ran.done(), [nack + PACKET.times(10) + RTT]);
    assert_eq!(ran.retransmits(), [11]);
}

/// 50 us with 3 packets or fewer in flight, and 500 us with more
const IRN: Config = Config {
    rto: Some(Duration::from_us(500)),
    irn: Some(Irn {
        bdp_cap: 1_000,
        rto_low_packets: 3,
        rto_low: Duration::from_us(50),
    }),
    ..CONFIG
};

/// the flow of the test before, and one that loses packets 20 and 40 of 45. each is sent again
/// as the NACK for the packet after it is back
#[test]
fn irn_sends_again_what_is_lost() {
    for (packets, nth, last_lost) in [(60, 50, 50), (45, 20, 40)] {
        let link = (ROOMY.0, None, [LossModel::None, every(nth)]);
        let flow = [(Duration::ZERO, packets * 1_000)];
        let ran = run((IRN, FixedRate(LINE)), &flow, link, Time::MAX);
        let lost = packets / nth;
        assert_eq!(ran.went_back(), 1);
        assert_eq!(ran.retransmits(), [lost as u32]);
        assert_eq!(ran.receiver().0, packets);
        let nack = PACKET.times(last_lost) + RTT;
        assert_eq!(ran.done(), [nack + RTT]);
    }
}

/// with every packet lost, the timer counts from the last one
#[test]
fn irn_waits_less_with_few_packets_in_flight() {
    let link = (ROOMY.0, None, [LossModel::None, every(1)]);
    for (packets, rto) in [(1, 50), (3, 50), (4, 500), (40, 500)] {
        let flow = [(Duration::ZERO, packets * 1_000)];
        let until = Time::ZERO + Duration::from_ms(1);
        let ran = run((IRN, FixedRate(LINE)), &flow, link, until);
        let last = PACKET.times(packets - 1);
        assert_eq!(ran.trace[0].0, Time::ZERO + last + Duration::from_us(rto));
    }
}

/// the first RTT carries 10 packets, and the ACK of each lets the next out
#[test]
fn irn_has_no_more_in_flight_than_its_cap() {
    let config = Config {
        irn: IRN.irn.map(|irn| Irn { bdp_cap: 10, ..irn }),
        ..IRN
    };
    let flow = [(Duration::ZERO, 100_000)];
    let ran = run((config, FixedRate(LINE)), &flow, ROOMY, Time::MAX);
    assert_eq!(ran.done(), [RTT.times(10) + PACKET.times(9)]);
}

/// the last packet of a flow is lost: only the timeout finds out. it counts from when the
/// packet left, since the last ACK came before
#[test]
fn a_loss_at_the_end_waits_for_the_timeout() {
    let link = (ROOMY.0, None, [LossModel::None, every(20)]);
    let rto = Duration::from_us(50);
    let config = Config {
        rto: Some(rto),
        ..CONFIG
    };
    let ran = run(
        (config, FixedRate(LINE)),
        &[(Duration::ZERO, 20_000)],
        link,
        Time::MAX,
    );
    assert_eq!(ran.went_back(), 1);
    let last_ack = PACKET.times(18) + RTT;
    assert_eq!(ran.done(), [last_ack + rto + RTT]);
}

/// every second ACK is lost, and the window is one packet: that of packet 2, and the last.
/// each costs a timeout, counted from when its packet left. that packet comes again and is
/// acknowledged again, though the receiver has nothing beyond it
#[test]
fn a_lost_ack_is_sent_again() {
    let rto = Duration::from_us(50);
    let config = Config {
        rto: Some(rto),
        ..CONFIG
    };
    let link = (ROOMY.0, None, [every(2), LossModel::None]);
    let ran = run(
        (config, Window(1_000)),
        &[(Duration::ZERO, 3_000)],
        link,
        Time::ZERO + Duration::from_ms(1),
    );
    assert_eq!(ran.went_back(), 2);
    assert_eq!(ran.receiver().0, 3 + 2);
    assert_eq!(ran.done(), [RTT.times(3) + rto.times(2)]);
}

/// a tenth of all packets and of all ACKs is lost, for windows of one packet to 50 and ACKs
/// for each packet or for several
#[test]
fn a_flow_ends_whatever_is_lost() {
    let tenth = LossModel::Bernoulli(u32::MAX / 10);
    let irn = Irn {
        bdp_cap: 40,
        rto_low_packets: 3,
        rto_low: Duration::from_us(10),
    };
    for (window, ack_every) in [(1_000, 1), (3_000, 1), (5_000, 3_000), (50_000, 20_000)] {
        for irn in [None, Some(irn)] {
            let config = Config {
                rto: Some(Duration::from_us(30)),
                nack_interval: Duration::from_us(10),
                cnp_with_nack: false,
                ack_every,
                irn,
                ..CONFIG
            };
            let link = (ROOMY.0, None, [tenth, tenth]);
            for size in [1, 1_000, 2_999, 60_000] {
                let flows = [(Duration::ZERO, size); 2];
                let until = Time::ZERO + Duration::from_ms(100);
                let ran = run((config, Window(window)), &flows, link, until);
                assert_eq!(ran.done().len(), 2, "{size} bytes, {window}, {config:?}");
            }
        }
    }
}

/// eight senders at line rate, a buffer of 1,900 packets for 8,000: PFC keeps every one
#[test]
fn a_lossless_class_loses_nothing() {
    let flows = [(Duration::ZERO, 1_000_000); 8];
    let buffer = |pfc| Buffer {
        pfc,
        ..Buffer::new(2_000_000)
    };
    let pfc = Pfc {
        classes: 1 << 1,
        xoff: Xoff::Free(Alpha::new(1, 16)),
        xon_offset: 0,
    };
    let lossless = (ROOMY.0, Some(buffer(Some(pfc))), LOSSLESS);
    let ran = run((CONFIG, FixedRate(LINE)), &flows, lossless, Time::MAX);
    assert_eq!((ran.went_back(), ran.done().len()), (0, 8));
    assert_eq!(ran.receiver().0, 8_000);
    let last = ran.done().into_iter().max().unwrap();
    assert_eq!(
        last,
        PACKET.times(8_000 - 1) + RTT,
        "the link to the receiver was idle"
    );
    let lossy = (ROOMY.0, Some(buffer(None)), LOSSLESS);
    let ran = run((CONFIG, FixedRate(LINE)), &flows, lossy, Time::MAX);
    assert!(ran.went_back() > 0);
}

/// two switches with four hosts each. all others send to host 4, which pauses the link between
/// the switches, and hosts 5 to 7 send the other way, so that ACKs share that link in a class
/// that is not paused. what waits out a pause leaves before what comes later, also if the
/// pause ends while an ACK is on the wire, which they often are at the length of a data packet
#[test]
fn a_paused_flow_stays_in_order() {
    let config = Config {
        ack_class: 0,
        ack_size: 1_048,
        ..CONFIG
    };
    let mut network = Network::with_program(1, Telemetry);
    network.buffer(Buffer {
        pfc: Some(Pfc {
            classes: 1 << 1,
            xoff: Xoff::Bytes(20_000),
            xon_offset: 0,
        }),
        ..Buffer::new(1 << 24)
    });
    let switches = [(); 2].map(|()| network.switch(Duration::ZERO));
    let queues = [ROOMY.0; 2];
    (network.link(switches[0], switches[1], LINK, &queues)).unwrap();
    for host in 0..8 {
        let transport = Roce::new(config, FixedRate(LINE));
        (network.host(switches[host / 4], LINK, (&queues, &queues), transport, ())).unwrap();
    }
    let incast = [0, 1, 2, 3, 5, 6, 7].map(|from| (from, 4, 0));
    for (from, to, id) in incast.into_iter().chain([(5, 0, 1), (6, 1, 1), (7, 2, 1)]) {
        let (dst, size) = (HostId(to), 500_000);
        let flow = Flow::new(dst, id, size);
        network.start(Time::ZERO, HostId(from), flow).unwrap();
    }
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(network.build().unwrap().0);
    run.run(Time::MAX, &mut trace).unwrap();
    let went_back = |(_, _, record): &(_, _, model::Record<Record>)| {
        matches!(record, model::Record::Transport(Record::GoBackN { .. }))
    };
    assert_eq!(
        (trace.len(), trace.iter().filter(|r| went_back(r)).count()),
        (10, 0)
    );
}

/// one CNP, 1 us after the start, for a sender that looks every 4 us. alpha begins at 1 and
/// is updated every microsecond without another. the cut halves the rate by alpha as it is
/// then, and 900 us later the rate goes half the way back
#[test]
fn dcqcn_cuts_when_it_looks_and_recovers_by_its_timer() {
    let mut control = dcqcn::Dcqcn::new(preset::dcqcn(LINE));
    let us = |us| Time::ZERO + Duration::from_us(us);
    let feedback = |now, marked| {
        let mut feedback = Feedback::new(now, &());
        (feedback.acknowledged, feedback.next) = (1_000, 100_000);
        (feedback.marked, feedback.rtt) = (marked, RTT);
        feedback
    };
    control.on_ack(&feedback(us(1), true));
    assert_eq!(control.rate(us(4)), LINE);
    let alpha = (1.0f64 - 1.0 / 256.0).powi(4);
    let cut = 100e9 * (1.0 - alpha / 2.0);
    let near = |rate: Rate, want: f64| (rate.0 as f64 - want).abs() < 10.0;
    assert!(
        near(control.rate(us(5)), cut),
        "{:?} {cut}",
        control.rate(us(5))
    );
    assert!((control.alpha() - alpha).abs() < 1e-12);
    assert!(near(control.rate(us(904)), cut));
    assert!(near(control.rate(us(905)), (cut + 100e9) / 2.0));
}

/// the paper's sender cuts as a CNP comes and takes no second one for 50 us
#[test]
fn dcqcn_of_the_paper_cuts_as_a_cnp_comes() {
    let config = dcqcn::Config {
        gain: 1.0 / 16.0,
        alpha_interval: Duration::from_us(55),
        cut: dcqcn::Cut::OnCnp(Duration::from_us(50)),
        clamp_target: true,
        increase_timer: Duration::from_us(55),
        fast_recovery_steps: 5,
        ..preset::dcqcn(LINE)
    };
    let mut control = dcqcn::Dcqcn::new(config);
    let us = |us| Time::ZERO + Duration::from_us(us);
    let marked = |now| {
        let mut feedback = Feedback::new(now, &());
        (feedback.acknowledged, feedback.next) = (1_000, 100_000);
        (feedback.marked, feedback.rtt) = (true, RTT);
        feedback
    };
    control.on_ack(&marked(us(1)));
    assert_eq!(control.rate(us(1)), Rate::gbps(50));
    control.on_ack(&marked(us(50)));
    assert_eq!(control.rate(us(50)), Rate::gbps(50));
    // fast recovery toward the target of 100 Gb/s
    assert_eq!(control.rate(us(56)), Rate::gbps(75));
    control.on_ack(&marked(us(60)));
    let alpha = 1.0 - 1.0 / 16.0;
    let want = 75e9 * (1.0 - alpha / 2.0);
    assert!((control.rate(us(60)).0 as f64 - want).abs() < 2.0);
}

/// HPCC holds the bottleneck at 95% and its queue near empty, and two flows share it
#[test]
fn hpcc_settles_at_its_utilization_without_a_queue() {
    let config = hpcc::Config {
        base_rtt: RTT,
        ..preset::hpcc(LINE)
    };
    let transport = (preset::roce(90, 88, true), hpcc::Hpcc::new(config));
    let flows = [(Duration::ZERO, 1 << 40), (Duration::from_us(300), 1 << 40)];
    let sent = |until| {
        let ran = run(
            transport.clone(),
            &flows,
            ROOMY,
            Time::ZERO + Duration::from_us(until),
        );
        let rates = [1, 2].map(|host| {
            let mut control = ran.sender(host).congestion(0).unwrap().clone();
            control.rate(Time::MAX).0 as f64 / 1e9
        });
        (ran.receiver(), rates)
    };
    let ((_, before, _), _) = sent(4_000);
    let ((_, after, queue), rates) = sent(5_000);
    let used = (after - before) as f64 * 8.0 / 1e-3 / 100e9;
    assert!((used - 0.95).abs() < 0.01, "{used}");
    assert!(queue < 10_000, "{queue}");
    assert!((rates[0] - rates[1]).abs() < 5.0, "{rates:?}");
}

/// PowerTCP fills the bottleneck, with a queue of a few packets
#[test]
fn powertcp_settles_near_full_with_a_short_queue() {
    let config = powertcp::Config {
        base_rtt: RTT,
        ..preset::powertcp(LINE)
    };
    let transport = (preset::roce(90, 88, true), powertcp::PowerTcp::new(config));
    let flows = [(Duration::ZERO, 1 << 40); 4];
    let sent = |until| {
        run(
            transport.clone(),
            &flows,
            ROOMY,
            Time::ZERO + Duration::from_us(until),
        )
        .receiver()
    };
    let ((_, before, _), (_, after, queue)) = (sent(2_000), sent(3_000));
    let used = (after - before) as f64 * 8.0 / 1e-3 / 100e9;
    assert!(used > 0.93, "{used}");
    assert!(queue < 20_000, "{queue}");
}

/// DCTCP as a rate keeps a queue around its threshold
#[test]
fn dctcp_keeps_its_queue_at_the_threshold() {
    let config = dctcp::Config {
        window_rtt: Some(RTT),
        ..preset::dctcp(LINE)
    };
    let transport = (CONFIG, dctcp::Dctcp::new(config));
    let marked = Queue {
        marking: Some(model::Marking {
            kmin: 60_000,
            kmax: 60_000,
            ..preset::marking(100)
        }),
        ..Queue::new(1 << 40)
    };
    let flows = [(Duration::ZERO, 1 << 40); 2];
    let ran = run(
        transport,
        &flows,
        (marked, None, LOSSLESS),
        Time::ZERO + Duration::from_ms(10),
    );
    let (_, bytes, queue) = ran.receiver();
    assert!(bytes as f64 * 8.0 / 10e-3 / 100e9 > 0.95);
    assert!(queue < 120_000, "{queue}");
}

/// an ACK whose packet left `port` of the one switch on its way after `us`, with twice what
/// the link can do in a base RTT queued behind it. the port had sent `bytes` by then
fn told<C: CongestionControl<Telemetry = PathMetadata>>(
    control: &mut C,
    (port, us, bytes): (u64, u64, u64),
) -> Rate {
    let now = Time::ZERO + Duration::from_us(us);
    let mut telemetry = PathMetadata::default();
    let queue_length = 2 * LINE.bytes(RTT);
    telemetry.add_hop(port, HopMetadata::new(now, LINK.speed, bytes, queue_length));
    let mut feedback = Feedback::new(now + LINK.delay, &telemetry);
    (feedback.acknowledged, feedback.next) = (us * 1_000, us * 1_000);
    feedback.rtt = RTT;
    control.on_ack(&feedback);
    control.rate(now)
}

/// what a link did is known from two ACKs of one path, in their order. the counters of
/// another port say nothing beside those of the first
fn learns_from_one_path<C: CongestionControl<Telemetry = PathMetadata>>(mut control: C) {
    let first = told(&mut control, (1, 100, 1_000_000));
    for other in [(2, 101, 10), (1, 102, 1_025_000), (2, 103, 25_010)] {
        assert_eq!(told(&mut control, other), first);
    }
    // older than the last of its path
    assert_eq!(told(&mut control, (2, 102, 12_510)), first);
    let slower = told(&mut control, (2, 104, 37_510));
    assert!(slower.0 < first.0, "{first:?} {slower:?}");
}

#[test]
fn telemetry_of_two_paths_is_not_compared() {
    let config = hpcc::Config {
        base_rtt: RTT,
        ..preset::hpcc(LINE)
    };
    learns_from_one_path(hpcc::Hpcc::new(config));
    let config = powertcp::Config {
        base_rtt: RTT,
        ..preset::powertcp(LINE)
    };
    learns_from_one_path(powertcp::PowerTcp::new(config));
}

/// a target of 20 us and 1 us a switch, packets of 1,000 bytes in 1,048
const SWIFT: swift::Config = swift::Config {
    line_rate: LINE,
    mss: 1_000,
    mtu: 1_048,
    initial_window: 10.0,
    additive_increase: 1.0,
    decrease_factor: 0.8,
    max_decrease: 0.5,
    min_cwnd: 0.01,
    max_cwnd: 100.0,
    base_target: Duration::from_us(20),
    hop_target: Duration::from_us(1),
    flow_scaling: None,
};

/// tells Swift of one more packet of 1,000 bytes, over three switches
struct Acks {
    swift: Swift,
    acknowledged: u64,
}

impl Acks {
    fn of(config: swift::Config) -> Acks {
        Acks {
            swift: Swift::new(config),
            acknowledged: 0,
        }
    }

    /// `at` and `rtt` in ns. the window after it
    fn ack(&mut self, at: u64, rtt: u64) -> f64 {
        let mut telemetry = Hops::default();
        for port in 0..3 {
            telemetry.add_hop(port, HopMetadata::new(Time::ZERO, LINK.speed, 0, 0));
        }
        self.acknowledged += 1_000;
        let mut feedback = Feedback::new(Time::ZERO + Duration::from_ns(at), &telemetry);
        (feedback.acknowledged, feedback.next) = (self.acknowledged, self.acknowledged);
        feedback.rtt = Duration::from_ns(rtt);
        self.swift.on_ack(&feedback);
        self.swift.cwnd()
    }
}

/// algorithm 1 of the paper by hand. the target is 23 us
#[test]
fn swift_follows_its_target() {
    let near = |a: f64, b: f64| assert!((a - b).abs() < 1e-9, "{a} {b}");
    let mut acks = Acks::of(SWIFT);
    near(acks.ack(10_000, 10_000), 10.1);
    // 23 us above it, half of the delay: a cut of 0.8 / 2. the smoothed RTT is then 14.5 us
    near(acks.ack(50_000, 46_000), 10.1 * 0.6);
    // at most one cut in a smoothed RTT, which that ACK brings to 18.4375 us
    near(acks.ack(60_000, 46_000), 10.1 * 0.6);
    near(acks.ack(68_436, 46_000), 10.1 * 0.6);
    // 0.8 * 207 / 230 is above the largest cut
    near(acks.ack(200_000, 230_000), 10.1 * 0.6 * 0.5);
    // a loss cuts by the largest, and no more than once in an RTT either
    acks.swift.on_loss(Time::ZERO + Duration::from_ns(200_001));
    near(acks.swift.cwnd(), 10.1 * 0.6 * 0.5);
    acks.swift.on_loss(Time::ZERO + Duration::from_us(400));
    near(acks.swift.cwnd(), 10.1 * 0.6 * 0.25);
    assert_eq!(acks.swift.window(), Some(1_000));
    // an increase below one packet is not divided by the window
    let mut acks = Acks::of(swift::Config {
        initial_window: 0.25,
        ..SWIFT
    });
    near(acks.ack(10_000, 10_000), 1.25);
}

/// between windows of 1/4 and 4 packets the target grows by 15 us, which makes it
/// 10 us * (1 / root of the window - 1/2): 5 us at one packet
#[test]
fn swift_raises_the_target_of_a_small_window() {
    let config = |initial_window| swift::Config {
        initial_window,
        flow_scaling: Some(FlowScaling {
            range: Duration::from_us(15),
            min_cwnd: 0.25,
            max_cwnd: 4.0,
        }),
        ..SWIFT
    };
    for (window, target) in [(4.0, 23), (9.0, 23), (1.0, 28), (0.25, 38), (0.1, 38)] {
        let after = |rtt| Acks::of(config(window)).ack(1_000_000, rtt);
        assert!(after(target * 1_000 - 1) > window, "{window}");
        assert_eq!(after(target * 1_000), window);
        assert!(after(target * 1_000 + 1) < window, "{window}");
    }
}

/// a window held at a quarter of a packet is one packet in four RTTs
#[test]
fn swift_paces_a_window_below_one_packet() {
    let quarter = swift::Config {
        initial_window: 0.25,
        min_cwnd: 0.25,
        max_cwnd: 0.25,
        ..SWIFT
    };
    let config = Config {
        reschedule: true,
        ..CONFIG
    };
    let flow = [(Duration::ZERO, 10_000)];
    let ran = run((config, Swift::new(quarter)), &flow, ROOMY, Time::MAX);
    let [fct] = ran.done()[..] else {
        panic!("one flow");
    };
    let expected = RTT.times(9 * 4 + 1);
    let off = fct.as_ps().abs_diff(expected.as_ps());
    assert!(off < 100, "{fct:?} {expected:?}");
}

/// eight flows fill the bottleneck, and the queue is what is left of the target
#[test]
fn swift_settles_at_its_target() {
    let flows = [(Duration::ZERO, 1 << 40); 8];
    let sent = |until| {
        let until = Time::ZERO + Duration::from_us(until);
        run((CONFIG, Swift::new(SWIFT)), &flows, ROOMY, until).receiver()
    };
    let (_, before, _) = sent(1_000);
    // 21 us less the RTT without a queue, at 12,500 bytes a us. each RTT adds a packet a flow
    let target = (21_000_000 - RTT.as_ps()) / 80;
    for until in [1_200, 1_600, 2_000] {
        let (_, _, queue) = sent(until);
        assert!(queue.abs_diff(target) < target / 5, "{queue} {target}");
    }
    let (_, after, _) = sent(2_000);
    assert!((after - before).abs_diff(12_500_000) < 1_048);
}

#[test]
fn an_ack_takes_its_bytes() {
    assert_eq!(RTT, PACKET.times(2) + ACK.times(2) + Duration::from_us(4));
}

#[test]
#[should_panic(expected = "takes 4294967296 packets, and 2^32 - 1 can be counted")]
fn a_flow_of_more_packets_than_can_be_counted_is_refused() {
    let flow = (Duration::ZERO, u64::from(CONFIG.mss) << 32);
    let plain = (Queue::new(u64::MAX), None, [LossModel::None; 2]);
    run((CONFIG, FixedRate(LINE)), &[flow], plain, Time::ZERO);
}

/// shares that are no part of a whole, limits in the wrong order, no rate and no payload
#[test]
fn a_congestion_control_that_cannot_be_is_refused() {
    fn refused<T>(make: impl FnOnce() -> T) -> bool {
        catch_unwind(AssertUnwindSafe(|| drop(make()))).is_err()
    }
    let (none, more) = (Rate(0), Rate::gbps(200));
    let (dcqcn, dctcp) = (hpcc_2019::dcqcn(LINE), hpcc_2019::dctcp(LINE, RTT));
    let (timely, hpcc) = (hpcc_2019::timely(LINE), hpcc_2019::hpcc(LINE, RTT));
    let (powertcp, swift) = (preset::powertcp(LINE), csg_htsim_841d9e7::swift(LINE));
    let bolt = bolt_2023::bolt(bolt_2023::SPEED, RTT, 1_048);
    for (line_rate, min_rate) in [(none, none), (LINE, more)] {
        let config = dcqcn::Config {
            line_rate,
            min_rate,
            ..dcqcn
        };
        assert!(refused(|| dcqcn::Dcqcn::new(config)));
        let config = dctcp::Config {
            line_rate,
            min_rate,
            ..dctcp
        };
        assert!(refused(|| dctcp::Dctcp::new(config)));
        let config = timely::Config {
            line_rate,
            min_rate,
            ..timely
        };
        assert!(refused(|| timely::Timely::new(config)));
        let config = hpcc::Config {
            line_rate,
            min_rate,
            ..hpcc
        };
        assert!(refused(|| hpcc::Hpcc::new(config)));
        let config = powertcp::Config {
            line_rate,
            min_rate,
            ..powertcp
        };
        assert!(refused(|| powertcp::PowerTcp::new(config)));
    }
    let line_rate = none;
    assert!(refused(|| Swift::new(swift::Config { line_rate, ..swift })));
    assert!(refused(|| Bolt::new(bolt::Config { line_rate, ..bolt })));
    for gain in [-0.1, 1.1, f64::NAN] {
        assert!(refused(|| dcqcn::Dcqcn::new(dcqcn::Config {
            gain,
            ..dcqcn
        })));
        assert!(refused(|| dctcp::Dctcp::new(dctcp::Config {
            gain,
            ..dctcp
        })));
        assert!(refused(|| timely::Timely::new(timely::Config {
            gain,
            ..timely
        })));
        assert!(refused(|| powertcp::PowerTcp::new(powertcp::Config {
            gain,
            ..powertcp
        })));
        let decrease_factor = gain;
        let config = timely::Config {
            decrease_factor,
            ..timely
        };
        assert!(refused(|| timely::Timely::new(config)));
        let max_decrease = gain;
        assert!(refused(|| Swift::new(swift::Config {
            max_decrease,
            ..swift
        })));
    }
    for none in [-0.1, f64::NAN, f64::INFINITY] {
        let target_utilization = none;
        let config = hpcc::Config {
            target_utilization,
            ..hpcc
        };
        assert!(refused(|| hpcc::Hpcc::new(config)));
        let config = powertcp::Config {
            target_utilization,
            ..powertcp
        };
        assert!(refused(|| powertcp::PowerTcp::new(config)));
        let min_current = none;
        let config = powertcp::Config {
            min_current,
            ..powertcp
        };
        assert!(refused(|| powertcp::PowerTcp::new(config)));
        for config in [
            swift::Config {
                initial_window: none,
                ..swift
            },
            swift::Config {
                additive_increase: none,
                ..swift
            },
            swift::Config {
                decrease_factor: none,
                ..swift
            },
            swift::Config {
                min_cwnd: none,
                ..swift
            },
            swift::Config {
                max_cwnd: none,
                ..swift
            },
            swift::Config {
                flow_scaling: swift.flow_scaling.map(|it| FlowScaling {
                    min_cwnd: none,
                    ..it
                }),
                ..swift
            },
        ] {
            assert!(refused(|| Swift::new(config)), "{config:?}");
        }
    }
    let low_rtt = timely.high_rtt + timely.high_rtt;
    assert!(refused(|| timely::Timely::new(timely::Config {
        low_rtt,
        ..timely
    })));
    let max_cwnd = swift.min_cwnd / 2.0;
    assert!(refused(|| Swift::new(swift::Config { max_cwnd, ..swift })));
    assert!(refused(|| dctcp::Dctcp::new(dctcp::Config {
        mss: 0,
        ..dctcp
    })));
    assert!(refused(|| Swift::new(swift::Config { mss: 0, ..swift })));
    assert!(refused(|| Bolt::new(bolt::Config { mss: 0, ..bolt })));
    // and those of the presets are not
    assert!(!refused(|| dcqcn::Dcqcn::new(dcqcn)) && !refused(|| dctcp::Dctcp::new(dctcp)));
    assert!(!refused(|| timely::Timely::new(timely)) && !refused(|| hpcc::Hpcc::new(hpcc)));
    assert!(!refused(|| powertcp::PowerTcp::new(powertcp)));
    assert!(!refused(|| Swift::new(swift)) && !refused(|| Bolt::new(bolt)));
}
