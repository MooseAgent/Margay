//! TCP against arithmetic done by hand, and DCTCP against the analysis of its paper

mod common;

use common::Both;
use margay::kernel::{Duration, Inputs, NodeId, Sequential, Time};
use margay::model::presets::{bbr_2016, dctcp_2010, rfc_9438};
use margay::model::program::{Asic, Program};
use margay::model::tcp::{
    self, Ack, Algorithm, Bbr3, Cause, Config, CongestionControl, Dctcp, EcnMode, Handshake,
    Header, IdleRestart, Increase, Pacing, Rank, Recovery, Reduction, Reno, RtoRule, Tcp, Tdn,
    Window, bbr,
    bbr3::{self, Mode},
};
use margay::model::{
    Descriptor, Device, Ecn, Flow, HostId, Link, LossModel, MarkAt, Marking, Network, NodeMap,
    Queue, Rate, Record, Speed, SwitchId, WhileDown,
};
use std::convert::Infallible;
use std::num::NonZeroU64;
use std::ops::Range;

/// a packet: 1,460 bytes of payload and 40 of headers
const PACKET: u64 = 1_500;
/// 10 Gb/s
const BYTE: Duration = Duration::from_ps(800);
const DATA: Duration = Duration::from_ps(800 * 1_500);
const ACK: Duration = Duration::from_ps(800 * 40);
const MIN_RTO: Duration = Duration::from_ms(10);

/// the paper's DCTCP, with a window that shrinks as `shrink` says and keeps `least` segments
fn sender(shrink: Reduction, least: u32) -> EcnMode {
    EcnMode::Dctcp(Dctcp {
        reduction: shrink,
        min_cwnd: least,
        ..dctcp_2010::DCTCP
    })
}

/// segments a sender keeps in the tests of each way to shrink: two where it spreads the
/// reduction, as Linux's does
fn kept(shrink: Reduction) -> u32 {
    match shrink {
        Reduction::Prr => 2,
        _ => 1,
    }
}

fn link(byte: Duration, delay: Duration) -> Link {
    Link::new(Speed::per_byte(byte), delay)
}

fn queue(packets: u64, mark_above: Option<u64>) -> [Queue; 1] {
    let mark = mark_above.map(|packets| Marking {
        kmin: packets * PACKET,
        kmax: packets * PACKET,
        pmax: Marking::ALWAYS,
        at: MarkAt::Enqueue,
        last_hop: true,
    });
    [Queue {
        marking: mark,
        ..Queue::new(packets * PACKET)
    }]
}

const ROOMY: [Queue; 1] = [Queue::new(u64::MAX)];

type Trace = Vec<(Time, NodeId, Record<tcp::Record>)>;

/// Reno where an ACK counts for the two segments a delayed one covers
const PAIRS: Algorithm = Algorithm::Reno(Reno::new(Increase::PerAck, 2));

fn growth(config: Config) -> Algorithm {
    match config.delayed_ack {
        Some(_) => PAIRS,
        None => Algorithm::RENO,
    }
}

/// one switch. senders on links of `fast`, each with one flow of `bytes` to the one
/// receiver, whose link is 10 Gb/s behind the queue `bottleneck`
struct Dumbbell {
    network: Network<Tcp>,
    receiver: HostId,
    senders: Vec<HostId>,
}

fn dumbbell(
    config: Config,
    fast: impl Into<[Link; 2]> + Copy,
    bottleneck: &[Queue],
    delay: Duration,
) -> Dumbbell {
    dumbbell_of((config, growth(config)), fast, bottleneck, delay)
}

fn dumbbell_of(
    (config, algorithm): (Config, Algorithm),
    fast: impl Into<[Link; 2]> + Copy,
    bottleneck: &[Queue],
    delay: Duration,
) -> Dumbbell {
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let slow = link(BYTE, delay);
    let receiver = network.host(
        switch,
        slow,
        (bottleneck, &ROOMY),
        Tcp::new(config, algorithm),
        (),
    );
    let senders = (0..60).map(|_| {
        let host = network.host(
            switch,
            fast,
            (&ROOMY, &ROOMY),
            Tcp::new(config, algorithm),
            (),
        );
        host.unwrap()
    });
    Dumbbell {
        senders: senders.collect(),
        receiver: receiver.unwrap(),
        network,
    }
}

impl Dumbbell {
    fn flow(&mut self, sender: u32, at: Duration, bytes: u64) {
        let flow = Flow::new(self.receiver, sender, bytes);
        let from = self.senders[sender as usize];
        self.network.start(Time::ZERO + at, from, flow).unwrap();
    }

    /// runs to the end. the trace, and the packets the bottleneck dropped
    fn finish(self) -> (Trace, u64, String) {
        let (inputs, nodes) = self.network.build().unwrap();
        let mut run = Both::with_checksum(inputs);
        let mut trace = Trace::new();
        run.run(Time::MAX, &mut trace).unwrap();
        let port = &run.node(nodes.switches[0]).port(0);
        (
            trace,
            port.counters().dropped,
            run.checksum().unwrap().to_string(),
        )
    }
}

fn done(trace: &Trace) -> Vec<(u32, u32, Duration)> {
    let done = trace.iter().filter_map(|(_, _, record)| match record {
        Record::Transport(tcp::Record::Completion {
            retransmits,
            timeouts,
            fct,
            ..
        }) => Some((*retransmits, *timeouts, *fct)),
        _ => None,
    });
    done.collect()
}

/// what each reduction for marks aimed for
fn aims(trace: &Trace) -> impl Iterator<Item = u64> + '_ {
    trace.iter().filter_map(|(_, _, record)| match record {
        Record::Transport(tcp::Record::CwndReduced {
            cause: Cause::Ecn,
            cwnd,
            ..
        }) => Some(*cwnd),
        _ => None,
    })
}

fn cuts(trace: &Trace, why: Cause) -> usize {
    let cut = |record: &&(Time, NodeId, Record<tcp::Record>)| matches!(record.2, Record::Transport(tcp::Record::CwndReduced { cause, .. }) if cause == why);
    trace.iter().filter(cut).count()
}

#[test]
fn a_window_doubles_every_round_trip() {
    let delay = Duration::from_us(5);
    // a packet out and its acknowledgement back, with nothing in the way
    let trip = DATA * 2 + ACK * 2 + delay * 4;
    let config = Config::new(MIN_RTO);
    // two segments fit the first window: the second follows the first
    let mut two = dumbbell(config, link(BYTE, delay), &ROOMY, delay);
    two.flow(0, Duration::ZERO, 2 * 1_460);
    assert_eq!(done(&two.finish().0), [(0, 0, trip + DATA)]);
    // 14 are 2, then 4, then 8. the last of the 8 leaves seven packets after the first
    let mut fourteen = dumbbell(config, link(BYTE, delay), &ROOMY, delay);
    fourteen.flow(0, Duration::ZERO, 14 * 1_460);
    let (trace, dropped, _) = fourteen.finish();
    assert_eq!(done(&trace), [(0, 0, trip * 3 + DATA * 7)]);
    assert_eq!((dropped, trace.len()), (0, 1));
    // a last segment of one byte is a packet of 41
    let mut odd = dumbbell(config, link(BYTE, delay), &ROOMY, delay);
    odd.flow(0, Duration::ZERO, 1_461);
    let short = BYTE * 41;
    assert_eq!(done(&odd.finish().0), [(0, 0, trip + short)]);
}

/// a host with a queue for ACKs and one for data sends an ACK next. with one queue for both,
/// or with ACKs in the class of the data, the ACK waits behind the data
#[test]
fn a_host_with_one_queue_sends_acks_in_turn() {
    let delay = Duration::from_us(5);
    let config = Config {
        initial_window: 20,
        class: 1,
        ..Config::new(MIN_RTO)
    };
    let fct = |of_host: &[Queue], ack_class| {
        let config = Config {
            ack_class,
            ..config
        };
        let mut network = Network::new(1);
        let switch = network.switch(Duration::ZERO);
        let two = [Queue::new(u64::MAX); 2];
        let hosts = [(); 3].map(|()| {
            let tcp = Tcp::new(config, growth(config));
            let link = link(BYTE, delay);
            (network.host(switch, link, (&two, of_host), tcp, ())).unwrap()
        });
        for (from, to, segments) in [(0, 1, 20), (2, 0, 1)] {
            let flow = Flow::new(hosts[to], 0, segments * 1_460);
            network.start(Time::ZERO, hosts[from], flow).unwrap();
        }
        let mut trace = Vec::new();
        let mut run = Sequential::new(network.build().unwrap().0);
        run.run(Time::MAX, &mut trace).unwrap();
        let of_one = trace.iter().find_map(|(_, node, record)| match record {
            Record::Transport(tcp::Record::Completion { fct, .. }) if *node == NodeId(3) => {
                Some(*fct)
            }
            _ => None,
        });
        of_one.unwrap()
    };
    // the segment comes in while the eleventh of twenty is sent
    assert_eq!(fct(&[ROOMY[0]; 2], 0), DATA * 11 + ACK * 2 + delay * 2);
    assert_eq!(fct(&ROOMY, 0), DATA * 20 + ACK * 2 + delay * 2);
    assert_eq!(fct(&[ROOMY[0]; 2], 1), DATA * 20 + ACK * 2 + delay * 2);
}

/// a first window of ten segments, of which two leave at a time: what is in flight doubles
/// from two on, as if the window did
#[test]
fn a_burst_limit_holds_a_large_window_back() {
    let delay = Duration::from_us(5);
    let trip = DATA * 2 + ACK * 2 + delay * 4;
    let config = Config {
        initial_window: 10,
        max_burst: Some(2),
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, link(BYTE, delay), &ROOMY, delay);
    network.flow(0, Duration::ZERO, 14 * 1_460);
    assert_eq!(done(&network.finish().0), [(0, 0, trip * 3 + DATA * 7)]);
}

/// every third packet of the sender is lost. of the window of four with segment 3, segments 4
/// and 5 arrive: two duplicate ACKs are too few to repair the loss. RFC 3042 has each let a new
/// segment out
#[test]
fn limited_transmit_saves_a_timeout() {
    let delay = Duration::from_us(5);
    let first_cut = |limited_transmit, receive_window| {
        let config = Config {
            initial_window: 2,
            limited_transmit,
            receive_window,
            ..Config::new(MIN_RTO)
        };
        let loss = LossModel::Every(NonZeroU64::new(3).unwrap());
        let way = link(BYTE, delay);
        let mut network = dumbbell(config, [way, Link { loss, ..way }], &ROOMY, delay);
        network.flow(0, Duration::ZERO, 20 * 1_460);
        let (trace, ..) = network.finish();
        let cause = |record: &Record<_, _>| match record {
            Record::Transport(tcp::Record::CwndReduced { cause, .. }) => Some(*cause),
            _ => None,
        };
        trace.iter().find_map(|(.., record)| cause(record)).unwrap()
    };
    assert_eq!(first_cut(false, None), Cause::Timeout);
    assert_eq!(first_cut(true, None), Cause::DupAcks);
    // the receiver has room for no more than cwnd, and for one more
    assert_eq!(first_cut(true, Some(4)), Cause::Timeout);
    assert_eq!(first_cut(true, Some(5)), Cause::DupAcks);
}

/// what cwnd has room for is not beyond it: the same flow with limited transmit and without
#[test]
fn limited_transmit_is_for_a_full_window() {
    let delay = Duration::from_us(5);
    let run = |limited_transmit| {
        let config = Config {
            initial_window: 14,
            max_burst: Some(2),
            limited_transmit,
            ..Config::new(MIN_RTO)
        };
        let loss = LossModel::Every(NonZeroU64::new(3).unwrap());
        let way = link(BYTE, delay);
        let mut network = dumbbell(config, [way, Link { loss, ..way }], &ROOMY, delay);
        network.flow(0, Duration::ZERO, 14 * 1_460);
        network.finish()
    };
    assert_eq!(run(true).0, run(false).0);
}

/// the third segment of ten is lost, and a queue marks from the fourth on. the first ACK with
/// an echo is a duplicate, and DCTCP reacts to it before the third duplicate halves cwnd
#[test]
fn an_echo_on_a_duplicate_ack_counts() {
    let delay = Duration::from_us(5);
    let fast = Link {
        loss: LossModel::Every(NonZeroU64::new(3).unwrap()),
        ..link(Duration::from_ps(80), delay)
    };
    let config = Config {
        initial_window: 10,
        ecn: sender(Reduction::Cwr, 1),
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, fast, &queue(100, Some(1)), delay);
    network.flow(0, Duration::ZERO, 10 * 1_460);
    let (trace, ..) = network.finish();
    let cut = trace.iter().filter_map(|(_, _, record)| match record {
        Record::Transport(tcp::Record::CwndReduced { cause, cwnd, .. }) => Some((*cause, *cwnd)),
        _ => None,
    });
    let cuts: Vec<_> = cut.collect();
    // two ACKs have opened it to twelve, and alpha is 0 at first
    assert_eq!(cuts[0], (Cause::Ecn, 12 * 1_460), "{cuts:?}");
    assert_eq!(cuts[1].0, Cause::DupAcks, "{cuts:?}");
}

#[test]
fn three_repeats_repair_a_loss_without_waiting() {
    // a sender ten times as fast as the link behind a queue of 20 packets: the
    // window doubles until the queue overflows
    let delay = Duration::from_us(5);
    let fast = link(Duration::from_ps(80), delay);
    let mut network = dumbbell(Config::new(MIN_RTO), fast, &queue(20, None), delay);
    network.flow(0, Duration::ZERO, 3_000 * 1_460);
    let (trace, dropped, _) = network.finish();
    let [(again, waits, took)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert!(dropped > 0, "the queue overflowed");
    assert_eq!(
        (u64::from(again), waits),
        (dropped, 0),
        "each lost segment sent again, once"
    );
    assert!(cuts(&trace, Cause::DupAcks) >= 1 && cuts(&trace, Cause::Timeout) == 0);
    // 3,000 packets take 3.6 ms on the link. the losses cost less than as much again
    assert!(took > DATA * 3_000 && took < DATA * 6_000, "{took}");
}

#[test]
fn a_lost_tail_waits_for_the_rto() {
    // twelve segments at once into a queue of four. the first four pass, and the
    // eleventh as the first leaves: one repeat, too few to show the loss of seven.
    // after the wait it starts again from the fifth, the eleventh included
    let delay = Duration::from_us(5);
    let fast = link(Duration::from_ps(80), delay);
    let config = Config {
        initial_window: 12,
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, fast, &queue(4, None), delay);
    network.flow(0, Duration::ZERO, 12 * 1_460);
    let (trace, dropped, _) = network.finish();
    let [(again, waits, took)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert_eq!((dropped, again, waits), (7, 8, 1));
    assert_eq!(cuts(&trace, Cause::Timeout), 1);
    assert!(
        took > MIN_RTO && took < MIN_RTO + Duration::from_ms(1),
        "{took}"
    );
}

/// what the bottleneck's queue did from 20 ms to 60 ms, in packets, with `flows`
/// long flows over a round trip of 100 us
struct Seen {
    most: u64,
    /// the 1st and the 99th percentile
    swing: u64,
    /// time between two reductions of a flow, in round trips with the queue's own time
    period: f64,
    /// the smallest window a reduction for marks aimed for
    least: u64,
    dropped: u64,
}

/// four cables, two packets and two acknowledgements on the wire: 100 us
fn a_tenth_of_a_millisecond() -> Duration {
    Duration::from_ps((Duration::from_us(100) - DATA * 2 - ACK * 2).as_ps() / 4)
}

fn dctcp(flows: u32, shrink: Reduction, least: u32) -> Seen {
    marked(flows, sender(shrink, least), Algorithm::RENO, BYTE)
}

/// `byte`: of the links from the senders
fn marked(flows: u32, ecn: EcnMode, algorithm: Algorithm, byte: Duration) -> Seen {
    let delay = a_tenth_of_a_millisecond();
    let config = Config {
        ecn,
        ..Config::new(MIN_RTO)
    };
    let (fast, queue) = (link(byte, delay), queue(1_000, Some(40)));
    let mut network = dumbbell_of((config, algorithm), fast, &queue, delay);
    for flow in 0..flows {
        network.flow(flow, Duration::from_us(7 * u64::from(flow)), 1 << 50);
    }
    let (inputs, nodes) = network.network.build().unwrap();
    let mut run = Sequential::new(inputs);
    let (from, to) = (
        Time::ZERO + Duration::from_ms(20),
        Time::ZERO + Duration::from_ms(60),
    );
    run.run(from, &mut ()).unwrap();
    let (mut samples, mut trace, mut now) = (Vec::new(), Trace::new(), from);
    while now < to {
        now = now + DATA;
        run.run(now, &mut trace).unwrap();
        let node: &Device<Tcp> = run.node(nodes.switches[0]);
        samples.push(node.port(0).queue_length() / PACKET);
    }
    let port = &run.node(nodes.switches[0]).port(0);
    samples.sort_unstable();
    let mean = samples.iter().sum::<u64>() as f64 / samples.len() as f64;
    let trip = 100.0 + mean * DATA.as_ps() as f64 / 1e6;
    let between = (to - from).as_ps() as f64 / 1e6 * f64::from(flows);
    Seen {
        most: samples[samples.len() - 1],
        swing: samples[samples.len() * 99 / 100] - samples[samples.len() / 100],
        period: between / cuts(&trace, Cause::Ecn) as f64 / trip,
        least: aims(&trace).min().unwrap(),
        dropped: port.counters().dropped,
    }
}

/// Alizadeh et al., SIGCOMM 2010, Section 3.3: with N flows, a threshold of K packets and
/// C x RTT packets in a round trip, the queue peaks at K + N, swings by
/// sqrt(2N(C x RTT + K)) / 2 and repeats every sqrt(2(C x RTT + K) / N) / 2 round trips
#[test]
fn the_queue_of_dctcp_follows_its_analysis() {
    let pipe = 100e-6 * 10e9 / (8.0 * PACKET as f64) + 40.0;
    for flows in [2u32, 10] {
        let seen = dctcp(flows, Reduction::Immediate, 1);
        let swing = 0.5 * (2.0 * f64::from(flows) * pipe).sqrt();
        let period = 0.5 * (2.0 * pipe / f64::from(flows)).sqrt();
        assert_eq!(seen.dropped, 0);
        assert!(
            seen.most.abs_diff(40 + u64::from(flows)) <= 1,
            "{}",
            seen.most
        );
        assert!(
            (seen.swing as f64 / swing - 1.0).abs() < 0.25,
            "{} {swing}",
            seen.swing
        );
        assert!(
            (seen.period / period - 1.0).abs() < 0.05,
            "{} {period}",
            seen.period
        );
    }
}

/// a flow whose queue marks from K packets on has the 83 packets of the pipe and K in flight then.
/// Reno halves that, grows by a segment per round trip, and does it again after as many. CUBIC
/// keeps 0.7 of it, or 0.85 of its plateau as it comes to this from below (RFC 9438, 4.6 and 4.7)
#[test]
fn a_mark_is_answered_as_a_loss() {
    let full = 100e-6 * 10e9 / (8.0 * PACKET as f64) + 41.0;
    // with PRR the queue is above K for a moment after CWR, and the next window shrinks as well
    for shrink in [Reduction::Immediate, Reduction::Cwr] {
        let ecn = EcnMode::Classic(shrink);
        // from a link as fast as the one behind the switch nothing would queue there
        let byte = Duration::from_ps(80);
        let reno = marked(1, ecn, Algorithm::RENO, byte);
        let least = reno.least as f64 / 1_460.0;
        assert_eq!((reno.dropped, reno.most.abs_diff(41) <= 1), (0, true));
        assert!(
            (least / (full / 2.0) - 1.0).abs() < 0.02,
            "{shrink:?} {least}"
        );
        // six in 40 ms, and none ends with them
        let period = reno.period / (full / 2.0);
        assert!((period - 1.0).abs() < 0.17, "{shrink:?} {period}");
        let cubic = marked(1, ecn, rfc_9438::CUBIC, byte);
        let least = cubic.least as f64 / 1_460.0;
        assert_eq!(cubic.dropped, 0);
        assert!(
            (least / (full * 0.7) - 1.0).abs() < 0.03,
            "{shrink:?} {least}"
        );
    }
}

/// what a switch has seen of one flow: each segment by its number, with its ECN field as it came
/// and CWR, and each ACK by the segments it acknowledges, with ECE
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Wire {
    Segment(u64, Ecn, bool),
    Ack(u64, bool),
}

/// marks some segments and drops others as they come for the first time, and the first `deaf` ACKs
/// with ECE
#[derive(Clone)]
struct Meddler {
    marks: &'static [u64],
    drops: &'static [u64],
    deaf: u32,
    next: u64,
}

impl Program<Header> for Meddler {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Wire;
    type Registers = ();

    fn ingress<X: Asic<Header, Self>>(&mut self, _: u32, mut packet: Descriptor, asic: &mut X) {
        let ecn = packet.ecn();
        let Some(header) = asic.header(&packet) else {
            return;
        };
        let (seen, drops) = match *header {
            Header::Data { seq, flags, .. } => {
                let number = seq / 1_460;
                let first = number >= self.next;
                self.next = self.next.max(number + 1);
                if first && self.marks.contains(&number) {
                    packet.mark();
                }
                let drops = first && self.drops.contains(&number);
                (Wire::Segment(number, ecn, flags.cwr()), drops)
            }
            Header::Ack { ack, ece, .. } => {
                let drops = ece && self.deaf > 0;
                self.deaf -= u32::from(drops);
                (Wire::Ack(ack / 1_460, ece), drops)
            }
            _ => return,
        };
        asic.record(|| seen);
        match drops {
            true => asic.drop(packet),
            false => asic.forward(packet),
        }
    }
}

/// a flow of 40 segments with a first window of 10
fn meddled_with(
    ecn: EcnMode,
    recovery: Recovery,
    meddler: Meddler,
) -> (Inputs<Device<Tcp, (), Meddler>>, NodeMap) {
    let mut network = Network::with_program(1, meddler);
    let switch = network.switch(Duration::ZERO);
    let config = Config {
        initial_window: 10,
        ecn,
        recovery,
        ..Config::new(MIN_RTO)
    };
    for _ in 0..2 {
        let there = link(BYTE, Duration::from_us(5));
        let tcp = Tcp::new(config, Algorithm::RENO);
        (network.host(switch, there, (&ROOMY, &ROOMY), tcp, ())).unwrap();
    }
    let flow = Flow::new(HostId(1), 0, 40 * 1_460);
    network.start(Time::ZERO, HostId(0), flow).unwrap();
    network.build().unwrap()
}

/// what the switch saw of it, and each reduction
fn meddled(ecn: EcnMode, recovery: Recovery, meddler: Meddler) -> (Vec<Wire>, Vec<(Cause, u64)>) {
    let mut trace = Vec::new();
    let mut run = Both::with_checksum(meddled_with(ecn, recovery, meddler).0);
    run.run(Time::MAX, &mut trace).unwrap();
    let (mut seen, mut cuts) = (Vec::new(), Vec::new());
    for (_, _, record) in trace {
        match record {
            Record::Program(wire) => seen.push(wire),
            Record::Transport(tcp::Record::CwndReduced { cause, cwnd, .. }) => {
                cuts.push((cause, cwnd / 1_460));
            }
            _ => {}
        }
    }
    (seen, cuts)
}

const QUIET: Meddler = Meddler {
    marks: &[],
    drops: &[],
    deaf: 0,
    next: 0,
};

/// segment 4 is marked, and the first 2 ACKs that say so are lost. all that follow say it as well,
/// until the first new segment after the reduction, which has CWR. DCTCP says it once, so its
/// sender never hears of the mark
#[test]
fn an_echo_lasts_until_the_sender_has_answered() {
    let meddler = Meddler {
        marks: &[4],
        deaf: 2,
        ..QUIET
    };
    for (recovery, shrink) in [
        (Recovery::NewReno, Reduction::Immediate),
        (Recovery::NewReno, Reduction::Cwr),
        (Recovery::Rack, Reduction::Cwr),
        (Recovery::Rack, Reduction::Prr),
    ] {
        let classic = EcnMode::Classic(shrink);
        let (seen, cuts) = meddled(classic, recovery, meddler.clone());
        let [(Cause::Ecn, _)] = cuts[..] else {
            panic!("{cuts:?}");
        };
        let with_cwr = |wire: &Wire| match wire {
            Wire::Segment(number, _, true) => Some(*number),
            _ => None,
        };
        let cwr: Vec<u64> = seen.iter().filter_map(with_cwr).collect();
        assert_eq!(cwr.len(), 1, "{seen:?}");
        for wire in &seen {
            if let Wire::Ack(ack, ece) = wire {
                assert_eq!(*ece, *ack > 4 && *ack <= cwr[0], "{wire:?} {cwr:?}");
            }
        }
        let dctcp = sender(Reduction::Cwr, 1);
        let once = Meddler {
            deaf: 1,
            ..meddler.clone()
        };
        assert_eq!(meddled(dctcp, recovery, once).1, []);
    }
}

/// a window of data that has a mark and a loss shrinks once. the segment that is sent again is not
/// ECN-capable, and all others are
#[test]
fn a_loss_after_a_mark_is_no_second_reason() {
    let meddler = Meddler {
        marks: &[4],
        drops: &[7],
        ..QUIET
    };
    for recovery in [Recovery::NewReno, Recovery::Rack] {
        let classic = EcnMode::Classic(Reduction::Cwr);
        let (seen, cuts) = meddled(classic, recovery, meddler.clone());
        let [(Cause::Ecn, marked), (_, lost)] = cuts[..] else {
            panic!("{recovery:?} {cuts:?}");
        };
        assert_eq!(marked, lost);
        for wire in &seen {
            if let Wire::Segment(number, ecn, _) = wire {
                let again = seen
                    .iter()
                    .filter(|other| matches!(other, Wire::Segment(n, ..) if n == number))
                    .count()
                    > 1;
                assert!(*ecn == Ecn::Ect || again && *ecn == Ecn::NotEct, "{wire:?}");
            }
        }
        let again = |wire: &&Wire| matches!(wire, Wire::Segment(7, Ecn::NotEct, _));
        assert_eq!(seen.iter().filter(again).count(), 1);
    }
}

/// one flow at its second reduction for marks, the first with a fraction marked to reduce by: what
/// the reduction aims for, the window as the reduction is made, and the window 120 us later. that is
/// less than the round trip, so no third reduction comes between
fn after_a_cut(shrink: Reduction) -> (u64, u64, u64) {
    let delay = a_tenth_of_a_millisecond();
    let config = Config {
        ecn: sender(shrink, kept(shrink)),
        ..Config::new(MIN_RTO)
    };
    // a sender ten times as fast as the link behind the switch, or nothing would queue there
    let fast = link(Duration::from_ps(80), delay);
    let mut network = dumbbell(config, fast, &queue(1_000, Some(40)), delay);
    network.flow(0, Duration::ZERO, 1 << 50);
    let (inputs, nodes) = network.network.build().unwrap();
    let mut run = Sequential::new(inputs);
    // hosts are numbered as they were made: the receiver, then the senders
    let sender = nodes.hosts[1];
    let window = |run: &Sequential<Device<Tcp>>| {
        let host = run.node(sender).host().unwrap();
        host.transport().cwnd(0).unwrap()
    };
    let (mut trace, mut now) = (Trace::new(), Time::ZERO);
    while trace.len() < 2 && now < Time::ZERO + Duration::from_ms(10) {
        now = run.next_event().unwrap();
        run.run(now, &mut trace).unwrap();
    }
    let (
        at,
        _,
        Record::Transport(tcp::Record::CwndReduced {
            cause, cwnd: aim, ..
        }),
    ) = trace[1]
    else {
        panic!("{:?}", trace[1]);
    };
    assert_eq!((at, cause), (now, Cause::Ecn));
    let as_cut = window(&run);
    run.run(at + Duration::from_us(120), &mut trace).unwrap();
    assert_eq!(trace.len(), 2);
    (aim, as_cut, window(&run))
}

/// segments 4 and 5 of a first window of 10 are marked. the first ACK with ECE does not grow
/// cwnd, and the paper's sender grows it with the next one. Linux waits until all 18 segments
/// are acknowledged that were sent before the reduction
#[test]
fn a_window_grows_after_an_echo() {
    let grows_with = |shrink| {
        let meddler = Meddler {
            marks: &[4, 5],
            ..QUIET
        };
        let ecn = EcnMode::Dctcp(Dctcp {
            initial_alpha: 1_024,
            reduction: shrink,
            ..dctcp_2010::DCTCP
        });
        let (inputs, nodes) = meddled_with(ecn, Recovery::NewReno, meddler);
        let mut run = Sequential::new(inputs);
        let (mut last, mut has_cut) = (0, false);
        while let Some(now) = run.next_event() {
            run.run(now, &mut Vec::new()).unwrap();
            let host = run.node(nodes.hosts[0]).host().unwrap();
            let Some(cwnd) = host.transport().cwnd(0) else {
                continue;
            };
            if has_cut && cwnd > last {
                return host.transport().snd_una(0).unwrap() / 1_460;
            }
            has_cut |= cwnd < last;
            last = cwnd;
        }
        panic!("no growth");
    };
    assert_eq!(grows_with(Reduction::Immediate), 6);
    assert_eq!(grows_with(Reduction::Cwr), 19);
}

/// Linux does not grow a window while what was sent before a reduction is unacknowledged
#[test]
fn a_held_window_waits_out_the_round_trip_after_a_cut() {
    let (aim, as_cut, later) = after_a_cut(Reduction::Cwr);
    assert_eq!((as_cut, later), (aim, aim));
}

/// Linux also brings the window down over the round trip (RFC 9937). the queue stays
/// above the threshold for longer, so the marks that keep coming reduce the window again
#[test]
fn a_spread_cut_comes_down_over_the_round_trip() {
    let (aim, as_cut, later) = after_a_cut(Reduction::Prr);
    assert!(as_cut > aim + 1_460, "{aim} {as_cut}");
    assert!(later >= aim && later < as_cut, "{aim} {as_cut} {later}");
    let (spread, held) = (dctcp(2, Reduction::Prr, 2), dctcp(2, Reduction::Cwr, 1));
    assert_eq!((spread.most, spread.dropped), (held.most, 0));
    assert!(
        spread.swing >= held.swing + 3,
        "{} {}",
        spread.swing,
        held.swing
    );
    // two reductions where the held window has one
    let sooner = spread.period / held.period;
    assert!(sooner > 0.7 && sooner < 0.9, "{sooner}");
}

/// cwnd of a lone flow before its first reduction for marks, in slow start, and after
fn first_cut(dctcp: Dctcp) -> (u64, u64) {
    let delay = a_tenth_of_a_millisecond();
    // a sender ten times as fast as the link behind the switch
    let fast = link(Duration::from_ps(80), delay);
    let config = Config {
        ecn: EcnMode::Dctcp(dctcp),
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, fast, &queue(1_000, Some(40)), delay);
    network.flow(0, Duration::ZERO, 1 << 50);
    let (inputs, nodes) = network.network.build().unwrap();
    let mut run = Sequential::new(inputs);
    loop {
        let sender: &Device<Tcp> = run.node(nodes.hosts[1]);
        let before = sender.host().unwrap().transport().cwnd(0).unwrap_or(0);
        let mut trace = Trace::new();
        run.run(run.next_event().unwrap(), &mut trace).unwrap();
        if let Some((_, _, Record::Transport(tcp::Record::CwndReduced { cwnd, .. }))) =
            trace.first()
        {
            return (before, *cwnd);
        }
    }
}

/// the alpha a sender starts from decides its first reduction. from none, the first
/// reduction changes nothing. from all, as Linux, the share has shrunk by 1/16 with every window
/// before the first mark, and the reduction takes between a fifth and two fifths of the window
#[test]
fn the_first_cut_takes_the_share_a_sender_starts_from() {
    let first = |initial_alpha| {
        first_cut(Dctcp {
            initial_alpha,
            ..dctcp_2010::DCTCP
        })
    };
    let (before, after) = first(0);
    assert_eq!(after, before);
    let (before, after) = first(1_024);
    assert!(
        after * 5 > before * 3 && after * 5 < before * 4,
        "{before} {after}"
    );
    // more than all is all
    assert_eq!(first(5_000), (before, after));
}

/// what a reduction takes off a cwnd in whole segments is rounded down, so that cwnd is the next
/// whole number above what it is without that
#[test]
fn a_window_can_be_a_number_of_segments() {
    let [part, whole] = [false, true].map(|whole_segments| {
        first_cut(Dctcp {
            initial_alpha: 1_024,
            whole_segments,
            ..dctcp_2010::DCTCP
        })
    });
    assert_eq!(part.0, whole.0);
    assert_ne!(part.1 % 1_460, 0);
    assert_eq!(whole.1, part.1.next_multiple_of(1_460));
}

/// the acknowledgement that starts a spread reduction lets one segment out for the one it
/// acknowledges, so the window is whole segments then, whatever fraction it had grown to
#[test]
fn a_spread_cut_starts_with_the_acknowledgement_that_brings_it() {
    let delay = a_tenth_of_a_millisecond();
    let config = Config {
        ecn: sender(Reduction::Prr, 2),
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, link(BYTE, delay), &queue(1_000, Some(40)), delay);
    for flow in 0..2 {
        network.flow(flow, Duration::from_us(7 * u64::from(flow)), 1 << 50);
    }
    let (inputs, nodes) = network.network.build().unwrap();
    let mut run = Sequential::new(inputs);
    run.run(Time::ZERO + Duration::from_ms(20), &mut ())
        .unwrap();
    let window = |run: &Sequential<Device<Tcp>>| {
        let host = run.node(nodes.hosts[1]).host().unwrap();
        host.transport().cwnd(0).unwrap()
    };
    // the first reduction of flow 0 that finds its window between two whole segments
    let (before, aim, as_cut) = loop {
        let (before, mut trace) = (window(&run), Trace::new());
        run.run(run.next_event().unwrap(), &mut trace).unwrap();
        let cut = trace.iter().find_map(|(_, _, record)| match record {
            Record::Transport(tcp::Record::CwndReduced { flow: 0, cwnd, .. }) => Some(*cwnd),
            _ => None,
        });
        match cut {
            Some(aim) if before % 1_460 != 0 => break (before, aim, window(&run)),
            _ => assert!(run.now() < Time::ZERO + Duration::from_ms(30)),
        }
    };
    assert_eq!(as_cut % 1_460, 0, "{before} {aim} {as_cut}");
    assert!(as_cut > aim && as_cut <= before, "{before} {aim} {as_cut}");
}

/// a sender keeps the segments it is set to keep when marks reduce its window: Linux's two,
/// or one. 60 flows share 123 packets here, so some sender gets to its least
#[test]
fn a_cut_leaves_the_least_window() {
    for shrink in [Reduction::Immediate, Reduction::Cwr, Reduction::Prr] {
        assert_eq!(dctcp(60, shrink, 2).least, 2 * 1_460);
        assert_eq!(dctcp(60, shrink, 3).least, 3 * 1_460);
    }
    let least = dctcp(60, Reduction::Prr, 1).least;
    assert!((1_460..2 * 1_460).contains(&least), "{least}");
    let least = dctcp(60, Reduction::Immediate, 1).least;
    assert!((1_460..2 * 1_460).contains(&least), "{least}");
    // none is one
    assert_eq!(dctcp(60, Reduction::Immediate, 0).least, least);
}

#[test]
fn a_run_repeats_on_every_executor() {
    // marks, losses and a wait in one run: three flows through a queue of 30 that marks above 10
    let run = |shrink| {
        let delay = Duration::from_us(5);
        let fast = link(Duration::from_ps(80), delay);
        let config = Config {
            initial_window: 12,
            ecn: sender(shrink, kept(shrink)),
            ..Config::new(MIN_RTO)
        };
        let mut network = dumbbell(config, fast, &queue(30, Some(10)), delay);
        for flow in 0..3 {
            network.flow(flow, Duration::from_us(u64::from(flow)), 400 * 1_460);
        }
        let (trace, dropped, checksum) = network.finish();
        assert_eq!(done(&trace).len(), 3);
        (dropped, cuts(&trace, Cause::Ecn), checksum)
    };
    let (dropped, marks, checksum) = run(Reduction::Immediate);
    assert!(dropped > 0 && marks > 0, "{dropped} {marks}");
    assert_eq!(run(Reduction::Immediate).2, checksum);
    assert_eq!(checksum, "70379d44ff672160");
    assert_eq!(run(Reduction::Cwr).2, "12fc0099f559f74a");
    assert_eq!(run(Reduction::Prr).2, "0b400ee571aaa8b0");
}

/// RFC 3168 has one reduction a window, for a loss or for marks. three flows through a queue of
/// 30 that marks above 10 lose segments and see marks in the same windows
#[test]
fn marks_do_not_cut_a_window_under_repair() {
    for shrink in [Reduction::Immediate, Reduction::Prr] {
        let delay = Duration::from_us(5);
        let fast = link(Duration::from_ps(80), delay);
        let config = Config {
            initial_window: 30,
            ecn: sender(shrink, kept(shrink)),
            ..Config::new(MIN_RTO)
        };
        let mut network = dumbbell(config, fast, &queue(30, Some(10)), delay);
        for flow in 0..3 {
            network.flow(flow, Duration::from_us(u64::from(flow)), 400 * 1_460);
        }
        let (inputs, _) = network.network.build().unwrap();
        let mut run = Sequential::new(inputs);
        let (mut repairs, mut marks) = (0, 0);
        while let Some(next) = run.next_event() {
            let mut trace = Trace::new();
            run.run(next, &mut trace).unwrap();
            for (_, node, record) in trace {
                let Record::Transport(tcp::Record::CwndReduced { flow, cause, .. }) = record else {
                    continue;
                };
                let sender: &Device<Tcp> = run.node(node);
                let repairing = sender.host().unwrap().transport().in_recovery(flow);
                match cause {
                    Cause::DupAcks | Cause::Rack => repairs += 1,
                    Cause::Ecn => {
                        // or done, with this ACK
                        assert_ne!(repairing, Some(true), "{next:?} {flow}");
                        marks += 1;
                    }
                    _ => {}
                }
            }
        }
        assert!(repairs > 0 && marks > 0, "{repairs} {marks}");
    }
}

/// after an RTO a window starts again from one segment and doubles, whatever reduction
/// came before: the first acknowledgement, a round trip later, makes it two. two flows
/// through a queue of 12 that marks above 3 lose a tail right after marks reduce the window
#[test]
fn a_wait_in_vain_ends_the_hold() {
    for shrink in [Reduction::Cwr, Reduction::Prr] {
        let delay = Duration::from_us(5);
        let fast = link(Duration::from_ps(80), delay);
        let config = Config {
            initial_window: 12,
            ecn: sender(shrink, kept(shrink)),
            ..Config::new(MIN_RTO)
        };
        let mut network = dumbbell(config, fast, &queue(12, Some(3)), delay);
        for flow in 0..2 {
            network.flow(flow, Duration::from_us(u64::from(flow)), 60 * 1_460);
        }
        let (inputs, _) = network.network.build().unwrap();
        let mut run = Sequential::new(inputs);
        let mut waits = 0;
        while let Some(next) = run.next_event() {
            let mut trace = Trace::new();
            run.run(next, &mut trace).unwrap();
            for (_, node, record) in trace {
                let cause = Cause::Timeout;
                let Record::Transport(tcp::Record::CwndReduced { flow, cause: c, .. }) = record
                else {
                    continue;
                };
                if c != cause {
                    continue;
                }
                // a round trip is four cables and a little, with nothing queued by now
                run.run(next + delay * 6, &mut ()).unwrap();
                let sender: &Device<Tcp> = run.node(node);
                let window = sender.host().unwrap().transport().cwnd(flow).unwrap();
                assert_eq!(window, 2 * 1_460, "{shrink:?} {next:?}");
                waits += 1;
            }
        }
        assert_eq!(waits, 1);
    }
}

/// megabits a second on the wire from a sender of each of three groups, over the last half
/// second of 1.5 s. two switches with a 10 Gb/s link between them and every host on 1 Gb/s: S1 (10 at the
/// first switch) and S3 (10 at the second) send to one receiver at the second, and S2 (20
/// at the first) each to a receiver of their own at the second
#[cfg(not(debug_assertions))]
fn two_bottlenecks(shrink: Reduction, least: u32, delayed: Option<Duration>) -> [f64; 3] {
    let delay = Duration::from_us(10);
    let (slow, fast) = (queue(2_666, Some(20)), queue(2_666, Some(65)));
    let config = Config {
        delayed_ack: delayed,
        ecn: sender(shrink, least),
        ..Config::new(MIN_RTO)
    };
    let mut network = Network::new(1);
    let (first, second) = (
        network.switch(Duration::ZERO),
        network.switch(Duration::ZERO),
    );
    network
        .link(first, second, link(BYTE, delay), &fast)
        .unwrap();
    let mut hosts = |switch, count: u32| -> Vec<HostId> {
        let link = link(BYTE * 10, delay);
        let host = |_| network.host(switch, link, (&slow, &ROOMY), Tcp::new(config, PAIRS), ());
        (0..count).map(host).collect::<Result<_, _>>().unwrap()
    };
    let (s1, s2) = (hosts(first, 10), hosts(first, 20));
    let (s3, r1, r2) = (hosts(second, 10), hosts(second, 1), hosts(second, 20));
    let pairs = s1.iter().chain(&s3).map(|from| (from, &r1[0]));
    for (number, (from, to)) in (0..).zip(pairs.chain(s2.iter().zip(&r2))) {
        let flow = Flow::new(*to, 0, 1 << 50);
        let at = Time::ZERO + Duration::from_ms(5 * number);
        network.start(at, *from, flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Sequential::new(inputs);
    // hosts are numbered as they were made: S1, S2, S3, then the receivers
    let sent = |run: &Sequential<Device<Tcp>>| -> Vec<u64> {
        let host = |host: &NodeId| run.node(*host).host().unwrap().port(0).counters().bytes;
        nodes.hosts[..40].iter().map(host).collect()
    };
    run.run(Time::ZERO + Duration::from_s(1), &mut ()).unwrap();
    let before = sent(&run);
    run.run(Time::ZERO + Duration::from_ms(1_500), &mut ())
        .unwrap();
    let rates = sent(&run).into_iter().zip(before);
    let megabits = |(after, before): (u64, u64)| (after - before) as f64 * 16.0 / 1e6;
    let rates: Vec<f64> = rates.map(megabits).collect();
    let mean = |rates: &[f64]| rates.iter().sum::<f64>() / rates.len() as f64;
    [mean(&rates[..10]), mean(&rates[10..30]), mean(&rates[30..])]
}

/// Alizadeh et al., SIGCOMM 2010, Section 4.1 and Figure 17, measured on a testbed: a
/// sender of S1 gets 46 Mb/s, one of S3 54 and one of S2 about 475. the flows of S1 cross
/// both bottlenecks and get less than those of S3, which cross one. too long for a debug build
#[cfg(not(debug_assertions))]
#[test]
fn two_bottlenecks_share_as_the_dctcp_paper_measured() {
    let near = |shrink, least, delayed| {
        let [s1, s2, s3] = two_bottlenecks(shrink, least, delayed);
        assert!((s1 / 46.0 - 1.0).abs() < 0.05, "{shrink:?} {s1}");
        assert!((s3 / 54.0 - 1.0).abs() < 0.05, "{shrink:?} {s3}");
        assert!((s2 / 475.0 - 1.0).abs() < 0.02, "{shrink:?} {s2}");
    };
    near(Reduction::Immediate, 1, None);
    near(Reduction::Prr, 2, None);
    // the testbed's receivers acknowledged every second segment: a sender must keep two
    let wait = Some(Duration::from_ms(1));
    near(Reduction::Prr, 2, wait);
    near(Reduction::Immediate, 2, wait);
}

/// a window here is one or two segments. a sender that marks have reduction to one segment has
/// one out, and its ACK waits for the receiver's timer: the flows across both
/// bottlenecks, which see the most marks, get less than half of what the testbed measured.
/// with two segments kept, the second brings the ACK
#[cfg(not(debug_assertions))]
#[test]
fn a_window_of_one_segment_waits_for_delayed_answers() {
    let [s1, _, s3] = two_bottlenecks(Reduction::Immediate, 1, Some(Duration::from_ms(1)));
    assert!(s1 < 23.0 && s3 > 70.0, "{s1} {s3}");
}

/// RFC 1122: a receiver may acknowledge every second segment, and must not hold an ACK long.
/// one ACK for two segments opens the window by both
#[test]
fn a_receiver_answers_every_second_segment() {
    let (delay, wait) = (Duration::from_us(5), Duration::from_ms(1));
    let trip = DATA * 2 + ACK * 2 + delay * 4;
    let config = Config {
        delayed_ack: Some(wait),
        ..Config::new(MIN_RTO)
    };
    let took = |segments: u64| {
        let mut network = dumbbell(config, link(BYTE, delay), &ROOMY, delay);
        network.flow(0, Duration::ZERO, segments * 1_460);
        done(&network.finish().0)
    };
    // one segment is acknowledged when the wait is over
    assert_eq!(took(1), [(0, 0, trip + wait)]);
    // the second of two follows the first, and its ACK is for both
    assert_eq!(took(2), [(0, 0, trip + DATA)]);
    // that ACK lets the third out, which waits alone
    assert_eq!(took(3), [(0, 0, trip * 2 + DATA + wait)]);
    // and the fourth with it: the two are acknowledged as the fourth arrives
    assert_eq!(took(4), [(0, 0, trip * 2 + DATA * 2)]);
    // seven: an ACK for two opens the window by two. 3 to 6 follow the first ACK and
    // the seventh follows the ACK for 3 and 4, alone
    assert_eq!(took(7), [(0, 0, trip * 3 + DATA * 2 + wait)]);
    // a first window of one: the first waits alone, and its ACK lets out a pair
    let one = Config {
        initial_window: 1,
        ..config
    };
    let mut network = dumbbell(one, link(BYTE, delay), &ROOMY, delay);
    network.flow(0, Duration::ZERO, 3 * 1_460);
    assert_eq!(done(&network.finish().0), [(0, 0, trip * 2 + DATA + wait)]);
}

/// RFC 5681: a segment out of order is acknowledged at once, so that three duplicate ACKs still
/// find a loss while receivers acknowledge every second segment in order
#[test]
fn delayed_answers_do_not_delay_repeats() {
    let delay = Duration::from_us(5);
    let fast = link(Duration::from_ps(80), delay);
    let config = Config {
        delayed_ack: Some(Duration::from_ms(1)),
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, fast, &queue(20, None), delay);
    network.flow(0, Duration::ZERO, 3_000 * 1_460);
    let (trace, dropped, _) = network.finish();
    let [(again, waits, took)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert!(dropped > 0, "the queue overflowed");
    assert_eq!((u64::from(again), waits), (dropped, 0));
    assert!(cuts(&trace, Cause::DupAcks) >= 1 && cuts(&trace, Cause::Timeout) == 0);
    // a recovery that waited for a receiver's timer would add its millisecond each time
    assert!(took > DATA * 3_000 && took < DATA * 6_000, "{took}");
}

/// DCTCP's receiver (the paper's Figure 10): when a segment is marked and the one held is
/// not, the one held is acknowledged at once and unmarked, so that the sender counts each.
/// four segments leave a fast sender together. the first finds the queue empty and the
/// other three find it in use: marked. the first is acknowledged as the second arrives, the
/// second and third together as the third arrives, and the fourth after the wait
#[test]
fn an_answer_does_not_wait_when_the_mark_changes() {
    let (delay, wait) = (Duration::from_us(5), Duration::from_ms(1));
    let fast = Duration::from_ps(80);
    let config = Config {
        initial_window: 4,
        delayed_ack: Some(wait),
        ecn: EcnMode::Dctcp(dctcp_2010::DCTCP),
        ..Config::new(MIN_RTO)
    };
    let four = || {
        let mut network = dumbbell(config, link(fast, delay), &queue(1_000, Some(0)), delay);
        network.flow(0, Duration::ZERO, 4 * 1_460);
        network
    };
    let (trace, ..) = four().finish();
    // to the switch behind the sender's link, then one after another to the receiver,
    // and an ACK back over both links
    let third = fast * 1_500 + DATA * 3 + delay * 2;
    let back = ACK + fast * 40 + delay * 2;
    assert_eq!(causes(&trace, 0), [(Time::ZERO + third + back, Cause::Ecn)]);
    assert_eq!(done(&trace), [(0, 0, third + DATA + wait + back)]);
    // the ACK for the first is for the first alone: it opens the window from 4 to 5
    let (inputs, nodes) = four().network.build().unwrap();
    let mut run = Sequential::new(inputs);
    run.run(Time::ZERO + (third - DATA + back), &mut ())
        .unwrap();
    let sender: &Device<Tcp> = run.node(nodes.hosts[1]);
    let window = sender.host().unwrap().transport().cwnd(0).unwrap();
    assert_eq!(window, 5 * 1_460);
}

/// when each reduction of `flow` came, and why
fn causes(trace: &Trace, flow: u32) -> Vec<(Time, Cause)> {
    let cut = |(time, _, record): &(Time, NodeId, Record<tcp::Record>)| match record {
        Record::Transport(tcp::Record::CwndReduced {
            flow: of, cause, ..
        }) if *of == flow => Some((*time, *cause)),
        _ => None,
    };
    trace.iter().filter_map(cut).collect()
}

#[test]
fn a_second_wait_counts_from_the_last_answer() {
    // six segments into a queue of one: of two segments sent together the second is lost.
    // 0 passes and 1 is lost, 2 passes and 3 is lost: one repeat, then the wait. 1 again
    // repairs through 2. then 3 passes and 4 is lost, 5 passes: one repeat, and a second wait
    let delay = Duration::from_us(5);
    let fast = link(Duration::from_ps(80), delay);
    let mut network = dumbbell(Config::new(MIN_RTO), fast, &queue(1, None), delay);
    network.flow(0, Duration::ZERO, 6 * 1_460);
    let (trace, dropped, _) = network.finish();
    // a packet out and its acknowledgement back: fast link, slow link, and back
    let trip = Duration::from_ps(80 * 1_500) + DATA + ACK + Duration::from_ps(80 * 40) + delay * 4;
    // the first wait starts at the ACK to segment 0. the second starts at the ACK to
    // segment 3, two trips after the first ended, and is as long: an ACK undoes the doubling
    let first = Time::ZERO + trip + MIN_RTO;
    let second = first + trip * 2 + MIN_RTO;
    assert_eq!(
        causes(&trace, 0),
        [(first, Cause::Timeout), (second, Cause::Timeout)]
    );
    assert_eq!(done(&trace), [(3, 2, second + trip - Time::ZERO)]);
    assert_eq!(dropped, 3);
}

#[test]
fn a_wait_sends_again_only_what_is_missing() {
    // nine segments at twice the speed of the link into a queue of four: 6 and 8 are lost,
    // and 7 arrives. after the wait 6 goes again, its ACK covers 7, and 8 follows
    let delay = Duration::from_us(5);
    let fast = link(Duration::from_ps(400), delay);
    let config = Config {
        initial_window: 10,
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, fast, &queue(4, None), delay);
    network.flow(0, Duration::ZERO, 9 * 1_460);
    let (trace, dropped, _) = network.finish();
    let [(again, waits, _)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert_eq!((dropped, again, waits), (2, 2, 1));
}

#[test]
fn patience_doubles_while_nothing_answers() {
    let delay = Duration::from_us(5);
    let mut network = dumbbell(Config::new(MIN_RTO), link(BYTE, delay), &ROOMY, delay);
    // the switch drops what it has for the receiver
    let to_receiver = (SwitchId(0), 0);
    (network.network)
        .tx_down(Time::ZERO, to_receiver, Time::MAX, WhileDown::Drop)
        .unwrap();
    network.flow(0, Duration::ZERO, 1_460);
    let (inputs, _) = network.network.build().unwrap();
    let mut run = Both::new(inputs);
    let mut trace = Trace::new();
    run.run(Time::ZERO + Duration::from_ms(100), &mut trace)
        .unwrap();
    let at = |ms| (Time::ZERO + Duration::from_ms(ms), Cause::Timeout);
    assert_eq!(causes(&trace, 0), [at(10), at(30), at(70)]);
}

/// a link is down as 32 segments leave, and at the first RTO. the window doubles every RTT after the
/// second one, up to 16: that RTO does not halve it again (RFC 5681, 3.1)
#[test]
fn one_rto_after_another_halves_once() {
    let config = Config {
        initial_window: 32,
        ..Config::new(MIN_RTO)
    };
    let even = link(BYTE, Duration::from_us(25));
    let mut tcp = dumbbell(config, even, &ROOMY, Duration::from_us(25));
    let port = (tcp.senders[0], 0);
    let up = Time::ZERO + MIN_RTO * 2;
    (tcp.network.tx_down(Time::ZERO, port, up, WhileDown::Drop)).unwrap();
    tcp.flow(0, Duration::ZERO, 1 << 50);
    let (inputs, nodes) = tcp.network.build().unwrap();
    let (mut run, mut trace) = (Both::new(inputs), Trace::new());
    let rtt = Duration::from_us(100) + (DATA + ACK) * 2;
    let windows = [1, 2, 3, 4].map(|trips| {
        let at = Time::ZERO + MIN_RTO * 3 + rtt * trips;
        run.run(at + DATA * 16, &mut trace).unwrap();
        let sender = run.node(nodes.hosts[1]).host().unwrap().transport();
        sender.cwnd(0).unwrap() / 1_460
    });
    assert_eq!(cuts(&trace, Cause::Timeout), 2);
    assert_eq!(windows, [2, 4, 8, 16]);
}

#[test]
fn repeats_after_a_wait_do_not_cut() {
    // RFC 6582: after an RTO, three duplicate ACKs start no recovery until all that was sent
    // before the wait is acknowledged. two flows of 20 segments into a queue of two, 300 ns apart:
    // flow 1 waits, gets its three duplicate ACKs, and has to wait again
    let delay = Duration::from_ns(500);
    let fast = link(Duration::from_ps(8), delay);
    let config = Config {
        initial_window: 8,
        ..Config::new(MIN_RTO)
    };
    let mut network = dumbbell(config, fast, &queue(2, None), delay);
    network.flow(0, Duration::ZERO, 20 * 1_460);
    network.flow(1, Duration::from_ns(300), 20 * 1_460);
    let (trace, _, _) = network.finish();
    let why: Vec<Cause> = causes(&trace, 1).iter().map(|(_, cause)| *cause).collect();
    assert_eq!(why, [Cause::Timeout, Cause::Timeout, Cause::DupAcks]);
    assert_eq!(causes(&trace, 0).len(), 2);
}

/// one long flow, 30 ms each way at 100 Gb/s: a round trip of 60 ms with nothing queued.
/// the link from the sender loses every packet whose count is a multiple of `one_in`.
/// every reduction in the first 400 s: when, in round trips, and the window it leaves
fn reductions(config: Config, growth: Algorithm, one_in: u64) -> Vec<(f64, u64)> {
    let byte = Duration::from_ps(80);
    let way = link(byte, Duration::from_ms(15));
    let loss = LossModel::Every(NonZeroU64::new(one_in).unwrap());
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let tcp = || Tcp::new(config, growth);
    let receiver = network.host(switch, way, (&ROOMY, &ROOMY), tcp(), ());
    let links = [way, Link { loss, ..way }];
    let sender = network.host(switch, links, (&ROOMY, &ROOMY), tcp(), ());
    let flow = Flow::new(receiver.unwrap(), 0, 1 << 50);
    network.start(Time::ZERO, sender.unwrap(), flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut run = Sequential::new(inputs);
    let mut trace = Trace::new();
    run.run(Time::ZERO + Duration::from_s(400), &mut trace)
        .unwrap();
    assert_eq!(cuts(&trace, Cause::Timeout), 0);
    let packet = u64::from(config.mss + config.header_size);
    let trip = Duration::from_ms(60) + byte * (2 * packet + 2 * u64::from(config.header_size));
    let cut = |(time, _, record): &(Time, NodeId, Record<tcp::Record>)| match record {
        Record::Transport(tcp::Record::CwndReduced { cwnd, .. }) => {
            Some((time.as_ps() as f64 / trip.as_ps() as f64, *cwnd))
        }
        _ => None,
    };
    trace.iter().filter_map(cut).collect()
}

/// that flow with Reno, from its 15th reduction on: the round trips between two
/// reductions, least and most, the window a reduction leaves, and the segments that arrive
/// in a round trip times the root of the loss rate, which is the C of Mathis et al.
fn sawtooth(config: Config, growth: Algorithm, one_in: u64) -> ((f64, f64), u64, f64) {
    let reductions = reductions(config, growth, one_in);
    let (at, left): (Vec<f64>, Vec<u64>) = reductions.into_iter().skip(15).unzip();
    assert!(left.iter().all(|window| *window == left[0]), "{left:?}");
    let between = || at.windows(2).map(|pair| pair[1] - pair[0]);
    // of the packets of a cycle one is lost, and one is that one sent again
    let arrived = (at.len() - 1) as f64 * (one_in - 1) as f64;
    let c = arrived / (at[at.len() - 1] - at[0]) / (one_in as f64).sqrt();
    let between = (
        between().fold(f64::MAX, f64::min),
        between().fold(0.0, f64::max),
    );
    (between, left[0], c)
}

/// Mathis, Semke, Mahdavi and Ott, CCR 1997: with one packet in 1/p lost, a flow sends
/// C / sqrt(p) segments a round trip, and C is sqrt(3/2) when every packet is acknowledged
/// and sqrt(3/4) when every second is (their Table 1). that is a sawtooth without rounds.
/// with rounds, and a loss every 1,000 packets: a reduction finds 50 segments unacknowledged and
/// leaves 25. the round of recovery sends 25, the next 25 rounds send 25 to 49, and the round
/// the next loss is in sends 50: 1,000 packets in 27 round trips, and C is 999 / 27 /
/// sqrt(1,000), or 1.170 against 1.225
#[test]
fn a_loss_every_thousand_packets_gives_the_sawtooth_of_the_square_root_law() {
    let config = Config::new(Duration::from_s(1));
    let ((least, most), left, every) = sawtooth(config, Algorithm::RENO, 1_000);
    assert!((least - 27.0).abs() < 1e-3 && (most - 27.0).abs() < 1e-3);
    assert_eq!(left, 25 * 1_460);
    assert!(
        (every - 999.0 / 27.0 / 1_000f64.sqrt()).abs() < 1e-4,
        "{every}"
    );
    // the law has no segment size in its C
    let small = Config { mss: 536, ..config };
    let (_, left, c) = sawtooth(small, Algorithm::RENO, 1_000);
    assert_eq!(left, 25 * 536);
    assert!((c / every - 1.0).abs() < 1e-4, "{c}");
    // every second packet acknowledged, each acknowledgement counted once: the window
    // grows half as fast, and C falls by about the root of two
    let delayed = Config {
        delayed_ack: Some(Duration::from_ms(40)),
        ..config
    };
    let (_, _, c) = sawtooth(delayed, Algorithm::RENO, 1_000);
    assert!((0.66..0.72).contains(&(c / every)), "{c}");
    // counted for the two segments it covers, as RFC 3465 allows: as fast as before
    let (_, _, c) = sawtooth(delayed, PAIRS, 1_000);
    assert!((0.98..1.0).contains(&(c / every)), "{c}");
}

/// RFC 9438: from a reduction that found a window of W_max segments, CUBIC's window is
/// 0.4 (t - K)^3 + W_max after t seconds, where K is the cube root of 0.3 W_max / 0.4.
/// with one packet in 30,000 lost that is above what Reno would have. from each
/// reduction, the time that function takes to send 30,000 packets, by its integral, and
/// the window it has then: the next reduction comes within 2% of that time and finds a
/// window within 1% of that one
#[cfg(not(debug_assertions))]
#[test]
fn cubic_follows_its_window_function_from_loss_to_loss() {
    use margay::model::presets::rfc_9438;
    let config = Config::new(Duration::from_s(1));
    let reductions = reductions(config, rfc_9438::CUBIC_ALONE, 30_000);
    assert!(reductions.len() > 40, "{}", reductions.len());
    let rtt = 0.06 + 80e-12 * (2.0 * 1_500.0 + 2.0 * 40.0);
    // seconds until the function has sent `packets` from `w_max`, and its window then
    let stage = |w_max: f64, packets: f64| {
        let k = (w_max * 0.3 / 0.4).cbrt();
        let sent = |t: f64| (w_max * t + 0.1 * ((t - k).powi(4) - k.powi(4))) / rtt;
        let (mut low, mut high) = (0.0, 100.0 * k);
        for _ in 0..100 {
            let middle = (low + high) / 2.0;
            match sent(middle) < packets {
                true => low = middle,
                false => high = middle,
            }
        }
        (low, w_max + 0.4 * (low - k).powi(3))
    };
    // a reduction leaves 0.7 of the window it found
    let found = |left: u64| left as f64 / 0.7 / 1_460.0;
    for pair in reductions[10..].windows(2) {
        let (took, next) = stage(found(pair[0].1), 30_000.0);
        let seen = (pair[1].0 - pair[0].0) * rtt;
        assert!((seen / took - 1.0).abs() < 0.02, "{seen} s for {took} s");
        let window = found(pair[1].1);
        assert!((window / next - 1.0).abs() < 0.01, "{window} for {next}");
    }
    // far from the 1.054 (RTT / p)^0.75 = 291 segments of the RFC's section 5, which is
    // where this sequence ends: after 60 losses the flow is still above it
    let last = found(reductions[reductions.len() - 1].1) * 0.925;
    assert!((300.0..360.0).contains(&last), "{last}");
}

/// with one packet in 1,000 lost at a round trip of 60 ms the cubic function is below
/// what Reno would have, and CUBIC has Reno's window: 4.3: the same segments a round
/// trip as Reno, within 3%. 4.3 counts the segments an ACK acknowledges, so a receiver
/// that ACKs every second one slows CUBIC no more than that, where it takes three tenths
/// from a Reno that counts each ACK once
#[test]
fn cubic_is_no_slower_than_reno_where_reno_is_faster() {
    use margay::model::presets::rfc_9438;
    let config = Config::new(Duration::from_s(1));
    let delayed = Config {
        delayed_ack: Some(Duration::from_ms(40)),
        ..config
    };
    let rate = |config, growth| {
        let reductions = reductions(config, growth, 1_000);
        let (first, last) = (reductions[10].0, reductions[reductions.len() - 1].0);
        (reductions.len() - 11) as f64 * 999.0 / (last - first)
    };
    let reno = rate(config, Algorithm::RENO);
    assert!((reno - 37.0).abs() < 0.01, "{reno}");
    for config in [config, delayed] {
        let cubic = rate(config, rfc_9438::CUBIC_ALONE);
        assert!((cubic / reno - 1.0).abs() < 0.03, "{cubic}");
    }
    let reno = rate(delayed, Algorithm::RENO) / reno;
    assert!((0.66..0.72).contains(&reno), "{reno}");
}

/// percent used, from 100 s to 400 s, of a link of 155 Mb/s that `flows` long flows share
/// behind a buffer of `buffer` packets. round trips are uniform from 80 ms to 120 ms and
/// flows start over the first 20 s: `examples/appenzeller_2004.rs`
#[cfg(not(debug_assertions))]
fn used(flows: u32, buffer: u64) -> f64 {
    use margay::model::Random;
    use margay::model::presets::appenzeller_2004::{MIN_RTO, PACKET_SIZE, SPEED};
    let short = Duration::from_ms(1);
    let fast = Duration::from_ps(8_000);
    let queue = [Queue::new((buffer + 1) * PACKET_SIZE)];
    let config = Config::new(MIN_RTO);
    let mut network = Network::new(1);
    let (near, far) = (
        network.switch(Duration::ZERO),
        network.switch(Duration::ZERO),
    );
    network
        .link(near, far, Link::new(SPEED, short), &queue)
        .unwrap();
    let receiver = network.host(
        far,
        link(fast, short),
        (&ROOMY, &ROOMY),
        Tcp::new(config, Algorithm::RENO),
        (),
    );
    let mut random = Random::new(1, u32::MAX, 0);
    for id in 0..flows {
        let trip = Duration::from_ms(80) + Duration::from_us(random.below(40_001));
        let cable = Duration::from_ps(trip.as_ps() / 2) - short - short;
        let sender = network.host(
            near,
            link(fast, cable),
            (&ROOMY, &ROOMY),
            Tcp::new(config, Algorithm::RENO),
            (),
        );
        let flow = Flow::new(receiver.unwrap(), id, 1 << 50);
        let start = Time::ZERO + Duration::from_us(random.below(20_000_000));
        network.start(start, sender.unwrap(), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run = Sequential::new(inputs);
    let mut bytes = |until: u64| {
        run.run(Time::ZERO + Duration::from_s(until), &mut ())
            .unwrap();
        let node: &Device<Tcp> = run.node(nodes.switches[0]);
        node.port(0).counters().bytes
    };
    let (before, after) = (bytes(100), bytes(400));
    let busy = SPEED.time(after - before);
    busy.as_ps() as f64 / Duration::from_s(300).as_ps() as f64 * 100.0
}

/// Appenzeller, Keslassy and McKeown, SIGCOMM 2004: n long flows keep a link busy behind a
/// buffer of RTT x C / sqrt(n) packets, which is 129 for 100 flows and 64 for 400. half of
/// it is not enough. the numbers beside margay's are those of ns-2.35 on this scenario
/// with the same rules (`reproductions/appenzeller-2004/ns-2.tcl`)
#[cfg(not(debug_assertions))]
#[test]
fn many_flows_fill_a_line_behind_a_small_buffer_as_in_ns_2() {
    for (flows, buffer, ns_2) in [(100, 64, 90.56), (100, 129, 98.12), (400, 64, 99.50)] {
        let used = used(flows, buffer);
        assert!((used - ns_2).abs() < 1.0, "{flows} {buffer}: {used}");
    }
}

/// segments that the one flow of a run sent again, timeouts, and its flow completion time
fn ended(tcp: Dumbbell) -> (u32, u32, Duration) {
    let (trace, ..) = tcp.finish();
    let done = trace.iter().find_map(|(.., record)| match record {
        Record::Transport(tcp::Record::Completion {
            retransmits,
            timeouts,
            fct,
            ..
        }) => Some((*retransmits, *timeouts, *fct)),
        _ => None,
    });
    done.unwrap()
}

/// how a flow of `segments` in one window ended when every `nth` packet of its sender is
/// lost
fn repaired(recovery: Recovery, segments: u32, nth: u64) -> (u32, u32, Duration) {
    let config = Config {
        initial_window: segments,
        recovery,
        ..Config::new(MIN_RTO)
    };
    let fast = link(BYTE, Duration::from_us(25));
    let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(25));
    let from = tcp.network.link_from((tcp.senders[0], 0)).unwrap();
    from.loss = LossModel::Every(NonZeroU64::new(nth).unwrap());
    tcp.flow(0, Duration::ZERO, u64::from(segments) * 1_460);
    ended(tcp)
}

/// segments 10 and 20 of 25 are lost. NewReno learns of the second from the ACK of the
/// first, an RTT later. SACK shows both at once
#[test]
fn sack_repairs_a_window_in_one_rtt() {
    let (again, timeouts, newreno) = repaired(Recovery::NewReno, 25, 10);
    assert_eq!((again, timeouts), (2, 0));
    let (again, timeouts, rack) = repaired(Recovery::Rack, 25, 10);
    assert_eq!((again, timeouts), (2, 0));
    assert!(
        rack + Duration::from_us(90) < newreno,
        "{rack:?} {newreno:?}"
    );
    // the count has nothing new to send, and sends 7 again of which 2 were lost. so the second
    // goes before anything shows its loss
    let sack = rack - BYTE * (2 * 1_500);
    assert_eq!(repaired(Recovery::Sack, 25, 10), (7, 0, sack));
}

/// one flow of one segment over four cables of 25 us, with a handshake. the link of its sender loses
/// all before `silent`
fn opened(handshake: Option<Handshake>, silent: Duration) -> Dumbbell {
    let config = Config {
        handshake,
        ..Config::new(MIN_RTO)
    };
    let fast = link(BYTE, Duration::from_us(25));
    let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(25));
    let (from, until) = ((tcp.senders[0], 0), Time::ZERO + silent);
    (tcp.network.tx_loss(Time::ZERO, from, until, LossModel::ALL)).unwrap();
    tcp.flow(0, Duration::ZERO, 1_460);
    tcp
}

#[test]
fn a_handshake_takes_a_round_trip() {
    let round_trip = Duration::from_us(100) + ACK * 4;
    let [none, one, early] = [None, Some(5_000), Some(30)].map(|timeout| {
        let timeout = timeout.map(Duration::from_us);
        let handshake = timeout.map(|timeout| Handshake {
            timeout,
            max_syns: 6,
        });
        ended(opened(handshake, Duration::ZERO))
    });
    assert_eq!(one, (0, 0, none.2 + round_trip));
    // at 30 us and at 90 us a SYN goes again. the answers to these change nothing
    assert_eq!(early, (0, 2, none.2 + round_trip));
}

/// SYNs leave at 0, 5, 15 and 35 ms
#[test]
fn a_syn_goes_again_after_twice_as_long() {
    let fct = |silent, max_syns| {
        let timeout = Duration::from_ms(5);
        let tcp = opened(
            Some(Handshake { timeout, max_syns }),
            Duration::from_ms(silent),
        );
        done(&tcp.finish().0)
    };
    let first = fct(0, 1)[0].2;
    for (silent, lost, began) in [(1, 1, 5), (6, 2, 15), (16, 3, 35)] {
        let fct_of = first + Duration::from_ms(began);
        assert_eq!(fct(silent, lost + 1), [(0, lost, fct_of)]);
        assert_eq!(fct(silent, lost), []);
    }
}

/// Linux's RTO is `min_rto` more than the RTT, and that of RFC 6298 is `min_rto` where the RTT is
/// shorter. the second of two segments is lost, and waits so much longer: two packets and two
/// ACKs on the wire, and four cables of 25 us
#[test]
fn an_rto_of_linux_is_longer_by_the_rtt() {
    let [rfc, linux] = [RtoRule::Rfc6298, RtoRule::Linux].map(|rto_rule| {
        let config = Config {
            rto_rule,
            ..Config::new(MIN_RTO)
        };
        let fast = link(BYTE, Duration::from_us(25));
        let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(25));
        let from = tcp.network.link_from((tcp.senders[0], 0)).unwrap();
        from.loss = LossModel::Every(NonZeroU64::new(2).unwrap());
        tcp.flow(0, Duration::ZERO, 2 * 1_460);
        let (again, timeouts, fct) = ended(tcp);
        assert_eq!((again, timeouts), (1, 1));
        fct
    });
    assert_eq!(linux - rfc, Duration::from_us(100) + (DATA + ACK) * 2);
}

/// 20 segments are on their way at any time, too few for a queue, so that the RTT is always the
/// same and the RTO little more. segment 200 is lost. that is known 3 packets later, and its copy
/// takes an RTT: too long for an RTO from the ACK of segment 199 on. Linux counts from the copy
#[test]
fn a_repair_starts_the_rto_of_linux_again() {
    for (rto_rule, timeouts) in [(RtoRule::Rfc6298, 1), (RtoRule::Linux, 0)] {
        let config = Config {
            initial_window: 20,
            receive_window: Some(20),
            handshake_rtt: Some(Duration::from_us(100)),
            recovery: Recovery::Rack,
            rto_rule,
            ..Config::new(Duration::from_us(1))
        };
        let fast = link(BYTE, Duration::from_us(25));
        let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(25));
        let from = tcp.network.link_from((tcp.senders[0], 0)).unwrap();
        from.loss = LossModel::Every(NonZeroU64::new(200).unwrap());
        tcp.flow(0, Duration::ZERO, 210 * 1_460);
        assert_eq!(ended(tcp).1, timeouts, "{rto_rule:?}");
    }
}

/// the last of 20 segments is lost, and no later one can show it. NewReno and SACK wait for
/// the RTO of 10 ms. a probe goes out two RTTs after the last ACK and repairs it
#[test]
fn a_probe_finds_a_loss_at_the_tail() {
    for recovery in [Recovery::NewReno, Recovery::Sack] {
        let (again, timeouts, fct) = repaired(recovery, 20, 20);
        assert_eq!((again, timeouts), (1, 1));
        assert!(fct > MIN_RTO);
    }
    let (again, timeouts, rack) = repaired(Recovery::Rack, 20, 20);
    assert_eq!((again, timeouts), (1, 0));
    // an RTT for the window, two for the probe to go, one for its ACK. the smoothed RTT is
    // above the first as the window queues
    assert!(rack < Duration::from_us(500), "{rack:?}");
}

/// the last of 20 segments is lost, or the one before it. RFC 8985 shows the first two RTTs after
/// the last ACK, and the other a quarter of an RTT after it is late. Linux waits 2 ms more, or as
/// long as SACK by count: until the RTO is over. but that does not expire
#[test]
fn a_timer_of_linux_is_late_and_no_later_than_the_rto() {
    let margin = Duration::from_ms(2);
    let run = |recovery, nth, min_rto, timer_margin| {
        let config = Config {
            initial_window: 20,
            recovery,
            timer_margin,
            ..Config::new(min_rto)
        };
        let fast = link(BYTE, Duration::from_us(25));
        let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(25));
        let from = tcp.network.link_from((tcp.senders[0], 0)).unwrap();
        from.loss = LossModel::Every(NonZeroU64::new(nth).unwrap());
        tcp.flow(0, Duration::ZERO, 20 * 1_460);
        ended(tcp)
    };
    for nth in [20, 19] {
        let (_, _, soon) = run(Recovery::Rack, nth, MIN_RTO, Duration::ZERO);
        let late = run(Recovery::Rack, nth, MIN_RTO, margin);
        assert_eq!(late, (1, 0, soon + margin));
        let low = Duration::from_ms(1);
        let (_, _, expired) = run(Recovery::Sack, nth, low, Duration::ZERO);
        assert_eq!(run(Recovery::Rack, nth, low, margin), (1, 0, expired));
    }
}

/// the link of a sender is cut 18 us into its window of 20, for 10 us. what it finds lost then
/// is the last 5 segments. the probe is the last of them again. it has 100 bytes, so that its
/// RTT is below all others, and its ACK shows the loss of the rest all the same
#[test]
fn a_short_probe_shows_the_losses_before_it() {
    let config = Config {
        initial_window: 20,
        recovery: Recovery::Rack,
        ..Config::new(MIN_RTO)
    };
    let even = link(BYTE, Duration::from_us(25));
    let mut tcp = dumbbell(config, even, &ROOMY, Duration::from_us(25));
    let (cut, whole) = (Duration::from_us(18), Duration::from_us(28));
    let port = (tcp.senders[0], 0);
    let network = &mut tcp.network;
    (network.tx_down(Time::ZERO + cut, port, Time::ZERO + whole, WhileDown::Drop)).unwrap();
    tcp.flow(0, Duration::ZERO, 19 * 1_460 + 100);
    let (again, timeouts, fct) = ended(tcp);
    assert_eq!((again, timeouts), (5, 0), "{fct:?}");
}

/// one flow from a host four times as fast as the path, which has 100 us, 10 Gb/s, a BDP of
/// 86 packets and this queue
fn alone(congestion: Algorithm, queue: &[Queue]) -> (Both<Device<Tcp>>, NodeId, NodeId) {
    let config = Config {
        mss: 1_460,
        header_size: 40,
        ..bbr_2016::TCP
    };
    let slow = link(BYTE, Duration::from_us(25));
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let hosts = [0, 1].map(|_| {
        let tcp = Tcp::new(config, congestion);
        network
            .host(switch, slow, (queue, &ROOMY), tcp, ())
            .unwrap()
    });
    let fast = network.link_from((hosts[1], 0)).unwrap();
    fast.speed = Speed::per_byte(Duration::from_ps(200));
    let flow = Flow::new(hosts[0], 0, 1 << 40);
    network.start(Time::ZERO, hosts[1], flow).unwrap();
    let (inputs, nodes) = network.build().unwrap();
    (Both::new(inputs), nodes.hosts[1], nodes.switches[0])
}

/// 1,460 bytes of every 1,500, and the RTT of an empty queue: four links of 25 us, 0.3 and
/// 1.2 us for the segment and two times 32 ns for the ACK
fn is_the_path(bw: Rate, min_rtt: Duration) {
    let through = 1e10 * 1_460.0 / 1_500.0;
    let off = bw.0 as f64 / through - 1.0;
    assert!(off.abs() < 1e-3, "{bw:?}");
    let empty = Duration::from_us(100) + Duration::from_ns(300) + DATA + ACK * 2;
    assert_eq!(min_rtt, empty);
}

/// it finds the rate at which segments get through and the RTT of an empty queue. the
/// probe for more fills the queue by a quarter of a BDP and the next phase empties it
#[test]
fn bbr_finds_the_path() {
    let (mut run, sender, switch) = alone(bbr_2016::bbr(1), &ROOMY);
    run.run(Time::ZERO + Duration::from_ms(5), &mut ()).unwrap();
    let mut most = 0;
    for step in 0..2_000 {
        let now = Time::ZERO + Duration::from_ms(5) + Duration::from_us(1) * step;
        run.run(now, &mut ()).unwrap();
        most = most.max(run.node(switch).port(0).queue_length() / PACKET);
    }
    let host = run.node(sender).host().unwrap();
    let Some(Algorithm::Bbr(bbr)) = host.transport().congestion(0) else {
        panic!("a flow under BBR");
    };
    assert_eq!(bbr.mode(), bbr::Mode::ProbeBw);
    is_the_path(bbr.bw(), bbr.min_rtt());
    assert!((20..30).contains(&most), "{most}");
}

/// version 3 with a queue of this many packets, and times a thousandth of the draft's:
/// its modes in order with when each began and the most in the queue, seen every 6 us, and
/// the end
fn bbr3(queue: u64) -> (Vec<(Mode, u64, u64)>, Bbr3) {
    let config = bbr3::Config {
        margin: 990,
        loss_threshold: 20,
        beta: 700,
        headroom: 150,
        full_loss_count: 6,
        probe_wait: (Duration::from_ms(2), Duration::from_ms(1)),
        probe_rounds: 63,
        min_rtt_window: Duration::from_ms(10),
        probe_rtt: Duration::from_us(200),
        seed: 1,
    };
    let queue = [Queue::new(queue * PACKET)];
    let (mut run, sender, switch) = alone(Algorithm::Bbr3(Bbr3::new(config)), &queue);
    let mut modes: Vec<(Mode, u64, u64)> = Vec::new();
    for us in 1..=12_000 {
        run.run(Time::ZERO + Duration::from_us(us), &mut ())
            .unwrap();
        let host = run.node(sender).host().unwrap();
        let Some(Algorithm::Bbr3(bbr)) = host.transport().congestion(0) else {
            panic!("a flow under BBR version 3");
        };
        let queued = run.node(switch).port(0).queue_length() / PACKET;
        match modes.last_mut() {
            Some((mode, _, most)) if *mode == bbr.mode() => *most = queued.max(*most),
            _ => modes.push((bbr.mode(), us, queued)),
        }
        if us == 12_000 {
            return (modes, *bbr);
        }
    }
    unreachable!()
}

/// the states in the order the draft has them. a probe comes 2 to 3 ms after the last and
/// lasts until three rounds have found no more, at a pace of 1.25 x 0.99, each round of
/// which begins with the queue of the one before: 0.24, 0.53 and 0.89 of a BDP. after 10 ms
/// without a lower RTT comes ProbeRTT, with half a BDP in flight for 0.2 ms
#[test]
fn bbr3_goes_through_its_states() {
    let (modes, bbr) = bbr3(1 << 20);
    let order: Vec<Mode> = modes.iter().map(|(mode, ..)| *mode).collect();
    use Mode::*;
    // the first time DOWN has nothing left to drain, and ends with the next ACK
    let probe = [Cruise, Refill, Up, Down];
    let expected = [
        vec![Startup, Drain],
        probe.repeat(2),
        vec![Cruise, ProbeRtt, Cruise],
    ];
    assert_eq!(order, expected.concat(), "{modes:?}");
    let ups = || modes.iter().filter(|(mode, ..)| *mode == Up);
    for (first, second) in ups().zip(ups().skip(1)) {
        // the wait begins as a probe ends, up to 0.6 ms after it began, and REFILL is a round
        let apart = second.1 - first.1;
        assert!((2_400..3_800).contains(&apart), "{modes:?}");
    }
    for (_, _, most) in ups() {
        assert!((66..=77).contains(most), "{modes:?}");
    }
    is_the_path(bbr.max_bw(), bbr.min_rtt());
    assert_eq!(bbr.inflight_longterm(), None);
}

/// a queue of half a BDP drops what a probe sends beyond 86 and 43 packets. the probe ends
/// there, and what it had in flight is the bound from then on
#[test]
fn a_probe_that_loses_too_much_sets_a_bound() {
    let (_, bbr) = bbr3(43);
    let bound = bbr.inflight_longterm().expect("a probe went too high") / 1_460;
    assert!((120..=135).contains(&bound), "{bound}");
    let through = 1e10 * 1_460.0 / 1_500.0;
    assert!((bbr.max_bw().0 as f64 / through - 1.0).abs() < 0.02);
}

/// a window of 10 segments that leaves over an RTT, not at once: after the first RTT a
/// queue behind a host four times as fast as the path never holds more than two
#[test]
fn a_paced_window_does_not_queue() {
    let flight = |pacing| {
        let config = Config {
            initial_window: 10,
            pacing,
            ..Config::new(MIN_RTO)
        };
        let fast = link(Duration::from_ps(200), Duration::from_us(100));
        let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(100));
        tcp.flow(0, Duration::ZERO, 60 * 1_460);
        let (inputs, nodes) = tcp.network.build().unwrap();
        let mut run = Both::new(inputs);
        let (first, second) = (Duration::from_us(500), Duration::from_us(850));
        run.run(Time::ZERO + first, &mut ()).unwrap();
        let mut most = 0;
        for step in 0..350 {
            let now = Time::ZERO + first + Duration::from_us(1) * step;
            assert!(now < Time::ZERO + second);
            run.run(now, &mut ()).unwrap();
            most = most.max(run.node(nodes.switches[0]).port(0).queue_length() / PACKET);
        }
        most
    };
    let even = Pacing {
        slow_start: 100,
        avoidance: 100,
    };
    let (bursts, paced) = (flight(None), flight(Some(even)));
    assert!(bursts >= 5 && paced <= 2, "{bursts} {paced}");
}

/// the paper's Figure 5(a): five flows to one host under pFabric. each starts at the speed
/// of its link, the queue serves the one with the least left, and they end one after
/// another, in steps of what one takes alone. all are repaired by the RTO alone
#[test]
fn flows_by_rank_end_one_after_another() {
    use margay::model::presets::pfabric_2013::{PFABRIC, QUEUE};
    let there = link(BYTE, Duration::from_us(3));
    let mut network = Network::new(1);
    let switch = network.switch(Duration::ZERO);
    let hosts: Vec<_> = (0..6)
        .map(|_| {
            let tcp = Tcp::new(PFABRIC, Algorithm::RENO);
            network
                .host(switch, there, (&[QUEUE], &[QUEUE]), tcp, ())
                .unwrap()
        })
        .collect();
    let packets = 1_000;
    for id in 0..5u32 {
        // a packet apart in size, so that no two are alike
        let flow = Flow::new(hosts[5], id, (packets + u64::from(id)) * 1_460);
        network.start(Time::ZERO, hosts[id as usize], flow).unwrap();
    }
    let (inputs, _) = network.build().unwrap();
    let mut run = Both::new(inputs);
    let mut trace = Trace::new();
    run.run(Time::MAX, &mut trace).unwrap();
    let mut ends: Vec<_> = (trace.iter())
        .filter_map(|(at, _, record)| match record {
            Record::Transport(tcp::Record::Completion { flow, .. }) => Some((*flow, *at)),
            _ => None,
        })
        .collect();
    ends.sort();
    let alone = DATA * packets;
    for (id, at) in ends {
        let want = Time::ZERO + alone * u64::from(id + 1);
        // an RTT, and for each flow before it the RTO that wakes the next and the few RTTs in
        // which its window opens
        let late = Duration::from_us(20) + Duration::from_us(150) * u64::from(id);
        assert!(at > want && at < want + late, "{id} {at:?} {want:?}");
    }
    assert!(cuts(&trace, Cause::Timeout) > 0 && cuts(&trace, Cause::DupAcks) == 0);
}

/// 1,100 packets, and 200 more to the same host once 1,000 are gone. by what is left the first
/// flow goes on, and by what was sent it waits. the last of both ends no later
#[test]
fn a_rank_can_count_what_was_sent() {
    use margay::model::presets::pfabric_2013::{PFABRIC, QUEUE};
    let there = link(BYTE, Duration::from_us(3));
    let ends = |rank| {
        let mut network = Network::new(1);
        let switch = network.switch(Duration::ZERO);
        for _ in 0..3 {
            let tcp = Tcp::new(Config { rank, ..PFABRIC }, Algorithm::RENO);
            (network.host(switch, there, (&[QUEUE], &[QUEUE]), tcp, ())).unwrap();
        }
        for (id, (packets, after)) in (0..).zip([(1_100, 0), (200, 1_000)]) {
            let flow = Flow::new(HostId(2), id, packets * 1_460);
            (network.start(Time::ZERO + DATA * after, HostId(id), flow)).unwrap();
        }
        let (inputs, _) = network.build().unwrap();
        let mut trace = Trace::new();
        Both::new(inputs).run(Time::MAX, &mut trace).unwrap();
        // in packet times
        let took = |id: u32| {
            let mut fcts = trace.iter().filter_map(|(_, _, record)| match record {
                Record::Transport(tcp::Record::Completion { flow, fct, .. }) if *flow == id => {
                    Some(fct)
                }
                _ => None,
            });
            fcts.next().unwrap().as_ps() / DATA.as_ps()
        };
        (took(0), took(1))
    };
    // for the flow that goes first an RTT more, and for the other an RTO and the RTTs in which
    // its window opens
    let (first, second) = ends(Rank::Srpt);
    assert!((1_100..1_120).contains(&first), "{first}");
    assert!((300..400).contains(&second), "{second}");
    let (first, second) = ends(Rank::Las);
    assert!((1_300..1_400).contains(&first), "{first}");
    assert!((200..220).contains(&second), "{second}");
}

/// says of which class each segment is
#[derive(Clone)]
struct Classes;

impl Program<Header> for Classes {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = (u64, u8);
    type Registers = ();

    fn ingress<X: Asic<Header, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let class = packet.class();
        if let Some(&mut Header::Data { seq, .. }) = asic.header(&packet) {
            asic.record(|| (seq / 1_460, class));
        }
        asic.forward(packet);
    }
}

/// PIAS: a flow of eight segments that goes on in class 2 after two, and in class 3 after five
#[test]
fn a_flow_goes_down_the_classes_as_it_sends() {
    let mut network = Network::with_program(1, Classes);
    let switch = network.switch(Duration::ZERO);
    let config = Config {
        class: 1,
        demotion_thresholds: &[2 * 1_460, 5 * 1_460],
        ..Config::new(MIN_RTO)
    };
    for _ in 0..2 {
        let tcp = Tcp::new(config, Algorithm::RENO);
        let queues = (&[ROOMY[0]; 4][..], &[ROOMY[0]; 4][..]);
        (network.host(switch, link(BYTE, Duration::from_us(1)), queues, tcp, ())).unwrap();
    }
    let flow = Flow::new(HostId(1), 0, 8 * 1_460);
    network.start(Time::ZERO, HostId(0), flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    Both::new(inputs).run(Time::MAX, &mut trace).unwrap();
    let classes: Vec<_> = (trace.into_iter())
        .filter_map(|(_, _, record)| match record {
            Record::Program(class) => Some(class),
            _ => None,
        })
        .collect();
    let expected = [1, 1, 1, 2, 2, 2, 3, 3];
    assert_eq!(classes, (0..).zip(expected).collect::<Vec<_>>());
}

/// drops everything before a time, and says how long each packet of a sender is
#[derive(Clone)]
struct Closed(Time);

impl Program<Header> for Closed {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = u32;
    type Registers = ();

    fn ingress<X: Asic<Header, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let bytes = packet.bytes();
        if let Some(Header::Data { .. }) = asic.header(&packet) {
            asic.record(|| bytes);
        }
        if asic.now() < self.0 {
            asic.drop(packet);
        } else {
            asic.forward(packet);
        }
    }
}

/// pFabric: three segments are lost, and then the first again at each of four RTOs of 45 us.
/// from the fifth on, at 225 us, a byte asks for the way at each, until the one at 315 us
/// comes through. its ACK starts a window of one segment, which grows by one with each ACK
#[test]
fn a_sender_that_hears_nothing_probes() {
    use margay::model::presets::pfabric_2013::{PFABRIC, QUEUE};
    let open = Time::ZERO + Duration::from_us(300);
    let mut network = Network::with_program(1, Closed(open));
    let switch = network.switch(Duration::ZERO);
    for _ in 0..2 {
        let (there, tcp) = (
            link(BYTE, Duration::from_us(1)),
            Tcp::new(PFABRIC, Algorithm::RENO),
        );
        (network.host(switch, there, (&[QUEUE], &[QUEUE]), tcp, ())).unwrap();
    }
    let flow = Flow::new(HostId(1), 0, 3 * 1_460);
    network.start(Time::ZERO, HostId(0), flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut trace = Vec::new();
    Both::new(inputs).run(Time::MAX, &mut trace).unwrap();
    let mut sent = Vec::new();
    let mut ended = None;
    for (_, _, record) in trace {
        match record {
            Record::Program(bytes) => sent.push(bytes),
            Record::Transport(tcp::Record::Completion { timeouts, fct, .. }) => {
                ended = Some((timeouts, fct));
            }
            _ => {}
        }
    }
    let whole = [1_500; 3 + 4];
    assert_eq!(sent, [&whole[..], &[41; 3], &[1_500; 3]].concat());
    // the probe and its ACK, the first segment and its ACK, and the other two with the ACK of
    // the last. each crosses two links of 1 us
    let bytes = |bytes: u64| BYTE * bytes;
    let trip = |there: u64| bytes(2 * (there + 40)) + Duration::from_us(4);
    let expected = Duration::from_us(315) + trip(41) + trip(1_500) + trip(1_500) + bytes(1_500);
    assert_eq!(ended, Some((7, expected)));
}

/// two flows, one after another, over a connection that stays. the first ends with a window
/// of 16 segments, and the second sends 16 at once. after an RTO of rest it begins with 2
#[test]
fn a_connection_keeps_its_window() {
    let config = Config {
        persistent_connections: Some(IdleRestart::Rfc5681),
        ..Config::new(MIN_RTO)
    };
    let second = |rest: Duration| {
        let fast = link(Duration::from_ps(80), Duration::from_us(20));
        let mut tcp = dumbbell(config, fast, &ROOMY, Duration::from_us(20));
        // 2, 4, 8 and 16 segments are one short of the ACKs that would make it 32
        let bytes = 1_460;
        tcp.flow(0, Duration::ZERO, 14 * bytes);
        let (from, dst) = (tcp.senders[0], tcp.receiver);
        let (id, size) = (1, 16 * bytes);
        let at = Time::ZERO + rest;
        tcp.network
            .start(at, from, Flow::new(dst, id, size))
            .unwrap();
        let (trace, ..) = tcp.finish();
        let done = trace.iter().find_map(|(at, _, record)| match record {
            Record::Transport(tcp::Record::Completion { flow: 1, .. }) => Some(*at),
            _ => None,
        });
        done.unwrap() - at
    };
    let trip = Duration::from_us(80);
    let (soon, late) = (second(Duration::from_us(500)), second(MIN_RTO * 2));
    // 16 at once take an RTT and their own time. from 2 on it takes four RTTs
    assert!(soon < trip * 2, "{soon:?}");
    assert!(late > trip * 4, "{late:?}");
}

/// a first flow ends with a window of 6 segments. after an RTO of rest the next begins with
/// these in the RFC, and with the initial window of 10 in ns-2
#[test]
fn an_idle_connection_begins_again() {
    for (restart, begins) in [(IdleRestart::Rfc5681, 6), (IdleRestart::Ns2, 10)] {
        let meddler = Meddler {
            drops: &[2],
            ..QUIET
        };
        let config = Config {
            initial_window: 10,
            persistent_connections: Some(restart),
            ..Config::new(MIN_RTO)
        };
        let mut network = Network::with_program(1, meddler);
        let switch = network.switch(Duration::ZERO);
        for _ in 0..2 {
            let there = link(BYTE, Duration::from_us(5));
            let tcp = Tcp::new(config, Algorithm::RENO);
            (network.host(switch, there, (&ROOMY, &ROOMY), tcp, ())).unwrap();
        }
        let rest = Time::ZERO + MIN_RTO * 3;
        for (id, at) in [(0, Time::ZERO), (1, rest)] {
            let (dst, size) = (HostId(1), 20 * 1_460);
            network
                .start(at, HostId(0), Flow::new(dst, id, size))
                .unwrap();
        }
        let mut trace = Vec::new();
        let mut run = Both::with_checksum(network.build().unwrap().0);
        run.run(Time::MAX, &mut trace).unwrap();
        let second = trace.iter().filter_map(|(at, _, record)| match record {
            Record::Program(wire) if *at > rest => Some(wire),
            _ => None,
        });
        let first = second.take_while(|wire| matches!(wire, Wire::Segment(..)));
        assert_eq!(first.count(), begins);
    }
}

/// says with the ECE of ACKs that a time has come
#[derive(Clone)]
struct Tells(Time);

impl Program<Header> for Tells {
    type Shim = ();
    type Message = Infallible;
    type Timer = Infallible;
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    fn ingress<X: Asic<Header, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let now = asic.now();
        if let Some(Header::Ack { ece, .. }) = asic.header(&packet) {
            *ece = now >= self.0;
        }
        asic.forward(packet);
    }
}

/// a window that stays, and when it was first told
#[derive(Clone)]
struct Told(Option<Time>);

impl CongestionControl for Told {
    fn on_ack(&mut self, _: &mut Window, ack: &Ack) {
        self.0 = self.0.or(ack.ece.then_some(ack.now));
    }

    fn reduce(&mut self, _: Cause, window: &Window, _: u64, _: u64) -> u64 {
        window.cwnd
    }
}

/// a switch speaks to a sender with the ECE of an ACK, and both are written outside the
/// library. one segment at a time: it and its ACK are on two wires each. the third ACK is
/// at the switch one wire before the third round trip ends, and says what holds then
#[test]
fn a_switch_tells_a_sender_with_an_ack() {
    let delay = Duration::from_us(1);
    let trip = (DATA + ACK) * 2 + delay * 4;
    let at_switch = trip * 3 - (ACK + delay);
    for (told, heard) in [
        (at_switch, trip * 3),
        (at_switch + Duration::from_ps(1), trip * 4),
    ] {
        let mut network = Network::with_program(1, Tells(Time::ZERO + told));
        let switch = network.switch(Duration::ZERO);
        let config = Config {
            initial_window: 1,
            ..Config::new(MIN_RTO)
        };
        for _ in 0..2 {
            let tcp = Tcp::new(config, Told(None));
            let queues = (&ROOMY[..], &ROOMY[..]);
            (network.host(switch, link(BYTE, delay), queues, tcp, ())).unwrap();
        }
        let flow = Flow::new(HostId(1), 0, 1 << 30);
        network.start(Time::ZERO, HostId(0), flow).unwrap();
        let (inputs, nodes) = network.build().unwrap();
        let mut run = Sequential::new(inputs);
        run.run(Time::ZERO + trip * 5, &mut ()).unwrap();
        let sender = run.node(nodes.hosts[0]).host().unwrap().transport();
        assert_eq!(sender.congestion(0).unwrap().0, Some(Time::ZERO + heard));
    }
}

/// joins two switches by a wire for each TDN, sends along that of the one in use, and tells
/// the hosts which it is
#[derive(Clone)]
struct Turns(Tdn);

impl Program<Header> for Turns {
    type Shim = ();
    type Message = Tdn;
    type Timer = Infallible;
    type Input = Tdn;
    type Record = Infallible;
    type Registers = ();

    fn input<X: Asic<Header, Self>>(&mut self, tdn: Tdn, asic: &mut X) {
        self.0 = tdn;
        asic.send_message(2, 0, 40, tdn);
    }

    fn ingress<X: Asic<Header, Self>>(&mut self, from: u32, packet: Descriptor, asic: &mut X) {
        let to = if from == 2 { self.0.0.into() } else { 2 };
        asic.send(to, packet);
    }
}

/// a window that stays, and that a loss halves. how many losses there were
#[derive(Clone)]
struct PackedTime(u32);

impl CongestionControl for PackedTime {
    fn on_ack(&mut self, _: &mut Window, _: &Ack) {}

    fn reduce(&mut self, _: Cause, window: &Window, _: u64, _: u64) -> u64 {
        self.0 += 1;
        window.cwnd / 2
    }

    fn undo(&mut self, before: &PackedTime) {
        self.0 = before.0;
    }
}

/// holds the segments that begin at a byte of `seq` back for `by`, the first time they come
#[derive(Clone)]
struct Holds {
    seq: Range<u64>,
    by: Duration,
    held: Vec<Descriptor>,
}

impl Program<Header> for Holds {
    type Shim = ();
    type Message = Infallible;
    type Timer = ();
    type Input = Infallible;
    type Record = Infallible;
    type Registers = ();

    fn ingress<X: Asic<Header, Self>>(&mut self, _: u32, packet: Descriptor, asic: &mut X) {
        let first = |header: &Header| matches!(header, Header::Data { seq, ts, .. } if self.seq.contains(seq) && *ts == Time::ZERO);
        match asic.header(&packet) {
            Some(header) if first(header) => {
                self.held.push(packet);
                asic.timer(self.by, ());
            }
            _ => asic.forward(packet),
        }
    }

    fn timer<X: Asic<Header, Self>>(&mut self, (): (), asic: &mut X) {
        asic.forward(self.held.remove(0));
    }
}

/// 16 segments leave at once, and a switch holds the first 12 back until the others have passed.
/// three duplicate ACKs start a recovery, and in it each of the 12 brings a partial ACK, for which
/// NewReno sends the next again. when all have arrived 12 copies are on their way, the first four
/// with no new segment between them. their ACKs are duplicates at the end of the recovery, and
/// start no second one (RFC 6582)
#[test]
fn repeats_after_a_recovery_do_not_cut() {
    let mut network = Network::with_program(
        1,
        Holds {
            seq: 0..12 * 1_460,
            by: Duration::from_us(25),
            held: Vec::new(),
        },
    );
    let switch = network.switch(Duration::ZERO);
    let config = Config {
        initial_window: 16,
        ..Config::new(MIN_RTO)
    };
    for _ in 0..2 {
        let queues = (&ROOMY[..], &ROOMY[..]);
        let tcp = Tcp::new(config, Algorithm::RENO);
        (network.host(switch, link(BYTE, Duration::from_us(5)), queues, tcp, ())).unwrap();
    }
    let flow = Flow::new(HostId(1), 0, 100 * 1_460);
    network.start(Time::ZERO, HostId(0), flow).unwrap();
    let (inputs, _) = network.build().unwrap();
    let mut trace = Trace::new();
    Both::new(inputs).run(Time::MAX, &mut trace).unwrap();
    assert_eq!(cuts(&trace, Cause::DupAcks), 1);
    let [(again, waits, _)] = done(&trace)[..] else {
        panic!("one flow, done once");
    };
    assert_eq!((again, waits), (12, 0));
}

/// 16 segments leave at once, and a switch holds the fifth back. the ACK of the eighth, the
/// third of those after it, is back after 30.864 us: the fifth is taken for lost and leaves
/// again. held for 22.5 us it arrives before its copy, and its ACK is back at 49.764 us with
/// the time it left at. held for 40 it arrives after its copy, and its ACK says at 67.264 us
/// that it has arrived twice. both times the window is what it was
#[test]
fn a_reduction_for_what_was_only_late_is_taken_back() {
    let sixteen = 16 * 1_460;
    for (held, known) in [(22_500, 49_764), (40_000, 67_264)] {
        let by = Duration::from_ns(held);
        let mut network = Network::with_program(
            1,
            Holds {
                seq: 4 * 1_460..5 * 1_460,
                by,
                held: Vec::new(),
            },
        );
        let switch = network.switch(Duration::ZERO);
        let config = Config {
            initial_window: 16,
            recovery: Recovery::Rack,
            ..Config::new(MIN_RTO)
        };
        for _ in 0..2 {
            let queues = (&ROOMY[..], &ROOMY[..]);
            let tcp = Tcp::new(config, PackedTime(0));
            (network.host(switch, link(BYTE, Duration::from_us(5)), queues, tcp, ())).unwrap();
        }
        let flow = Flow::new(HostId(1), 0, 100 * 1_460);
        network.start(Time::ZERO, HostId(0), flow).unwrap();
        let (inputs, nodes) = network.build().unwrap();
        let mut trace = Trace::new();
        let mut run = Both::new(inputs);
        let losses = [40_000, 80_000].map(|ns| {
            run.run(Time::ZERO + Duration::from_ns(ns), &mut trace)
                .unwrap();
            let sender = run.node(nodes.hosts[0]).host().unwrap().transport();
            sender.congestion(0).unwrap().0
        });
        assert_eq!(losses, [1, 0]);
        run.run(Time::MAX, &mut trace).unwrap();
        let windows = trace.iter().filter_map(|(at, _, record)| match record {
            Record::Transport(tcp::Record::CwndReduced { cwnd, .. }) => {
                Some((*at, "reduced", *cwnd))
            }
            Record::Transport(tcp::Record::CwndRestored { cwnd, .. }) => {
                Some((*at, "restored", *cwnd))
            }
            _ => None,
        });
        let at = |ns| Time::ZERO + Duration::from_ns(ns);
        assert_eq!(
            windows.collect::<Vec<_>>(),
            [
                (at(30_864), "reduced", sixteen / 2),
                (at(known), "restored", sixteen)
            ]
        );
        let last = trace.last().map(|(.., record)| record);
        assert!(matches!(
            last,
            Some(Record::Transport(tcp::Record::Completion {
                retransmits: 1,
                timeouts: 0,
                ..
            }))
        ));
    }
}

/// a window that nothing changes
#[derive(Clone)]
struct Stays;

impl CongestionControl for Stays {
    fn on_ack(&mut self, _: &mut Window, _: &Ack) {}

    fn reduce(&mut self, _: Cause, window: &Window, _: u64, _: u64) -> u64 {
        window.cwnd
    }
}

/// a link that keeps the order of segments loses 1 in 50 at random, two in a window of 100,
/// so many a recovery begins while a retransmission of the one before is on its way. nothing
/// is late: no reduction is taken back, and what leaves again is what was lost
#[test]
fn a_loss_is_not_taken_for_a_late_segment() {
    for seed in 1..=4 {
        let mut network = Network::new(seed);
        let switch = network.switch(Duration::ZERO);
        let config = Config {
            initial_window: 100,
            recovery: Recovery::Rack,
            ..Config::new(MIN_RTO)
        };
        for _ in 0..2 {
            let queues = (&ROOMY[..], &ROOMY[..]);
            let tcp = Tcp::new(config, Stays);
            (network.host(switch, link(BYTE, Duration::from_us(25)), queues, tcp, ())).unwrap();
        }
        network.link_from((HostId(0), 0)).unwrap().loss = LossModel::Bernoulli(u32::MAX / 50);
        let flow = Flow::new(HostId(1), 0, 5_000 * 1_460);
        network.start(Time::ZERO, HostId(0), flow).unwrap();
        let (inputs, _) = network.build().unwrap();
        let mut trace = Trace::new();
        Both::new(inputs).run(Time::MAX, &mut trace).unwrap();
        let (mut reduced, mut lost, mut ended) = (0, 0, None);
        for (.., record) in &trace {
            match record {
                Record::Transport(tcp::Record::CwndReduced { .. }) => reduced += 1,
                Record::Transport(tcp::Record::Completion {
                    retransmits,
                    timeouts,
                    ..
                }) => ended = Some((*retransmits, *timeouts)),
                Record::Loss(_) => lost += 1,
                other => panic!("{other:?}"),
            }
        }
        assert!(reduced > 20, "{reduced} reductions");
        assert_eq!(ended, Some((lost, 0)));
    }
}

/// grows by a quarter of what is acknowledged
#[derive(Clone)]
struct Slowly;

impl CongestionControl for Slowly {
    fn on_ack(&mut self, window: &mut Window, ack: &Ack) {
        window.cwnd += ack.acked / 4;
    }

    fn reduce(&mut self, _: Cause, window: &Window, _: u64, _: u64) -> u64 {
        window.cwnd / 2
    }
}

/// 16 segments leave at once and are all on a wire of 20 us when one of 2 us takes its turn.
/// the ACK of the first is back after 29.7 us and lets 16 more out, which arrive from 37.3 us
/// on, before the last six of the others. TCP takes that for loss. TDTCP does not: it sends
/// nothing again. it has a window for each wire, 20 segments for the first once the 16 are
/// acknowledged, and that is there when the wire is
#[test]
fn a_sender_has_a_window_and_losses_for_each_tdn() {
    let flow = |tdns: u8| {
        let config = Config {
            tdns,
            initial_window: 16,
            recovery: Recovery::Rack,
            ..Config::new(MIN_RTO)
        };
        let mut network = Network::with_program(1, Turns(Tdn(0)));
        let switches = [(); 2].map(|()| network.switch(Duration::ZERO));
        for us in [20, 2] {
            let wire = link(BYTE, Duration::from_us(us));
            network
                .link(switches[0], switches[1], wire, &ROOMY)
                .unwrap();
        }
        for switch in switches {
            let tcp = Tcp::new(config, Slowly);
            let queues = (&ROOMY[..], &ROOMY[..]);
            (network.host(switch, link(BYTE, Duration::from_us(1)), queues, tcp, ())).unwrap();
        }
        let flow = Flow::new(HostId(1), 0, 200 * 1_460);
        network.start(Time::ZERO, HostId(0), flow).unwrap();
        for (us, tdn) in [(22, 1), (100, 0)] {
            for switch in switches {
                let at = Time::ZERO + Duration::from_us(us);
                network.program_input(at, switch, Tdn(tdn)).unwrap();
            }
        }
        let (inputs, nodes) = network.build().unwrap();
        let mut run = Both::new(inputs);
        let (mut trace, mut windows) = (Trace::new(), Vec::new());
        // before the first turn and after it, and before the second and after it
        for us in [22, 35, 100, 105] {
            run.run(Time::ZERO + Duration::from_us(us), &mut trace)
                .unwrap();
            let sender = run.node(nodes.hosts[0]).host().unwrap().transport();
            windows.push(sender.cwnd(0).unwrap() / 1_460);
        }
        run.run(Time::MAX, &mut trace).unwrap();
        let retransmits = trace.iter().find_map(|(.., record)| match record {
            Record::Transport(tcp::Record::Completion { retransmits, .. }) => Some(*retransmits),
            _ => None,
        });
        (retransmits.unwrap(), windows)
    };
    let (retransmits, windows) = flow(2);
    assert_eq!((retransmits, windows[1], windows[3]), (0, 16, 20));
    assert!(windows[2] > 20);
    assert!(flow(1).0 > 0);
}
