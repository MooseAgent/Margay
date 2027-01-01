//! Bolt against arithmetic: which packets keep the flag, what a sender is told and when, and
//! what it does then

mod common;

use common::Both;
use margay::kernel::{Duration, Time};
use margay::model::program::bolt as switch;
use margay::model::roce::Config;
use margay::model::roce::bolt::{self, Bolt, Header};
use margay::model::roce::{CongestionControl, Feedback, Progress, Start};
use margay::model::{Device, Flow, HostId, Link, Network, Queue, Rate, Roce, Speed};

/// no preamble and no gap
const FAST: Link = Link::new(Speed::gbps(100), Duration::from_us(1));
/// 1,500 bytes take 120 ns on a fast link and 300 ns on a slow one, an answer of 64 takes 5.12
const SLOW: Link = Link::new(Speed::gbps(40), Duration::from_us(1));
const MSS: u32 = 1_445;
const SWITCH: switch::Config = switch::Config {
    congestion_threshold: 1_500,
    mtu: 1_500,
    notification_size: 64,
    notification_class: 0,
    proactive_ramp_up: true,
    supply_matching: true,
};
const CONFIG: Config = Config {
    mss: MSS,
    header_size: 55,
    ack_size: 64,
    class: 1,
    classes: 1,
    ack_class: 0,
    ack_every: 1,
    nack_interval: Duration::from_us(5),
    cnp_with_nack: false,
    rto: None,
    irn: None,
    reschedule: false,
};

/// sends at one rate, sets the flags it is told to, and writes down what comes back
#[derive(Clone)]
struct Probe {
    rate: Rate,
    /// by the number of a packet
    flags: fn(u64) -> Header,
    acks: Vec<Header>,
    /// when it came, and when the packet it is about had left
    notifications: Vec<(Time, Time, Header)>,
}

impl CongestionControl for Probe {
    type Telemetry = Header;

    fn start(&mut self, _: &Start) {}

    fn stamp(&mut self, progress: Progress) -> Header {
        (self.flags)(progress.offset / u64::from(MSS))
    }

    fn on_ack(&mut self, ack: &Feedback<Header>) {
        self.acks.push(*ack.telemetry);
    }

    fn on_notification(&mut self, now: Time, left: Time, notification: &Header) {
        self.notifications.push((now, left, *notification));
    }

    fn rate(&mut self, _: Time) -> Rate {
        self.rate
    }

    fn window(&self) -> Option<u64> {
        None
    }
}

const INC: Header = Header {
    first: false,
    last: false,
    inc: true,
    dec: false,
    congestion: None,
};

fn probe(gbps: u64, flags: fn(u64) -> Header) -> Probe {
    Probe {
        rate: Rate::gbps(gbps),
        flags,
        acks: Vec::new(),
        notifications: Vec::new(),
    }
}

/// a flow of `packets` from each probe to host 0, whose link is `link`. each cable is 10 ns
/// longer than the one before it. the probes when all but the last ACK has come
fn run(switch: switch::Config, link: Link, packets: u32, probes: Vec<Probe>) -> Vec<Probe> {
    let mut network = Network::with_program(1, switch::Bolt::new(switch));
    let chip = network.switch(Duration::ZERO);
    let queues = [Queue::new(u64::MAX); 2];
    let mut host = |link, probe| {
        let transport = Roce::new(CONFIG, probe);
        (network.host(chip, link, (&queues, &queues), transport, ())).unwrap();
    };
    let count = probes.len() as u32;
    host(link, probe(1, |_| INC));
    for (number, probe) in (0..).zip(probes) {
        let delay = FAST.delay + Duration::from_ns(10 * number);
        host(Link { delay, ..FAST }, probe);
    }
    for sender in 1..=count {
        // one more, so that the flow is there to be asked
        let size = u64::from(packets + 1) * u64::from(MSS);
        let flow = Flow::new(HostId(0), 0, size);
        network.start(Time::ZERO, HostId(sender), flow).unwrap();
    }
    let (inputs, nodes) = network.build().unwrap();
    let mut run: Both<Device<Roce<Probe>, (), switch::Bolt>> = Both::with_checksum(inputs);
    let mut now = Time::ZERO;
    let seen = |run: &Both<Device<Roce<Probe>, (), switch::Bolt>>| -> Option<Vec<Probe>> {
        let of = |node| run.node(node).host()?.transport().congestion(0).cloned();
        nodes.hosts[1..].iter().map(|node| of(*node)).collect()
    };
    loop {
        now = now + Duration::from_ns(5);
        run.run(now, &mut ()).unwrap();
        let probes = seen(&run).expect("a flow is not done before its last ACK");
        if (probes.iter()).all(|probe| probe.acks.len() >= packets as usize) {
            return probes;
        }
    }
}

fn kept(probe: &Probe) -> Vec<u32> {
    let kept = (0..).zip(&probe.acks).filter(|(_, header)| header.inc);
    kept.map(|(number, _)| number).collect()
}

/// a packet of the flow at 2/3 of the link leaves room for half of one, and so on. a token is
/// there at the start, and no more than one waits
#[test]
fn a_window_grows_by_what_the_link_has_left() {
    let alone = |supply_matching, gbps| {
        let switch = switch::Config {
            supply_matching,
            ..SWITCH
        };
        let ran = run(switch, FAST, 9, vec![probe(gbps, |_| INC)]);
        assert_eq!(ran[0].notifications, []);
        kept(&ran[0])
    };
    assert_eq!(alone(true, 25), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(alone(true, 50), [0, 1, 2, 3, 4, 5, 6, 7, 8]);
    // 1.25 times as long as on the link
    assert_eq!(alone(true, 80), [0, 4, 8]);
    assert_eq!(alone(true, 100), [0]);
    assert_eq!(alone(false, 25), []);
}

/// packets 2 to 4 are the last of a flow, and 4 also of its first window. the others take the
/// tokens of 2 and 3
#[test]
fn a_window_grows_by_what_a_flow_that_ends_leaves() {
    let flags = |number| Header {
        first: number == 4,
        last: (2..=4).contains(&number),
        ..INC
    };
    let kept = |proactive_ramp_up| {
        let switch = switch::Config {
            proactive_ramp_up,
            supply_matching: false,
            ..SWITCH
        };
        kept(&run(switch, FAST, 9, vec![probe(100, flags)])[0])
    };
    assert_eq!(kept(true), [2, 3, 4, 5, 6]);
    assert_eq!(kept(false), [2, 3, 4]);
}

/// two senders into a link of 40 Gb/s. the first two packets find no queue, one of them on the
/// wire. each packet after that finds one more
#[test]
fn a_sender_is_told_of_a_queue_at_once() {
    let ran = run(SWITCH, SLOW, 3, vec![probe(100, |_| INC); 2]);
    let at = |ps| Time::ZERO + Duration::from_ps(ps);
    for (sender, probe) in (0..).zip(&ran) {
        let marked: Vec<_> = probe.acks.iter().map(|ack| (ack.dec, ack.inc)).collect();
        assert_eq!(marked[1..], [(true, false); 2]);
        // the cable twice, a packet and the notification
        let trip = 2 * (1_000_000 + 10_000 * sender) + 120_000 + 5_120;
        let congestion = |packets| Header {
            congestion: Some((1_500 * packets, SLOW.speed)),
            ..Header::default()
        };
        let one = |left, packets| (at(left + trip), at(left), congestion(packets));
        let first = 1 + sender as u32;
        assert_eq!(
            probe.notifications[..2],
            [one(120_000, first), one(240_000, first + 2)]
        );
    }
}

/// a flow with half of the link drains 2 of the 4 packets queued, within the RTT of 2 us to
/// the switch: a packet a us, whatever else it is told
#[test]
fn a_flow_drains_its_share_of_the_queue() {
    let base_rtt = Duration::from_us(8);
    let mut bolt = Bolt::new(bolt::Config {
        line_rate: Rate::gbps(100),
        base_rtt,
        // 50 Gb/s of payload
        initial_window: 40,
    });
    bolt.start(&Start::new(Time::ZERO, 1_250, 1_500));
    let packets = |bolt: &Bolt| bolt.window().unwrap() / 1_250;
    let speed = Speed::gbps(100);
    let mut left = Time::ZERO + Duration::from_us(100);
    let mut windows = Vec::new();
    for _ in 0..8 {
        let told = Header {
            congestion: Some((4 * 1_250, speed)),
            ..Header::default()
        };
        bolt.on_notification(left + Duration::from_us(2), left, &told);
        windows.push(packets(&bolt));
        left = left + Duration::from_ns(600);
    }
    assert_eq!(windows, [39, 39, 38, 38, 37, 37, 36, 36]);
    // the window over the base RTT, headers included
    let rate = Rate::per(36 * 1_500, base_rtt);
    assert_eq!(bolt.rate(left), rate);

    // a packet for each flag, and one an RTT
    let mut ack = |acknowledged, inc| {
        let telemetry = Header { inc, ..INC };
        let mut feedback = Feedback::new(left + base_rtt, &telemetry);
        (feedback.acknowledged, feedback.next) = (acknowledged, 40 * 1_250);
        feedback.rtt = base_rtt;
        bolt.on_ack(&feedback);
        packets(&bolt)
    };
    assert_eq!(ack(1_250, false), 37);
    assert_eq!(ack(2 * 1_250, true), 38);
    assert_eq!(ack(3 * 1_250, false), 38);
    assert_eq!(ack(40 * 1_250, true), 40);
}

/// the first window of a flow, and the last one
#[test]
fn a_flow_says_where_it_is() {
    let mut bolt = Bolt::new(bolt::Config {
        line_rate: Rate::gbps(100),
        base_rtt: Duration::from_us(5),
        initial_window: 3,
    });
    bolt.start(&Start::new(Time::ZERO, 1_000, 1_500));
    let mut flags = |packet: u64, size| {
        let offset = packet * 1_000;
        let Header { first, last, .. } = bolt.stamp(Progress { offset, size });
        (first, last)
    };
    let long: Vec<_> = (0..8).map(|packet| flags(packet, 8_000)).collect();
    assert_eq!(long[..3], [(true, false); 3]);
    assert_eq!(long[3..5], [(false, false); 2]);
    assert_eq!(long[5..], [(false, true); 3]);
    assert_eq!(flags(0, 3_000), (true, true));
}
